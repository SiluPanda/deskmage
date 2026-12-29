// The overlay: a click-through layer over every screen (companion pointer,
// Guide-mode rings / labels / arrows, the Red-tier spotlight), and what
// runs it with the pill (Pill.swift), the review card (ReviewCard.swift),
// the command bar and the menu-bar item (CommandBar.swift). How they move
// and look is in Motion.swift.
//
// * AppKit runs on the main thread: `od_overlay_run` is called from the
//   process's main thread and does not return until `od_overlay_quit`.
//   Commands arrive from any thread as JSON and are applied on the main
//   queue.
// * The pointer is driven by a CADisplayLink asking for up to 120 Hz
//   (ProMotion), as deskmage must know when it has arrived. The link is
//   paused whenever the pointer rests, so a static overlay costs no CPU.
//   Every frame's interval and main-thread cost are recorded. Everything
//   else moves in the window server's render process.
// * A layer over the whole screen is one more that macOS has to put
//   together for every frame below it. So it is there only while something
//   is drawn on it.

import AppKit
import Carbon.HIToolbox
import QuartzCore

// MARK: - Events to Rust

/// `(ctx, kind, id, text)`; `text` is valid until return.
public typealias OverlayCallback = @convention(c) (
    UnsafeMutableRawPointer?, Int32, UInt64, UnsafePointer<CChar>?
) -> Void

enum OverlayEvent: Int32 {
    case reviewContinue = 0
    case reviewCancel = 1
    case reviewArmed = 2
    case syntheticClickRejected = 3
    case command = 4
    case menuPause = 5
    case menuResume = 6
    case menuStop = 7
    case menuQuit = 8
    case cursorSettled = 9
    case ready = 10
    case commandBarShown = 11
    case commandBarHidden = 12
    case reviewShown = 13
}

private let sink = Locked<(cb: OverlayCallback?, ctx: UInt)>((nil, 0))

func notify(_ e: OverlayEvent, _ id: UInt64 = 0, _ text: String? = nil) {
    let (cb, ctx) = sink.with { ($0.cb, $0.ctx) }
    guard let cb else { return }
    let p = UnsafeMutableRawPointer(bitPattern: ctx)
    if let text {
        text.withCString { cb(p, e.rawValue, id, $0) }
    } else {
        cb(p, e.rawValue, id, nil)
    }
}

// MARK: - Shared state readable from any thread

struct OverlayStats {
    var intervals: [Double] = []  // ms between displayed frames
    var work: [Double] = []  // ms of main-thread work per frame
    var frames = 0
    var dropped = 0
    var rejected = 0
    var refreshHz = 0.0
    var maxRequestedHz = 0.0

    mutating func record(interval: Double?, work w: Double, frameMs: Double) {
        frames += 1
        if let i = interval {
            if intervals.count == 4096 { intervals.removeFirst(1024) }
            intervals.append(i)
            if i > frameMs * 1.5 { dropped += 1 }
        }
        if work.count == 4096 { work.removeFirst(1024) }
        work.append(w)
        if frameMs > 0 { refreshHz = 1000.0 / frameMs }
    }
}

let stats = Locked(OverlayStats())
/// Regions synthetic input must never click (the review card), CG space.
let guards = Locked<[CGRect]>([])
/// The review card's buttons (Continue, Cancel) and window, in global CG
/// coordinates.
let cardButtons = Locked<(rects: [CGRect], window: Int, frame: CGRect)>(([], 0, .zero))
/// The pill's window and where it is, in the same (tests click it).
let pillAt = Locked<(window: Int, frame: CGRect)>((0, .zero))
/// Where the command bar is, in the same, while it is open.
let barAt = Locked<CGRect>(.zero)

/// Whether one of deskmage's own windows takes a click at `p`.
func isOurs(_ p: CGPoint) -> Bool {
    guards.with { $0 }.contains { $0.contains(p) } || pillAt.with { $0.frame }.contains(p)
        || barAt.with { $0 }.contains(p)
}
let statusPresent = Locked(false)
/// The main screen's canvas window (tests screenshot what was drawn).
private let canvasWindow = Locked(0)
/// Observers and handlers the overlay has registered and not yet removed.
private let registrations = Locked(0)

// MARK: - Geometry

/// CoreGraphics global space (top-left origin, y down) ↔ AppKit global
/// space (bottom-left of the primary screen, y up).
@MainActor private func primaryHeight() -> CGFloat {
    NSScreen.screens.first?.frame.height ?? 0
}

@MainActor func toAppKit(_ r: CGRect) -> NSRect {
    NSRect(x: r.minX, y: primaryHeight() - r.maxY, width: r.width, height: r.height)
}

@MainActor func toCG(_ r: NSRect) -> CGRect {
    CGRect(x: r.minX, y: primaryHeight() - r.maxY, width: r.width, height: r.height)
}

private func rect(_ v: Any?) -> CGRect? {
    guard let d = v as? [String: Any], let x = d["x"] as? Double, let y = d["y"] as? Double,
        let w = d["w"] as? Double, let h = d["h"] as? Double
    else { return nil }
    return CGRect(x: x, y: y, width: w, height: h)
}

private func point(_ v: Any?) -> CGPoint? {
    guard let d = v as? [String: Any], let x = d["x"] as? Double, let y = d["y"] as? Double else {
        return nil
    }
    return CGPoint(x: x, y: y)
}

private let accent = NSColor(calibratedRed: 0.25, green: 0.55, blue: 1.0, alpha: 1)
let danger = NSColor(calibratedRed: 1.0, green: 0.42, blue: 0.2, alpha: 1)

// MARK: - Canvas (one per screen)

@MainActor final class Canvas {
    let window: NSWindow
    /// Drawing layer, flipped: y grows downward.
    let root = CALayer()
    let view: NSView
    let frame: NSRect  // AppKit space
    let cgFrame: CGRect  // CG space
    let scale: CGFloat

    init(screen: NSScreen) {
        frame = screen.frame
        cgFrame = toCG(screen.frame)
        scale = screen.backingScaleFactor
        window = NSWindow(contentRect: frame, styleMask: .borderless, backing: .buffered, defer: false)
        window.setFrame(frame, display: false)
        window.isOpaque = false
        window.backgroundColor = .clear
        window.hasShadow = false
        window.ignoresMouseEvents = true
        window.level = NSWindow.Level(rawValue: NSWindow.Level.statusBar.rawValue + 1)
        window.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .stationary, .ignoresCycle]
        window.isReleasedWhenClosed = false
        view = NSView(frame: NSRect(origin: .zero, size: frame.size))
        // AppKit owns the geometry of a view's own layer (it resets
        // `isGeometryFlipped`), so draw into a flipped sublayer: y down,
        // like CoreGraphics global space.
        let host = CALayer()
        view.layer = host
        view.wantsLayer = true
        root.isGeometryFlipped = true
        root.frame = CGRect(origin: .zero, size: frame.size)
        host.addSublayer(root)
        window.contentView = view
    }

    /// Something is drawn on it.
    func show() {
        if !window.isVisible { window.orderFrontRegardless() }
    }

    func contains(_ p: CGPoint) -> Bool { cgFrame.contains(p) }

    /// A CG global point in this canvas's layer space.
    func local(_ p: CGPoint) -> CGPoint { CGPoint(x: p.x - cgFrame.minX, y: p.y - cgFrame.minY) }

    func local(_ r: CGRect) -> CGRect { CGRect(origin: local(r.origin), size: r.size) }

    func close() { window.orderOut(nil) }
}

// MARK: - Companion pointer

@MainActor final class CompanionCursor {
    let layer = CAShapeLayer()
    var pos = CGPoint.zero
    var vel = CGVector(dx: 0, dy: 0)
    var target = CGPoint.zero
    var animating = false
    var placed = false
    private(set) weak var canvas: Canvas?

    init() {
        let p = CGMutablePath()
        // An arrow pointer, tip at (0, 0), y down.
        p.addLines(between: [
            CGPoint(x: 0, y: 0), CGPoint(x: 0, y: 18), CGPoint(x: 4.6, y: 13.8),
            CGPoint(x: 7.8, y: 20.6), CGPoint(x: 10.6, y: 19.4), CGPoint(x: 7.4, y: 12.8),
            CGPoint(x: 13.2, y: 12.8),
        ])
        p.closeSubpath()
        layer.path = p
        layer.fillColor = accent.cgColor
        layer.strokeColor = NSColor.white.cgColor
        layer.lineWidth = 1.6
        layer.lineJoin = .round
        layer.shadowColor = NSColor.black.cgColor
        layer.shadowOpacity = 0.35
        layer.shadowRadius = 3
        layer.shadowOffset = CGSize(width: 0, height: 1)
        layer.bounds = CGRect(x: 0, y: 0, width: 14, height: 21)
        layer.anchorPoint = .zero
        layer.opacity = 0
    }

    func move(to p: CGPoint, on canvas: Canvas) {
        if layer.superlayer !== canvas.root {
            layer.removeFromSuperlayer()
            canvas.root.addSublayer(layer)
            self.canvas = canvas
            placed = false
        }
        target = p
        if !placed {
            // First appearance: start a short way off, so the motion reads.
            pos = CGPoint(x: p.x - 40, y: p.y - 40)
            vel = CGVector(dx: 0, dy: 0)
            placed = true
            Motion.fade(layer, from: layer.presentation()?.opacity ?? 0, to: 1)
        }
        canvas.show()
        animating = true
    }

    /// It has done its work.
    func hide() {
        guard placed else { return }
        placed = false
        animating = false
        Motion.fade(layer, to: 0)
    }

    /// Off the canvases, which are being rebuilt.
    func leaveCanvas() {
        layer.removeFromSuperlayer()
        canvas = nil
        placed = false
    }

    /// A ring spreads from the tip: this is where it acts.
    func ripple() {
        guard placed, !Motion.reduced, let root = canvas?.root else { return }
        let r: CGFloat = 17, time = 0.45
        let ring = CAShapeLayer()
        ring.path = CGPath(ellipseIn: CGRect(x: 0, y: 0, width: 2 * r, height: 2 * r), transform: nil)
        ring.bounds = CGRect(x: 0, y: 0, width: 2 * r, height: 2 * r)
        ring.position = layer.position
        ring.fillColor = accent.withAlphaComponent(0.16).cgColor
        ring.strokeColor = accent.cgColor
        ring.lineWidth = 1.5
        ring.opacity = 0
        let grow = CABasicAnimation(keyPath: "transform.scale")
        grow.fromValue = 0.15
        grow.toValue = 1
        let fade = CABasicAnimation(keyPath: "opacity")
        fade.fromValue = 0.9
        fade.toValue = 0
        let both = CAAnimationGroup()
        both.animations = [grow, fade]
        both.duration = time
        both.timingFunction = CAMediaTimingFunction(controlPoints: 0.16, 1, 0.3, 1)
        ring.add(both, forKey: nil)
        root.insertSublayer(ring, below: layer)
        DispatchQueue.main.asyncAfter(deadline: .now() + time) {
            MainActor.assumeIsolated { ring.removeFromSuperlayer() }
        }
    }

    /// Advance a critically damped spring; true while still moving.
    func advance(_ dt: Double) -> Bool {
        guard animating, let canvas else { return false }
        let w = 22.0
        var left = max(0, min(dt, 0.1))
        while left > 0 {
            let h = min(left, 1.0 / 240.0)
            let ax = -w * w * (pos.x - target.x) - 2 * w * vel.dx
            let ay = -w * w * (pos.y - target.y) - 2 * w * vel.dy
            vel.dx += ax * h
            vel.dy += ay * h
            pos.x += vel.dx * h
            pos.y += vel.dy * h
            left -= h
        }
        let dist = hypot(pos.x - target.x, pos.y - target.y)
        let speed = hypot(vel.dx, vel.dy)
        if dist < 0.3 && speed < 3 {
            pos = target
            vel = CGVector(dx: 0, dy: 0)
            animating = false
        }
        layer.position = canvas.local(pos)
        return animating
    }
}

// MARK: - Guide-mode highlight: ring, label, arrow

@MainActor final class Highlight {
    let container = CALayer()
    let ring = CAShapeLayer()
    init(rect r: CGRect, label: String?, canvas: Canvas) {
        let local = canvas.local(r).insetBy(dx: -5, dy: -5)
        let all = canvas.root.bounds
        // It grows around its target.
        container.bounds = all
        container.anchorPoint = CGPoint(x: local.midX / all.width, y: local.midY / all.height)
        container.position = CGPoint(x: local.midX, y: local.midY)
        ring.path = CGPath(roundedRect: local, cornerWidth: 9, cornerHeight: 9, transform: nil)
        ring.fillColor = accent.withAlphaComponent(0.10).cgColor
        ring.strokeColor = accent.cgColor
        ring.lineWidth = 3
        ring.frame = container.bounds
        container.addSublayer(ring)
        if let label, !label.isEmpty {
            let text = CATextLayer()
            text.string = label
            text.font = NSFont.systemFont(ofSize: 13, weight: .semibold)
            text.fontSize = 13
            text.foregroundColor = NSColor.white.cgColor
            text.contentsScale = canvas.scale
            text.alignmentMode = .center
            let size = (label as NSString).size(withAttributes: [
                .font: NSFont.systemFont(ofSize: 13, weight: .semibold)
            ])
            let bw = ceil(size.width) + 20, bh = ceil(size.height) + 10
            // Above the ring if there is room, else below.
            let above = local.minY - bh - 18 > 4
            let by = above ? local.minY - bh - 18 : local.maxY + 18
            let bx = min(max(4, local.midX - bw / 2), canvas.root.bounds.width - bw - 4)
            let b = CALayer()
            b.frame = CGRect(x: bx, y: by, width: bw, height: bh)
            b.backgroundColor = accent.cgColor
            b.cornerRadius = bh / 2
            b.cornerCurve = .continuous
            text.frame = CGRect(x: 0, y: 5, width: bw, height: bh - 8)
            b.addSublayer(text)
            container.addSublayer(b)
            let a = CAShapeLayer()
            let from = CGPoint(x: b.frame.midX, y: above ? b.frame.maxY : b.frame.minY)
            let to = CGPoint(x: local.midX, y: above ? local.minY - 2 : local.maxY + 2)
            let path = CGMutablePath()
            path.move(to: from)
            path.addLine(to: to)
            // Arrow head.
            let ang = atan2(to.y - from.y, to.x - from.x)
            for d in [-0.5, 0.5] {
                path.move(to: to)
                path.addLine(to: CGPoint(x: to.x - 8 * cos(ang + d), y: to.y - 8 * sin(ang + d)))
            }
            a.path = path
            a.strokeColor = accent.cgColor
            a.lineWidth = 2.5
            a.lineCap = .round
            a.fillColor = nil
            a.frame = container.bounds
            container.addSublayer(a)
        }
        canvas.show()
        canvas.root.addSublayer(container)
        Motion.pop(container, from: 1.14)
    }

    func remove() { Motion.drop(container) }
}

// MARK: - The overlay

@MainActor final class Overlay: NSObject, NSApplicationDelegate {
    static var shared: Overlay?

    let flags: UInt32
    var canvases: [Canvas] = []
    let cursor = CompanionCursor()
    var highlights: [UInt32: Highlight] = [:]
    let review = ReviewCard()
    let pill = Pill()
    let bar = CommandBar()
    var status: StatusMenu?
    var link: CADisplayLink?
    private var lastStamp: CFTimeInterval = 0
    /// Held this long, the shortcut means talking, not opening the bar.
    private static let hold: TimeInterval = 0.25
    /// How often the shortcut went down or up.
    private var shortcuts = 0
    /// Counts what might have left a canvas empty.
    private var tidying = 0
    /// Letting go of the shortcut closes the bar.
    private var closes = false
    private var hotKey: EventHotKeyRef?
    private var hotKeyHandler: EventHandlerRef?
    private var screenObserver: NSObjectProtocol?

    init(flags: UInt32) {
        self.flags = flags
        super.init()
    }

    func start() {
        buildCanvases()
        screenObserver = NotificationCenter.default.addObserver(
            forName: NSApplication.didChangeScreenParametersNotification, object: nil, queue: .main
        ) { _ in
            MainActor.assumeIsolated { Overlay.shared?.buildCanvases() }
        }
        registrations.with { $0 += 1 }
        review.left = { Overlay.shared?.tidy() }
        bar.sent = { text, from in Overlay.shared?.sent(text, from) }
        if flags & 1 != 0 { status = StatusMenu(bar: bar) }
        if flags & 2 != 0 {
            registerHotKey()
            NSApp.delegate = self
        }
        notify(.ready)
    }

    /// Opening the app while it runs opens the command bar: it has no
    /// window to come back to.
    func applicationShouldHandleReopen(_ app: NSApplication, hasVisibleWindows: Bool) -> Bool {
        if !bar.isShown { bar.show() }
        return false
    }

    func buildCanvases() {
        for c in canvases { c.close() }
        canvases = NSScreen.screens.map { Canvas(screen: $0) }
        cursor.leaveCanvas()
        for h in highlights.values { h.remove() }
        highlights.removeAll()
        guard let first = canvases.first else { return }
        canvasWindow.with { $0 = first.window.windowNumber }
        let l = first.view.displayLink(target: self, selector: #selector(step(_:)))
        l.preferredFrameRateRange = CAFrameRateRange(minimum: 60, maximum: 120, preferred: 120)
        l.add(to: .main, forMode: .common)
        l.isPaused = true
        link?.invalidate()
        link = l
        stats.with { $0.maxRequestedHz = 120 }
        review.relayout(canvases: canvases)
    }

    /// Take away the canvases once nothing is drawn on them, and what went
    /// has faded.
    func tidy() {
        tidying += 1
        let this = tidying
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) {
            MainActor.assumeIsolated {
                guard let o = Overlay.shared, o.tidying == this, !o.cursor.placed, o.highlights.isEmpty,
                    !o.review.usesCanvas
                else { return }
                for c in o.canvases { c.close() }
            }
        }
    }

    /// A command was sent from the bar at `from`: the pill grows out of it
    /// and says what was asked, until deskmage says what it does.
    func sent(_ text: String, _ from: NSRect) {
        let most = 60
        let line = text.split(whereSeparator: \.isNewline).joined(separator: " ")
        pill.show(mode: "thinking", text: line.count > most ? line.prefix(most) + "…" : line, from: from, most: 20)
    }

    func canvas(for p: CGPoint) -> Canvas? {
        canvases.first(where: { $0.contains(p) }) ?? canvases.first
    }

    func wake() {
        guard let link, link.isPaused else { return }
        lastStamp = 0
        link.isPaused = false
    }

    @objc func step(_ link: CADisplayLink) {
        let t0 = CACurrentMediaTime()
        let dt = lastStamp > 0 ? link.timestamp - lastStamp : link.duration
        let interval = lastStamp > 0 ? (link.timestamp - lastStamp) * 1000 : nil
        lastStamp = link.timestamp
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        let wasMoving = cursor.animating
        let busy = cursor.advance(dt)
        CATransaction.commit()
        let work = (CACurrentMediaTime() - t0) * 1000
        let frameMs = (link.targetTimestamp - link.timestamp) * 1000
        stats.with { $0.record(interval: interval, work: work, frameMs: frameMs) }
        if wasMoving && !cursor.animating {
            cursor.ripple()
            notify(.cursorSettled)
        }
        if !busy {
            link.isPaused = true
            lastStamp = 0
        }
    }

    func apply(_ cmd: [String: Any]) {
        switch cmd["cmd"] as? String {
        case "pill":
            pill.show(mode: cmd["mode"] as? String ?? "idle", text: cmd["text"] as? String ?? "")
        case "cursor":
            let visible = cmd["visible"] as? Bool ?? false
            if visible, let p = point(cmd["at"]), let c = canvas(for: p) {
                cursor.move(to: p, on: c)
                wake()
            } else {
                cursor.hide()
                tidy()
            }
        case "highlight":
            guard let id = (cmd["id"] as? NSNumber)?.uint32Value, let r = rect(cmd["rect"]),
                let c = canvas(for: CGPoint(x: r.midX, y: r.midY))
            else { return }
            highlights[id]?.remove()
            Motion.still { highlights[id] = Highlight(rect: r, label: cmd["label"] as? String, canvas: c) }
        case "clear_highlights":
            for h in highlights.values { h.remove() }
            highlights.removeAll()
            tidy()
        case "review":
            if let card = cmd["card"] as? [String: Any],
                let id = (card["request_id"] as? NSNumber)?.uint64Value
            {
                review.show(
                    id: id, titleText: card["title"] as? String ?? "",
                    detailText: card["detail"] as? String ?? "", target: rect(card["target"]),
                    canvases: canvases)
            } else {
                review.hide()
            }
        default:
            break
        }
    }

    /// ⌃⌥Space opens the command bar, and closes one that is open. While it
    /// stays down, the bar listens, also one that was open: it may just have
    /// said to hold the shortcut again.
    func shortcut(down: Bool) {
        shortcuts += 1
        guard down else {
            if closes { bar.hide() } else { bar.letGo() }
            closes = false
            return
        }
        closes = bar.isShown
        if !closes { bar.show() }
        let this = shortcuts
        DispatchQueue.main.asyncAfter(deadline: .now() + Self.hold) {
            MainActor.assumeIsolated {
                guard let o = Overlay.shared, o.shortcuts == this else { return }
                o.closes = false
                o.bar.listen()
            }
        }
    }

    func registerHotKey() {
        let keyboard = OSType(kEventClassKeyboard)
        let specs = [kEventHotKeyPressed, kEventHotKeyReleased].map {
            EventTypeSpec(eventClass: keyboard, eventKind: UInt32($0))
        }
        if InstallEventHandler(
            GetApplicationEventTarget(),
            { _, event, _ -> OSStatus in
                let down = GetEventKind(event) == UInt32(kEventHotKeyPressed)
                DispatchQueue.main.async {
                    MainActor.assumeIsolated { Overlay.shared?.shortcut(down: down) }
                }
                return noErr
            }, specs.count, specs, nil, &hotKeyHandler) == noErr
        {
            registrations.with { $0 += 1 }
        }
        let id = EventHotKeyID(signature: OSType(0x4D41_4745), id: 1)  // 'MAGE'
        if RegisterEventHotKey(
            UInt32(kVK_Space), UInt32(controlKey | optionKey), id, GetApplicationEventTarget(), 0, &hotKey) == noErr
        {
            registrations.with { $0 += 1 }
        }
    }

    /// Undo everything `start` did, so a later run starts clean (a handler
    /// left behind would, say, toggle the command bar a second time).
    func teardown() {
        link?.invalidate()
        link = nil
        review.close()
        bar.close()
        pill.close()
        status?.remove()
        if let screenObserver {
            NotificationCenter.default.removeObserver(screenObserver)
            registrations.with { $0 -= 1 }
        }
        screenObserver = nil
        if let hotKey {
            UnregisterEventHotKey(hotKey)
            registrations.with { $0 -= 1 }
        }
        hotKey = nil
        if let hotKeyHandler {
            RemoveEventHandler(hotKeyHandler)
            registrations.with { $0 -= 1 }
        }
        hotKeyHandler = nil
        for c in canvases { c.close() }
        canvases.removeAll()
        canvasWindow.with { $0 = 0 }
    }
}

// MARK: - C entry points

@_cdecl("od_overlay_set_callback")
public func od_overlay_set_callback(_ cb: OverlayCallback?, _ ctx: UnsafeMutableRawPointer?) {
    sink.with { $0 = (cb, UInt(bitPattern: ctx)) }
}

/// Whether the main thread does what is put on its queue: while the overlay
/// runs, and never in a test without one.
let mainLoopRuns = Locked(false)

/// Run the overlay on the main thread until `od_overlay_quit`. `flags`:
/// 1 menu-bar item, 2 global command-bar hotkey (⌃⌥Space), 4 regular app
/// (Dock icon) instead of an accessory. False if not on the main thread.
@_cdecl("od_overlay_run")
public func od_overlay_run(_ flags: UInt32) -> Bool {
    guard Thread.isMainThread else { return false }
    MainActor.assumeIsolated {
        let app = NSApplication.shared
        app.setActivationPolicy(flags & 4 != 0 ? .regular : .accessory)
        let o = Overlay(flags: flags)
        Overlay.shared = o
        mainLoopRuns.with { $0 = true }
        o.start()
        app.run()
        mainLoopRuns.with { $0 = false }
        Overlay.shared = nil
    }
    return true
}

@_cdecl("od_overlay_quit")
public func od_overlay_quit() {
    DispatchQueue.main.async {
        MainActor.assumeIsolated {
            Overlay.shared?.teardown()
            NSApp.stop(nil)
            // stop() takes effect once an event has been processed.
            if let e = NSEvent.otherEvent(
                with: .applicationDefined, location: .zero, modifierFlags: [], timestamp: 0,
                windowNumber: 0, context: nil, subtype: 0, data1: 0, data2: 0)
            {
                NSApp.postEvent(e, atStart: true)
            }
        }
    }
}

/// Apply one JSON-encoded `OverlayCommand`. 0, or -1 if it does not parse.
@_cdecl("od_overlay_apply")
public func od_overlay_apply(_ json: UnsafePointer<CChar>?) -> Int32 {
    guard let json,
        let obj = try? JSONSerialization.jsonObject(with: Data(odString(json).utf8)) as? [String: Any]
    else { return -1 }
    // Plain JSON values, only read on the main queue from here on.
    let box = Unchecked(obj)
    if Thread.isMainThread {
        MainActor.assumeIsolated { Overlay.shared?.apply(box.value) }
        return 0
    }
    guard obj["cmd"] as? String == "review" else {
        DispatchQueue.main.async {
            MainActor.assumeIsolated { Overlay.shared?.apply(box.value) }
        }
        return 0
    }
    // The review card is applied before returning: callers fence the card
    // off from synthetic input with the guard rects right after, so those
    // must describe the card as it now is (shown or gone).
    let done = DispatchSemaphore(value: 0)
    DispatchQueue.main.async {
        MainActor.assumeIsolated { Overlay.shared?.apply(box.value) }
        done.signal()
    }
    return done.wait(timeout: .now() + 2) == .success ? 0 : -2
}

/// Write up to `cap` rects (x, y, w, h; CG space) synthetic input must
/// never click; returns how many there are.
@_cdecl("od_overlay_guard_rects")
public func od_overlay_guard_rects(_ out: UnsafeMutablePointer<Double>?, _ cap: Int32) -> Int32 {
    let rects = guards.with { $0 }
    if let out {
        for (i, r) in rects.prefix(Int(max(cap, 0))).enumerated() {
            out[i * 4] = r.minX
            out[i * 4 + 1] = r.minY
            out[i * 4 + 2] = r.width
            out[i * 4 + 3] = r.height
        }
    }
    return Int32(rects.count)
}

/// Frame statistics: frames, dropped, rejected synthetic clicks, refresh
/// Hz granted, max Hz requested, then interval p50/p95/max and per-frame
/// work p50/p95/max in ms (11 doubles).
@_cdecl("od_overlay_stats")
public func od_overlay_stats(_ out: UnsafeMutablePointer<Double>?, _ reset: Bool) {
    let s = stats.with { s -> OverlayStats in
        let copy = s
        if reset {
            let keep = (s.rejected, s.maxRequestedHz)
            s = OverlayStats()
            (s.rejected, s.maxRequestedHz) = keep
        }
        return copy
    }
    guard let out else { return }
    func pct(_ v: [Double], _ p: Double) -> Double {
        guard !v.isEmpty else { return 0 }
        let sorted = v.sorted()
        return sorted[min(sorted.count - 1, Int((Double(sorted.count - 1) * p).rounded()))]
    }
    let values: [Double] = [
        Double(s.frames), Double(s.dropped), Double(s.rejected), s.refreshHz, s.maxRequestedHz,
        pct(s.intervals, 0.5), pct(s.intervals, 0.95), s.intervals.max() ?? 0,
        pct(s.work, 0.5), pct(s.work, 0.95), s.work.max() ?? 0,
    ]
    for (i, v) in values.enumerated() { out[i] = v }
}

/// Process CPU use (percent of one core) over a `ms` measurement window.
/// This is a benchmark window, not synchronization.
@_cdecl("od_overlay_measure_idle_cpu")
public func od_overlay_measure_idle_cpu(_ ms: Int32) -> Double {
    func cpu() -> Double {
        var u = rusage()
        getrusage(RUSAGE_SELF, &u)
        return Double(u.ru_utime.tv_sec + u.ru_stime.tv_sec) * 1e6
            + Double(u.ru_utime.tv_usec + u.ru_stime.tv_usec)
    }
    let c0 = cpu(), t0 = clock_gettime_nsec_np(CLOCK_UPTIME_RAW)
    _ = DispatchSemaphore(value: 0).wait(timeout: .now() + .milliseconds(Int(ms)))
    let c1 = cpu(), t1 = clock_gettime_nsec_np(CLOCK_UPTIME_RAW)
    return (c1 - c0) / (Double(t1 - t0) / 1000) * 100
}

/// Show or hide the command bar.
@_cdecl("od_overlay_command_bar")
public func od_overlay_command_bar(_ show: Bool) {
    DispatchQueue.main.async {
        MainActor.assumeIsolated {
            guard let o = Overlay.shared else { return }
            show ? o.bar.show() : o.bar.hide()
        }
    }
}

@_cdecl("od_overlay_set_answering")
public func od_overlay_set_answering(_ yes: Bool) {
    DispatchQueue.main.async {
        MainActor.assumeIsolated { Overlay.shared?.bar.setAnswering(yes) }
    }
}

@_cdecl("od_overlay_set_paused")
public func od_overlay_set_paused(_ paused: Bool) {
    DispatchQueue.main.async {
        MainActor.assumeIsolated { Overlay.shared?.status?.setPaused(paused) }
    }
}

@_cdecl("od_overlay_status_item_present")
public func od_overlay_status_item_present() -> Bool { statusPresent.with { $0 } }

/// Test support: run menu item `index` of the menu-bar item.
@_cdecl("od_overlay_test_menu")
public func od_overlay_test_menu(_ index: Int32) {
    DispatchQueue.main.async {
        MainActor.assumeIsolated {
            guard let m = Overlay.shared?.status?.menu, Int(index) < m.numberOfItems else { return }
            m.performActionForItem(at: Int(index))
        }
    }
}

/// Test support: the command bar's shortcut goes down, or up.
@_cdecl("od_overlay_test_shortcut")
public func od_overlay_test_shortcut(_ down: Bool) {
    DispatchQueue.main.async {
        MainActor.assumeIsolated { Overlay.shared?.shortcut(down: down) }
    }
}

/// Test support: click the review card's Continue (0) or Cancel (1) button,
/// or the pill (2), with real CGEvents posted to this process, with or
/// without deskmage's synthetic tag. False if it is not shown.
@_cdecl("od_overlay_test_click")
public func od_overlay_test_click(_ which: Int32, _ tagged: Bool) -> Bool {
    var (rects, window, frame) = cardButtons.with { $0 }
    if which == 2 {
        (window, frame) = pillAt.with { $0 }
        rects = window == 0 ? [] : [.zero, .zero, frame]
    }
    guard rects.indices.contains(Int(which)) else { return false }
    let r = rects[Int(which)]
    let p = CGPoint(x: r.midX, y: r.midY)
    let local = CGPoint(x: p.x - frame.minX, y: p.y - frame.minY)
    for type in [CGEventType.leftMouseDown, .leftMouseUp] {
        guard let e = CGEvent(mouseEventSource: nil, mouseType: type, mouseCursorPosition: p, mouseButton: .left),
            setTargetWindow(e, window: window, local: local)
        else { return false }
        e.setIntegerValueField(.mouseEventClickState, value: 1)
        if tagged { e.setIntegerValueField(.eventSourceUserData, value: odSyntheticTag) }
        e.postToPid(getpid())
    }
    return true
}

@_cdecl("od_overlay_canvas_window")
public func od_overlay_canvas_window() -> UInt32 { UInt32(clamping: canvasWindow.with { $0 }) }

/// Test support: tell the overlay the screens changed, as AppKit does when
/// a display comes or goes or changes resolution.
@_cdecl("od_overlay_test_screen_change")
public func od_overlay_test_screen_change() {
    DispatchQueue.main.async {
        NotificationCenter.default.post(name: NSApplication.didChangeScreenParametersNotification, object: NSApp)
    }
}

/// Test support: observers and handlers registered and not yet removed
/// (0 once the overlay has stopped).
@_cdecl("od_overlay_test_registrations")
public func od_overlay_test_registrations() -> Int32 { Int32(clamping: registrations.with { $0 }) }

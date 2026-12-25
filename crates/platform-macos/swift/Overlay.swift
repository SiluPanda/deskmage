// The overlay: a click-through layer over every screen (mode pill,
// companion pointer, Guide-mode rings / labels / arrows, the Red-tier
// spotlight), the review card, the menu-bar item and the floating command
// bar.
//
// * AppKit runs on the main thread: `od_overlay_run` is called from the
//   process's main thread and does not return until `od_overlay_quit`.
//   Commands arrive from any thread as JSON and are applied on the main
//   queue.
// * Animation is driven by a CADisplayLink asking for up to 120 Hz
//   (ProMotion) and paused whenever nothing moves, so a static overlay
//   costs no CPU. Every frame's interval and main-thread cost are recorded.
// * The review card reports a decision only for a mouse-down and mouse-up
//   that both lack deskmage's synthetic tag, on an armed card (armed a
//   short dwell after it appears, so a click already in flight cannot
//   approve it). The agent's own clicks can never approve its actions.
//   A paused or stopped pill takes a click on the same terms: go on.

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

private func notify(_ e: OverlayEvent, _ id: UInt64 = 0, _ text: String? = nil) {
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

private let stats = Locked(OverlayStats())
/// Regions synthetic input must never click (the review card), CG space.
private let guards = Locked<[CGRect]>([])
/// The review card's Continue / Cancel buttons (CG space) and its window.
/// The review card's buttons and window, in global CG coordinates.
private let cardButtons = Locked<(rects: [CGRect], window: Int, frame: CGRect)>(([], 0, .zero))
/// The pill's window and where it is, in the same (tests click it).
private let pillAt = Locked<(window: Int, frame: CGRect)>((0, .zero))
private let statusPresent = Locked(false)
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

@MainActor private func toAppKit(_ r: CGRect) -> NSRect {
    NSRect(x: r.minX, y: primaryHeight() - r.maxY, width: r.width, height: r.height)
}

@MainActor private func toCG(_ r: NSRect) -> CGRect {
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
private let danger = NSColor(calibratedRed: 1.0, green: 0.42, blue: 0.2, alpha: 1)
/// The panels' text is white: they stay dark when the system's look is light.
@MainActor private let dark = NSAppearance(named: .darkAqua)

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
        window.orderFrontRegardless()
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
    weak var canvas: Canvas?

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
        layer.isHidden = true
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
        }
        layer.isHidden = false
        animating = true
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
    var bubble: CALayer?
    var arrow: CAShapeLayer?
    var progress = 0.0

    init(rect r: CGRect, label: String?, canvas: Canvas) {
        let local = canvas.local(r).insetBy(dx: -5, dy: -5)
        container.frame = canvas.root.bounds
        ring.path = CGPath(roundedRect: local, cornerWidth: 8, cornerHeight: 8, transform: nil)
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
            text.frame = CGRect(x: 0, y: 5, width: bw, height: bh - 8)
            b.addSublayer(text)
            container.addSublayer(b)
            bubble = b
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
            arrow = a
        }
        container.opacity = 0
        canvas.root.addSublayer(container)
    }

    /// Pop-in; true while animating.
    func advance(_ dt: Double) -> Bool {
        guard progress < 1 else { return false }
        progress = min(1, progress + dt / 0.16)
        let e = 1 - pow(1 - progress, 3)
        container.opacity = Float(e)
        let s = 1.08 - 0.08 * e
        let c = CGPoint(x: container.bounds.midX, y: container.bounds.midY)
        var t = CATransform3DIdentity
        t = CATransform3DTranslate(t, c.x, c.y, 0)
        t = CATransform3DScale(t, s, s, 1)
        t = CATransform3DTranslate(t, -c.x, -c.y, 0)
        container.transform = t
        return progress < 1
    }

    func remove() { container.removeFromSuperlayer() }
}

// MARK: - Review card

final class KeyablePanel: NSPanel {
    override var canBecomeKey: Bool { true }
}

@MainActor final class DecisionButton: NSView {
    let decision: OverlayEvent
    private var downValid = false
    weak var card: ReviewCard?

    init(title: String, decision: OverlayEvent, primary: Bool) {
        self.decision = decision
        super.init(frame: .zero)
        wantsLayer = true
        layer?.cornerRadius = 8
        layer?.backgroundColor = (primary ? danger : NSColor(white: 1, alpha: 0.14)).cgColor
        let label = NSTextField(labelWithString: title)
        label.font = NSFont.systemFont(ofSize: 13, weight: .semibold)
        label.textColor = .white
        label.alignment = .center
        label.translatesAutoresizingMaskIntoConstraints = false
        addSubview(label)
        NSLayoutConstraint.activate([
            label.centerXAnchor.constraint(equalTo: centerXAnchor),
            label.centerYAnchor.constraint(equalTo: centerYAnchor),
        ])
    }

    required init?(coder: NSCoder) { fatalError("not used") }

    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    /// The whole button is the target, never its label.
    override func hitTest(_ p: NSPoint) -> NSView? { frame.contains(p) ? self : nil }

    override func mouseDown(with e: NSEvent) {
        downValid = card?.acceptsPhysical(e) ?? false
    }

    override func mouseUp(with e: NSEvent) {
        let inside = bounds.contains(convert(e.locationInWindow, from: nil))
        let valid = downValid && inside && (card?.acceptsPhysical(e) ?? false)
        downValid = false
        if valid { card?.decide(decision) }
    }
}

@MainActor final class ReviewCard {
    let panel: NSPanel
    let title = NSTextField(wrappingLabelWithString: "")
    let detail = NSTextField(wrappingLabelWithString: "")
    let proceed = DecisionButton(title: "Continue", decision: .reviewContinue, primary: true)
    let cancel = DecisionButton(title: "Cancel", decision: .reviewCancel, primary: false)
    var requestId: UInt64?
    var armed = false
    private var generation = 0
    var spotlight: CAShapeLayer?
    /// What the shown card points at, to lay it out again when the screens
    /// change.
    private var target: CGRect?
    static let size = NSSize(width: 380, height: 168)
    static let dwell = 0.35

    init() {
        panel = NSPanel(
            contentRect: NSRect(origin: .zero, size: Self.size),
            styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
        panel.isFloatingPanel = true
        panel.becomesKeyOnlyIfNeeded = true
        panel.hidesOnDeactivate = false
        panel.level = NSWindow.Level(rawValue: NSWindow.Level.statusBar.rawValue + 3)
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle]
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.appearance = dark
        let fx = NSVisualEffectView(frame: NSRect(origin: .zero, size: Self.size))
        fx.material = .hudWindow
        fx.blendingMode = .behindWindow
        fx.state = .active
        fx.wantsLayer = true
        fx.layer?.cornerRadius = 14
        fx.layer?.masksToBounds = true
        fx.layer?.borderColor = danger.withAlphaComponent(0.8).cgColor
        fx.layer?.borderWidth = 1.5
        panel.contentView = fx
        title.font = NSFont.systemFont(ofSize: 15, weight: .bold)
        title.textColor = .white
        title.isSelectable = false
        title.maximumNumberOfLines = 2
        title.cell?.truncatesLastVisibleLine = true
        detail.font = NSFont.systemFont(ofSize: 12)
        detail.textColor = NSColor(white: 1, alpha: 0.78)
        detail.maximumNumberOfLines = 3
        detail.cell?.truncatesLastVisibleLine = true
        let w = Self.size.width
        layoutText()
        cancel.frame = NSRect(x: w - 18 - 2 * 104 - 10, y: 16, width: 104, height: 34)
        proceed.frame = NSRect(x: w - 18 - 104, y: 16, width: 104, height: 34)
        for v in [title, detail, cancel, proceed] as [NSView] { fx.addSubview(v) }
        proceed.card = self
        cancel.card = self
    }

    /// The title takes a second line when it needs one, and the text below
    /// it moves down.
    private func layoutText() {
        let w = Self.size.width - 36, h = Self.size.height
        let room = NSRect(x: 0, y: 0, width: w, height: 1000)
        let long = (title.cell?.cellSize(forBounds: room).height ?? 0) > 24
        title.frame = NSRect(x: 18, y: h - (long ? 53 : 42), width: w, height: long ? 40 : 22)
        detail.frame = NSRect(x: 18, y: long ? 56 : 62, width: w, height: long ? 54 : 60)
    }

    func acceptsPhysical(_ e: NSEvent) -> Bool {
        guard let cg = e.cgEvent else { return false }
        if cg.getIntegerValueField(.eventSourceUserData) == odSyntheticTag {
            stats.with { $0.rejected += 1 }
            notify(.syntheticClickRejected, requestId ?? 0)
            return false
        }
        return armed && requestId != nil
    }

    func decide(_ d: OverlayEvent) {
        guard let id = requestId, armed else { return }
        hide()
        notify(d, id)
    }

    func show(id: UInt64, titleText: String, detailText: String, target: CGRect?, canvases: [Canvas]) {
        hide()
        generation += 1
        requestId = id
        armed = false
        title.stringValue = titleText
        detail.stringValue = detailText
        layoutText()
        self.target = target
        place(canvases: canvases)
        notify(.reviewShown, id)
        armAfterDwell(id)
    }

    /// The screens changed and the canvases were rebuilt (the spotlight's
    /// with them): lay a shown card out again on the new ones, its guard
    /// and button rects included, and arm it again only after another
    /// dwell, as it may have moved under the pointer.
    func relayout(canvases: [Canvas]) {
        guard let id = requestId else { return }
        generation += 1
        armed = false
        spotlight?.removeFromSuperlayer()
        spotlight = nil
        place(canvases: canvases)
        armAfterDwell(id)
    }

    private func armAfterDwell(_ id: UInt64) {
        let gen = generation
        // Arm after a dwell: a click already in flight when the card
        // appears must not count as a decision about it.
        DispatchQueue.main.asyncAfter(deadline: .now() + Self.dwell) { [weak self] in
            MainActor.assumeIsolated {
                guard let self, self.generation == gen, self.requestId == id else { return }
                self.armed = true
                notify(.reviewArmed, id)
            }
        }
    }

    /// Put the card (and the spotlight on its target) on `canvases`, and
    /// publish where it is.
    private func place(canvases: [Canvas]) {
        let screen = canvases.first(where: { c in
            target.map { c.contains(CGPoint(x: $0.midX, y: $0.midY)) } ?? false
        }) ?? canvases.first
        guard let canvas = screen else { return }
        let s = Self.size
        let bounds = canvas.cgFrame.insetBy(dx: 12, dy: 12)
        var origin: CGPoint
        if let t = target {
            let below = t.maxY + 14 + s.height < bounds.maxY
            origin = CGPoint(
                x: min(max(bounds.minX, t.midX - s.width / 2), bounds.maxX - s.width),
                y: below ? t.maxY + 14 : max(bounds.minY, t.minY - 14 - s.height))
            let sp = CAShapeLayer()
            let p = CGMutablePath()
            p.addRect(canvas.root.bounds)
            p.addRoundedRect(in: canvas.local(t).insetBy(dx: -6, dy: -6), cornerWidth: 8, cornerHeight: 8)
            sp.path = p
            sp.fillRule = .evenOdd
            sp.fillColor = NSColor(white: 0, alpha: 0.28).cgColor
            sp.strokeColor = nil
            sp.frame = canvas.root.bounds
            let ring = CAShapeLayer()
            ring.path = CGPath(
                roundedRect: canvas.local(t).insetBy(dx: -6, dy: -6), cornerWidth: 8, cornerHeight: 8,
                transform: nil)
            ring.fillColor = nil
            ring.strokeColor = danger.cgColor
            ring.lineWidth = 3
            ring.frame = canvas.root.bounds
            sp.addSublayer(ring)
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            canvas.root.addSublayer(sp)
            CATransaction.commit()
            spotlight = sp
        } else {
            origin = CGPoint(x: bounds.midX - s.width / 2, y: bounds.minY + 110)
        }
        let cgFrame = CGRect(origin: origin, size: s)
        panel.setFrame(toAppKit(cgFrame), display: true)
        panel.orderFrontRegardless()
        guards.with { $0 = [cgFrame] }
        let toCGButton = { (b: NSView) -> CGRect in
            let inWindow = b.convert(b.bounds, to: nil)
            return toCG(self.panel.convertToScreen(inWindow))
        }
        cardButtons.with { $0 = ([toCGButton(proceed), toCGButton(cancel)], panel.windowNumber, toCG(panel.frame)) }
    }

    func hide() {
        generation += 1
        requestId = nil
        armed = false
        target = nil
        panel.orderOut(nil)
        spotlight?.removeFromSuperlayer()
        spotlight = nil
        guards.with { $0 = [] }
        cardButtons.with { $0 = ([], 0, .zero) }
    }
}

// MARK: - Mode pill

/// What the pill is drawn on. While deskmage is paused or stopped, a click
/// on it means: go on.
@MainActor final class PillView: NSView {
    /// Since when it takes clicks: one already on its way when it appears
    /// does not count.
    var takesClicks: CFTimeInterval?
    private var downValid = false

    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    /// All of it is the target, never its label.
    override func hitTest(_ p: NSPoint) -> NSView? { frame.contains(p) ? self : nil }

    private func acceptsPhysical(_ e: NSEvent) -> Bool {
        guard let since = takesClicks, CACurrentMediaTime() - since >= ReviewCard.dwell, let cg = e.cgEvent
        else { return false }
        return cg.getIntegerValueField(.eventSourceUserData) != odSyntheticTag
    }

    override func mouseDown(with e: NSEvent) { downValid = acceptsPhysical(e) }

    override func mouseUp(with e: NSEvent) {
        let inside = bounds.contains(convert(e.locationInWindow, from: nil))
        let valid = downValid && inside && acceptsPhysical(e)
        downValid = false
        if valid { notify(.menuResume) }
    }
}

@MainActor final class Pill {
    let panel: NSPanel
    private let view: PillView
    let dot = CALayer()
    let label = NSTextField(wrappingLabelWithString: "")
    let background = CALayer()
    /// Counts what was shown: a message leaves only if nothing replaced it.
    private var shown = 0
    static let maxWidth: CGFloat = 520
    /// A longer text ends in "…" there.
    static let maxLines = 4
    /// What the dot and the margins take of the width.
    private static let around: CGFloat = 46

    init() {
        panel = NSPanel(
            contentRect: NSRect(x: 0, y: 0, width: 200, height: 32),
            styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.ignoresMouseEvents = true
        panel.level = NSWindow.Level(rawValue: NSWindow.Level.statusBar.rawValue + 2)
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .stationary, .ignoresCycle]
        let v = PillView(frame: panel.contentRect(forFrameRect: panel.frame))
        view = v
        v.wantsLayer = true
        background.backgroundColor = NSColor(white: 0.08, alpha: 0.86).cgColor
        background.cornerRadius = 16
        v.layer?.addSublayer(background)
        dot.cornerRadius = 5
        v.layer?.addSublayer(dot)
        label.font = NSFont.systemFont(ofSize: 13, weight: .medium)
        label.textColor = .white
        label.isSelectable = false
        label.maximumNumberOfLines = Self.maxLines
        label.cell?.truncatesLastVisibleLine = true
        v.addSubview(label)
        panel.contentView = v
    }

    /// How long a message stays: time to notice it and to read it.
    static func readingTime(_ text: String) -> TimeInterval {
        min(30, 5 + 0.07 * Double(text.count))
    }

    static func color(_ mode: String) -> NSColor {
        switch mode {
        case "listening": return .systemBlue
        case "thinking": return .systemPurple
        case "guide": return .systemTeal
        case "act": return .systemGreen
        case "review": return danger
        case "paused": return .systemYellow
        case "stopped": return .systemRed
        default: return .systemGray
        }
    }

    /// Show `text`, or the mode's name. When idle, a text is a message (an
    /// answer, what went wrong): it leaves once there was time to read it.
    /// Everything else stays until the next.
    func show(mode: String, text: String) {
        shown += 1
        let waits = mode == "paused" || mode == "stopped"
        panel.ignoresMouseEvents = !waits
        view.takesClicks = waits ? view.takesClicks ?? CACurrentMediaTime() : nil
        pillAt.with { $0 = (0, .zero) }
        if mode == "idle" && text.isEmpty {
            panel.orderOut(nil)
            return
        }
        guard let screen = NSScreen.screens.first else { return }
        let size = lay(mode: mode, text: text.isEmpty ? mode.capitalized : text)
        let top = screen.visibleFrame.maxY - 8
        panel.setFrame(
            NSRect(
                x: screen.frame.midX - size.width / 2, y: top - size.height, width: size.width,
                height: size.height), display: false)
        panel.orderFrontRegardless()
        pillAt.with { $0 = (panel.windowNumber, toCG(panel.frame)) }
        if mode == "idle" { leave(shown, after: Self.readingTime(text)) }
    }

    /// Take the message `this` away after `time`. What macOS asks in a box
    /// of its own ("… is requesting to bypass the system private window
    /// picker") is read first, so the time starts anew when that is gone.
    private func leave(_ this: Int, after time: TimeInterval, asked: Bool = false) {
        DispatchQueue.main.asyncAfter(deadline: .now() + (asked ? 1 : time)) { [weak self] in
            MainActor.assumeIsolated {
                guard let self, self.shown == this else { return }
                if Self.macOSAsks() {
                    self.leave(this, after: time, asked: true)
                } else if asked {
                    self.leave(this, after: time)
                } else {
                    self.panel.orderOut(nil)
                }
            }
        }
    }

    private static func macOSAsks() -> Bool {
        let windows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID)
        return (windows as? [[String: Any]] ?? []).contains {
            $0[kCGWindowOwnerName as String] as? String == "UserNotificationCenter"
        }
    }

    /// Lay out the pill's contents; the size they need.
    func lay(mode: String, text: String) -> NSSize {
        label.stringValue = text
        let room = Self.maxWidth - Self.around
        let fit = label.sizeThatFits(NSSize(width: room, height: .greatestFiniteMagnitude))
        let tw = ceil(min(fit.width, room)), th = ceil(fit.height)
        let w = tw + Self.around, h = max(32, th + 14)
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        background.frame = CGRect(x: 0, y: 0, width: w, height: h)
        // Beside the first line.
        dot.frame = CGRect(x: 14, y: h - 21, width: 10, height: 10)
        dot.backgroundColor = Pill.color(mode).cgColor
        CATransaction.commit()
        label.frame = NSRect(x: 32, y: (h - th) / 2, width: tw, height: th)
        return NSSize(width: w, height: h)
    }
}

// MARK: - Command bar

@MainActor final class CommandBar: NSObject, NSTextFieldDelegate {
    let panel: KeyablePanel
    let field = NSTextField()
    private let microphone = NSImageView()
    private let hearing = Hearing()
    /// What is typed or said answers a question.
    private var answering = false

    override init() {
        let size = NSSize(width: 580, height: 54)
        panel = KeyablePanel(
            contentRect: NSRect(origin: .zero, size: size),
            styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
        super.init()
        panel.isFloatingPanel = true
        panel.hidesOnDeactivate = false
        panel.level = NSWindow.Level(rawValue: NSWindow.Level.statusBar.rawValue + 2)
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.appearance = dark
        let fx = NSVisualEffectView(frame: NSRect(origin: .zero, size: size))
        fx.material = .hudWindow
        fx.state = .active
        fx.wantsLayer = true
        fx.layer?.cornerRadius = 14
        fx.layer?.masksToBounds = true
        field.frame = NSRect(x: 18, y: 13, width: size.width - 36, height: 28)
        field.isBordered = false
        field.drawsBackground = false
        field.focusRingType = .none
        field.font = NSFont.systemFont(ofSize: 20)
        field.textColor = .white
        field.delegate = self
        fx.addSubview(field)
        microphone.frame = NSRect(x: size.width - 40, y: 15, width: 24, height: 24)
        microphone.image = NSImage(systemSymbolName: "mic.fill", accessibilityDescription: "Listening")
        microphone.contentTintColor = .systemRed
        microphone.isHidden = true
        fx.addSubview(microphone)
        panel.contentView = fx
        invite()
        Hearing.prepare()
    }

    var isShown: Bool { panel.isVisible }

    /// Whether what is typed or said answers a question.
    func setAnswering(_ yes: Bool) {
        answering = yes
        invite()
    }

    /// What the empty field says.
    private func invite() {
        hint(answering ? "Your answer, typed or spoken…" : "Type, or hold ⌃⌥Space and speak…")
    }

    /// The shortcut is still held: listen until it is let go.
    func listen() {
        guard isShown, !hearing.isListening else { return }
        let missing = hearing.start { [weak self] news in self?.heard(news) }
        field.stringValue = ""
        if let missing { tell(missing) } else { hint("Listening…") }
        microphone.isHidden = missing != nil
    }

    /// The shortcut was let go: what was said counts as typed.
    func letGo() {
        guard hearing.isListening else { return }
        microphone.isHidden = true
        hint("One moment…")
        hearing.finish()
    }

    private func heard(_ news: Hearing.News) {
        switch news {
        case .words(let text): field.stringValue = text
        case .slow(let why): hint(why)
        case .end(let text):
            field.stringValue = text
            submit()
        case .nothing(let why):
            microphone.isHidden = true
            tell(why)
        }
    }

    /// What the empty field is for.
    private func hint(_ text: String) { fill(text, .placeholderTextColor) }

    /// What the user should read.
    func tell(_ text: String) { fill(text, NSColor(white: 1, alpha: 0.85)) }

    /// Show `text` while the field is empty, in letters that let all of it
    /// fit.
    private func fill(_ text: String, _ color: NSColor) {
        let most: CGFloat = 20
        var size = most
        let width = field.frame.width - 24
        while size > 12,
            (text as NSString).size(withAttributes: [.font: NSFont.systemFont(ofSize: size)]).width > width
        {
            size -= 1
        }
        field.placeholderAttributedString = NSAttributedString(
            string: text,
            attributes: [
                .font: NSFont.systemFont(ofSize: size), .foregroundColor: color,
                .baselineOffset: (size - most) / 2,
            ])
    }

    private func submit() {
        let text = field.stringValue.trimmingCharacters(in: .whitespacesAndNewlines)
        if !text.isEmpty { notify(.command, 0, text) }
        hide()
    }

    func show() {
        guard let screen = NSScreen.screens.first else { return }
        let s = panel.frame.size
        panel.setFrameOrigin(NSPoint(x: screen.frame.midX - s.width / 2, y: screen.visibleFrame.maxY - 180))
        panel.makeKeyAndOrderFront(nil)
        panel.makeFirstResponder(field)
        Hearing.prepare()
        notify(.commandBarShown)
    }

    func hide() {
        guard panel.isVisible else { return }
        hearing.cancel()
        microphone.isHidden = true
        invite()
        field.stringValue = ""
        panel.orderOut(nil)
        notify(.commandBarHidden)
    }

    /// The user types: that counts, and not what they said before, whose
    /// words may still come.
    func controlTextDidChange(_ note: Notification) {
        hearing.cancel()
        microphone.isHidden = true
        invite()
    }

    func control(_ control: NSControl, textView: NSTextView, doCommandBy sel: Selector) -> Bool {
        if sel == #selector(NSResponder.insertNewline(_:)) {
            submit()
            return true
        }
        if sel == #selector(NSResponder.cancelOperation(_:)) {
            hide()
            return true
        }
        return false
    }
}

// MARK: - Menu-bar item

@MainActor final class StatusMenu: NSObject {
    let item: NSStatusItem
    let menu = NSMenu()
    private let pauseItem = NSMenuItem(title: "Pause", action: nil, keyEquivalent: "")
    private var paused = false
    weak var bar: CommandBar?

    init(bar: CommandBar) {
        self.bar = bar
        item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        super.init()
        if let b = item.button {
            b.image = NSImage(systemSymbolName: "wand.and.stars", accessibilityDescription: "Deskmage")
        }
        let open = NSMenuItem(title: "Command Bar", action: #selector(openBar), keyEquivalent: " ")
        open.keyEquivalentModifierMask = [.control, .option]
        let stop = NSMenuItem(title: "Stop Now", action: #selector(stopNow), keyEquivalent: "")
        let quit = NSMenuItem(title: "Quit Deskmage", action: #selector(quitApp), keyEquivalent: "q")
        pauseItem.action = #selector(togglePause)
        for i in [open, pauseItem, stop] { i.target = self; menu.addItem(i) }
        menu.addItem(.separator())
        quit.target = self
        menu.addItem(quit)
        item.menu = menu
        statusPresent.with { $0 = true }
    }

    @objc func openBar() { bar?.show() }

    @objc func togglePause() {
        setPaused(!paused)
        notify(paused ? .menuPause : .menuResume)
    }

    /// Show the state the engine is in: after a stop, a panic or a mouse
    /// yield, the item offers Resume.
    func setPaused(_ p: Bool) {
        paused = p
        pauseItem.title = p ? "Resume" : "Pause"
    }

    @objc func stopNow() {
        setPaused(true)
        notify(.menuStop)
    }
    @objc func quitApp() { notify(.menuQuit) }

    func remove() {
        NSStatusBar.system.removeStatusItem(item)
        statusPresent.with { $0 = false }
    }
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
        cursor.layer.removeFromSuperlayer()
        cursor.placed = false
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
        var busy = cursor.advance(dt)
        for h in highlights.values where h.advance(dt) { busy = true }
        CATransaction.commit()
        let work = (CACurrentMediaTime() - t0) * 1000
        let frameMs = (link.targetTimestamp - link.timestamp) * 1000
        stats.with { $0.record(interval: interval, work: work, frameMs: frameMs) }
        if wasMoving && !cursor.animating { notify(.cursorSettled) }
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
                cursor.layer.isHidden = true
                cursor.animating = false
                cursor.placed = false
            }
        case "highlight":
            guard let id = (cmd["id"] as? NSNumber)?.uint32Value, let r = rect(cmd["rect"]),
                let c = canvas(for: CGPoint(x: r.midX, y: r.midY))
            else { return }
            highlights[id]?.remove()
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            highlights[id] = Highlight(rect: r, label: cmd["label"] as? String, canvas: c)
            CATransaction.commit()
            wake()
        case "clear_highlights":
            for h in highlights.values { h.remove() }
            highlights.removeAll()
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
        review.hide()
        bar.hide()
        pill.panel.orderOut(nil)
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
        o.start()
        app.run()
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

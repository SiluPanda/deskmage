// The pill: what deskmage is doing, under the menu bar.
//
// It is one black shape that never jumps: it grows out of the command bar
// or out of a point, becomes as wide as its text needs, and shrinks away.
// Black needs no blur, so it costs the graphics chip next to nothing, and
// it reads well on every background.

import AppKit
import QuartzCore

/// Where the pill takes a click. While deskmage is paused or stopped, a
/// click on it means: go on.
@MainActor final class PillView: NSView {
    /// Since when it takes clicks: one already on its way when it appears
    /// does not count.
    var takesClicks: CFTimeInterval?
    /// The mouse is over it, or presses it.
    var touched: ((_ over: Bool, _ down: Bool) -> Void)?
    private var over = false
    private var downValid = false

    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    private func acceptsPhysical(_ e: NSEvent) -> Bool {
        guard let since = takesClicks, CACurrentMediaTime() - since >= ReviewCard.dwell, let cg = e.cgEvent
        else { return false }
        return cg.getIntegerValueField(.eventSourceUserData) != odSyntheticTag
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        for a in trackingAreas { removeTrackingArea(a) }
        let what: NSTrackingArea.Options = [.mouseEnteredAndExited, .activeAlways, .inVisibleRect]
        addTrackingArea(NSTrackingArea(rect: .zero, options: what, owner: self))
    }

    override func mouseEntered(with e: NSEvent) {
        over = true
        touched?(true, false)
    }

    override func mouseExited(with e: NSEvent) {
        over = false
        touched?(false, false)
    }

    override func mouseDown(with e: NSEvent) {
        downValid = acceptsPhysical(e)
        if downValid { touched?(over, true) }
    }

    override func mouseUp(with e: NSEvent) {
        let inside = bounds.contains(convert(e.locationInWindow, from: nil))
        let valid = downValid && inside && acceptsPhysical(e)
        downValid = false
        touched?(over, false)
        if valid { notify(.menuResume) }
    }
}

@MainActor final class Pill {
    /// The pill moves about in this window, which never takes a click and is
    /// there only while the pill is.
    let panel: NSPanel
    /// Takes the clicks: a window of the pill's size, there only while a
    /// click on the pill means something.
    let touch: NSPanel
    private let button = PillView()
    private let shade = StageView()
    private let shape = StageView()
    private let dot = StageView()
    /// What the pill says, and what it said before, which rolls away.
    private var label = Pill.words()
    private var before = Pill.words()
    /// Where the shape is, or is headed, in the window.
    private var at = CGRect.zero
    private var isThere = false
    /// Counts what was shown: a message leaves only if nothing replaced it.
    private var shown = 0

    static let maxWidth: CGFloat = 520
    /// A longer text ends in "…" there.
    static let maxLines = 4
    private static let height: CGFloat = 34
    /// What the dot and the margins take of the width.
    private static let around: CGFloat = 48
    /// From the menu bar.
    private static let gap: CGFloat = 8
    /// Room for the widest pill, its shadow, and the way up from the bar.
    private static let room = NSSize(width: 760, height: 350)
    /// How much of it is over the menu bar, for the shadow.
    private static let over: CGFloat = 20

    init() {
        panel = Pill.window(NSRect(origin: .zero, size: Self.room), level: 2)
        touch = Pill.window(.zero, level: 3)
        let stage = StageView(frame: NSRect(origin: .zero, size: Self.room))
        stage.wantsLayer = true
        shade.frame = stage.bounds
        shade.wantsLayer = true
        let soft = NSShadow()
        soft.shadowColor = NSColor(white: 0, alpha: 0.32)
        soft.shadowBlurRadius = 10
        soft.shadowOffset = NSSize(width: 0, height: -4)
        shade.shadow = soft
        stage.addSubview(shade)

        shape.wantsLayer = true
        if let l = shape.layer {
            l.backgroundColor = Self.black(0)
            l.cornerCurve = .continuous
            l.masksToBounds = true
            l.borderColor = NSColor(white: 1, alpha: 0.13).cgColor
            l.borderWidth = 0.5
        }
        shade.addSubview(shape)
        dot.wantsLayer = true
        dot.layer?.cornerRadius = 4.5
        shape.addSubview(dot)
        shape.addSubview(before)
        shape.addSubview(label)
        panel.contentView = stage

        touch.ignoresMouseEvents = false
        touch.contentView = button
        button.touched = { [weak self] over, down in self?.answer(over, down) }
    }

    private static func words() -> NSTextField {
        let f = NSTextField(wrappingLabelWithString: "")
        f.wantsLayer = true
        f.font = NSFont.systemFont(ofSize: 13, weight: .medium)
        f.textColor = NSColor(white: 1, alpha: 0.96)
        f.isSelectable = false
        f.maximumNumberOfLines = maxLines
        f.cell?.truncatesLastVisibleLine = true
        return f
    }

    private static func window(_ r: NSRect, level: Int) -> NSPanel {
        let p = NSPanel(
            contentRect: r, styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
        p.isOpaque = false
        p.backgroundColor = .clear
        p.hasShadow = false
        p.ignoresMouseEvents = true
        p.hidesOnDeactivate = false
        p.level = NSWindow.Level(rawValue: NSWindow.Level.statusBar.rawValue + level)
        p.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .stationary, .ignoresCycle]
        return p
    }

    /// The shape's color; `light`: how much it answers the mouse.
    private static func black(_ light: CGFloat) -> CGColor { NSColor(white: 0.03 + light, alpha: 1).cgColor }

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
    /// Everything else stays until the next, or for `most` seconds. `start`:
    /// what the pill grows out of, on the screen, if it is not there yet.
    func show(mode: String, text: String, from start: NSRect? = nil, most: TimeInterval? = nil) {
        shown += 1
        let waits = mode == "paused" || mode == "stopped"
        button.takesClicks = waits ? button.takesClicks ?? CACurrentMediaTime() : nil
        if !waits {
            touch.orderOut(nil)
            answer(false, false)
        }
        pillAt.with { $0 = (0, .zero) }
        if mode == "idle" && text.isEmpty { return leave() }
        // One that is just leaving comes back from where it is.
        guard isThere || (start == nil && panel.isVisible) || place(start) else { return }

        let words = text.isEmpty ? mode.capitalized : text
        let changes = isThere && label.stringValue != words
        if changes { (label, before) = (before, label) }
        let size = lay(words)
        let new = CGRect(
            x: ((Self.room.width - size.width) / 2).rounded(), y: Self.over + Self.gap, width: size.width, height: size.height)
        let old = at
        at = new
        Motion.still {
            shape.frame = new
            shape.layer?.cornerRadius = min(new.height / 2, 21)
        }
        if let l = shape.layer {
            Motion.glide(l, from: old, to: new, Motion.morph)
            if start != nil { Motion.round(l, from: old.height / 2, Motion.morph) }
        }
        // What it holds stays in the middle of a shape that was higher.
        let above = (old.height - new.height) / 2
        for v in [dot, label] where above > 0 {
            if let l = v.layer { Motion.glide(l, from: v.frame.offsetBy(dx: 0, dy: above), to: v.frame, Motion.morph) }
        }
        if changes { roll() }
        tint(mode)
        if !isThere || (shape.layer?.opacity ?? 1) < 1 {
            isThere = true
            if let l = shape.layer { Motion.fade(l, from: l.presentation()?.opacity ?? 0, to: 1) }
        }
        panel.orderFrontRegardless()
        if waits { takeClicks() }
        if let time = most ?? (mode == "idle" ? Self.readingTime(text) : nil) { leave(shown, after: time) }
    }

    /// The old words go up and the new ones come from below, one after the
    /// other: two texts on top of each other cannot be read.
    private func roll() {
        guard let new = label.layer, let old = before.layer else { return }
        Motion.roll(out: old, in: new)
        // Nobody should be told the old words again.
        before.setAccessibilityElement(false)
        label.setAccessibilityElement(true)
    }

    /// Put the window on the user's screen, and the shape where it starts.
    private func place(_ start: NSRect?) -> Bool {
        guard let screen = NSScreen.main ?? NSScreen.screens.first else { return false }
        let top = screen.visibleFrame.maxY
        let frame = NSRect(
            x: (screen.frame.midX - Self.room.width / 2).rounded(), y: top + Self.over - Self.room.height,
            width: Self.room.width, height: Self.room.height)
        if panel.frame != frame { panel.setFrame(frame, display: false) }
        if let s = start, frame.contains(s) {
            at = CGRect(x: s.minX - frame.minX, y: frame.maxY - s.maxY, width: s.width, height: s.height)
        } else {
            at = small
        }
        shape.layer?.removeAllAnimations()
        Motion.still {
            shape.layer?.opacity = 0
            before.layer?.opacity = 0
            label.layer?.removeAllAnimations()
            label.layer?.opacity = 1
        }
        return true
    }

    /// The point that it comes from and goes to.
    private var small: CGRect {
        CGRect(x: Self.room.width / 2 - 22, y: Self.over + Self.gap - 4, width: 44, height: Self.height - 6)
    }

    private func tint(_ mode: String) {
        guard let l = dot.layer else { return }
        let new = Self.color(mode).cgColor
        if isThere, let old = l.backgroundColor, old != new {
            let a = CABasicAnimation(keyPath: "backgroundColor")
            a.fromValue = l.presentation()?.backgroundColor ?? old
            a.duration = Motion.fade
            l.add(a, forKey: "tint")
        }
        Motion.still { l.backgroundColor = new }
        Motion.breathe(l, ["thinking", "listening", "act"].contains(mode))
    }

    /// The pill waits for a click: take it, and only there.
    private func takeClicks() {
        let w = panel.frame
        touch.setFrame(NSRect(x: w.minX + at.minX, y: w.maxY - at.maxY, width: at.width, height: at.height), display: false)
        touch.orderFrontRegardless()
        pillAt.with { $0 = (touch.windowNumber, toCG(touch.frame)) }
    }

    /// The pill answers the mouse, as a button does.
    private func answer(_ over: Bool, _ down: Bool) {
        guard let l = shape.layer else { return }
        let light: CGFloat = down ? 0.2 : over ? 0.11 : 0
        let new = Self.black(light)
        guard l.backgroundColor != new else { return }
        let a = CABasicAnimation(keyPath: "backgroundColor")
        a.fromValue = l.presentation()?.backgroundColor ?? l.backgroundColor
        a.duration = 0.12
        l.add(a, forKey: "light")
        Motion.still { l.backgroundColor = new }
    }

    /// The pill goes.
    private func leave() {
        guard isThere, let l = shape.layer else { return }
        isThere = false
        let this = shown
        let old = at
        at = small
        Motion.still { shape.frame = small }
        Motion.glide(l, from: old, to: small, Motion.quick)
        Motion.fade(l, to: 0)
        Motion.breathe(dot.layer ?? l, false)
        DispatchQueue.main.asyncAfter(deadline: .now() + Motion.quick.duration + 0.05) { [weak self] in
            MainActor.assumeIsolated {
                guard let self, self.shown == this else { return }
                self.panel.orderOut(nil)
                l.removeAllAnimations()
            }
        }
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
                    self.shown += 1
                    self.leave()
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
    private func lay(_ text: String) -> NSSize {
        label.stringValue = text
        let room = Self.maxWidth - Self.around
        let fit = label.sizeThatFits(NSSize(width: room, height: .greatestFiniteMagnitude))
        let tw = ceil(min(fit.width, room)), th = ceil(fit.height)
        let h = max(Self.height, th + 16)
        // Beside the first line.
        dot.frame = NSRect(x: 15, y: (Self.height - 9) / 2, width: 9, height: 9)
        label.frame = NSRect(x: 32, y: ((h - th) / 2).rounded(), width: tw, height: th)
        return NSSize(width: tw + Self.around, height: h)
    }

    /// Gone at once: the overlay ends.
    func close() {
        shown += 1
        isThere = false
        touch.orderOut(nil)
        panel.orderOut(nil)
    }
}

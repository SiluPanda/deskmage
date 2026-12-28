// The review card: a Red step waits here for a person.
//
// It reports a decision only for a mouse-down and mouse-up that both lack
// deskmage's synthetic tag, on an armed card (armed a short dwell after it
// appears, so a click already in flight cannot approve it). The agent's own
// clicks can never approve its actions.

import AppKit
import QuartzCore

@MainActor final class DecisionButton: NSView {
    let decision: OverlayEvent
    weak var card: ReviewCard?
    private let primary: Bool
    private var downValid = false
    private var over = false { didSet { needsDisplay = true } }
    private var down = false {
        didSet {
            needsDisplay = true
            if down != oldValue, let layer { Motion.scale(layer, to: down ? 0.96 : 1, Motion.quick) }
        }
    }

    init(title: String, decision: OverlayEvent, primary: Bool) {
        self.decision = decision
        self.primary = primary
        super.init(frame: .zero)
        wantsLayer = true
        layerContentsRedrawPolicy = .onSetNeedsDisplay
        layer?.cornerCurve = .continuous
        let label = NSTextField(labelWithString: title)
        label.font = NSFont.systemFont(ofSize: 13, weight: .semibold)
        label.textColor = primary ? .white : .labelColor
        label.alignment = .center
        label.translatesAutoresizingMaskIntoConstraints = false
        addSubview(label)
        NSLayoutConstraint.activate([
            label.centerXAnchor.constraint(equalTo: centerXAnchor),
            label.centerYAnchor.constraint(equalTo: centerYAnchor),
        ])
    }

    required init?(coder: NSCoder) { fatalError("not used") }

    nonisolated override var wantsUpdateLayer: Bool { true }

    /// Drawn anew whenever the system's look changes, too.
    override func updateLayer() {
        guard let layer else { return }
        layer.cornerRadius = bounds.height / 2
        let light: CGFloat = down ? 0.16 : over ? 0.08 : 0
        let color =
            primary
            ? (danger.blended(withFraction: light, of: down ? .black : .white) ?? danger)
            : NSColor.labelColor.withAlphaComponent(0.1 + light)
        let old = layer.presentation()?.backgroundColor ?? layer.backgroundColor
        layer.backgroundColor = color.cgColor
        guard let old else { return }
        let a = CABasicAnimation(keyPath: "backgroundColor")
        a.fromValue = old
        a.duration = 0.12
        layer.add(a, forKey: "light")
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        for a in trackingAreas { removeTrackingArea(a) }
        let what: NSTrackingArea.Options = [
            .mouseEnteredAndExited, .enabledDuringMouseDrag, .activeAlways, .inVisibleRect,
        ]
        addTrackingArea(NSTrackingArea(rect: .zero, options: what, owner: self))
    }

    override func mouseEntered(with e: NSEvent) {
        over = true
        down = downValid
    }

    override func mouseExited(with e: NSEvent) {
        over = false
        down = false
    }

    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    /// The whole button is the target, never its label.
    override func hitTest(_ p: NSPoint) -> NSView? { frame.contains(p) ? self : nil }

    override func mouseDown(with e: NSEvent) {
        downValid = card?.acceptsPhysical(e) ?? false
        down = downValid
    }

    override func mouseUp(with e: NSEvent) {
        let inside = bounds.contains(convert(e.locationInWindow, from: nil))
        let valid = downValid && inside && (card?.acceptsPhysical(e) ?? false)
        downValid = false
        down = false
        if valid { card?.decide(decision) }
    }

    /// For the next card.
    func reset() {
        downValid = false
        over = false
        down = false
    }
}

@MainActor final class ReviewCard {
    let panel: NSPanel
    private let face: NSView
    private let content = StageView()
    private let sign = NSImageView()
    private let title = NSTextField(wrappingLabelWithString: "")
    private let detail = NSTextField(wrappingLabelWithString: "")
    private let proceed = DecisionButton(title: "Continue", decision: .reviewContinue, primary: true)
    private let cancel = DecisionButton(title: "Cancel", decision: .reviewCancel, primary: false)
    private var requestId: UInt64?
    private var armed = false
    private var generation = 0
    private var spotlight: CAShapeLayer?
    /// What the shown card points at, to lay it out again when the screens
    /// change.
    private var target: CGRect?
    private static let width: CGFloat = 400
    static let dwell = 0.35

    /// The spotlight is on a canvas, which can go once the card has.
    var usesCanvas: Bool { spotlight != nil }
    /// The spotlight went.
    var left: (() -> Void)?

    init() {
        let size = NSSize(width: Self.width, height: 160)
        panel = NSPanel(
            contentRect: NSRect(origin: .zero, size: size),
            styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
        panel.isFloatingPanel = true
        panel.becomesKeyOnlyIfNeeded = true
        panel.hidesOnDeactivate = false
        panel.level = NSWindow.Level(rawValue: NSWindow.Level.statusBar.rawValue + 3)
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle]
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        face = Material.panel(size, radius: 24, content: content)
        let host = NSView(frame: NSRect(origin: .zero, size: size))
        host.wantsLayer = true
        face.autoresizingMask = [.width, .height]
        host.addSubview(face)
        panel.contentView = host

        let big = NSImage.SymbolConfiguration(pointSize: 25, weight: .semibold)
        sign.image = NSImage(systemSymbolName: "exclamationmark.triangle.fill", accessibilityDescription: "Attention")?
            .withSymbolConfiguration(big)
        sign.contentTintColor = danger
        title.font = NSFont.systemFont(ofSize: 14, weight: .semibold)
        title.textColor = .labelColor
        title.isSelectable = false
        title.maximumNumberOfLines = 3
        title.cell?.truncatesLastVisibleLine = true
        detail.font = NSFont.systemFont(ofSize: 12)
        detail.textColor = .secondaryLabelColor
        detail.isSelectable = false
        detail.maximumNumberOfLines = 4
        detail.cell?.truncatesLastVisibleLine = true
        for v in [sign, title, detail, cancel, proceed] as [NSView] { content.addSubview(v) }
        proceed.card = self
        cancel.card = self
    }

    /// As high as its texts need; the size it has then.
    private func layoutText() -> NSSize {
        let w = Self.width, edge: CGFloat = 20, x: CGFloat = 64
        let room = NSSize(width: w - x - edge, height: .greatestFiniteMagnitude)
        let th = ceil(title.sizeThatFits(room).height), dh = ceil(detail.sizeThatFits(room).height)
        sign.frame = NSRect(x: edge, y: edge - 2, width: 32, height: 30)
        title.frame = NSRect(x: x, y: edge, width: room.width, height: th)
        detail.frame = NSRect(x: x, y: edge + th + 4, width: room.width, height: dh)
        let y = max(edge + th + 4 + dh, edge + 30) + 18
        proceed.frame = NSRect(x: w - edge - 112, y: y, width: 112, height: 32)
        cancel.frame = NSRect(x: w - edge - 2 * 112 - 8, y: y, width: 112, height: 32)
        return NSSize(width: w, height: y + 32 + edge)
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
        title.stringValue = titleText
        detail.stringValue = detailText
        self.target = target
        for b in [proceed, cancel] { b.reset() }
        panel.alphaValue = 0
        place(canvases: canvases)
        Motion.fade(panel, to: 1)
        if let l = panel.contentView?.layer { Motion.scale(l, from: 0.95, to: 1, Motion.quick) }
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
        spotlight?.removeFromSuperlayer()
        spotlight = nil
        place(canvases: canvases)
        armAfterDwell(id)
    }

    private func armAfterDwell(_ id: UInt64) {
        let gen = generation
        arm(false)
        // Arm after a dwell: a click already in flight when the card
        // appears must not count as a decision about it.
        DispatchQueue.main.asyncAfter(deadline: .now() + Self.dwell) { [weak self] in
            MainActor.assumeIsolated {
                guard let self, self.generation == gen, self.requestId == id else { return }
                self.arm(true)
                self.panel.invalidateShadow()
                notify(.reviewArmed, id)
            }
        }
    }

    /// Whether clicks count, and the buttons show it.
    private func arm(_ yes: Bool) {
        armed = yes
        for b in [proceed, cancel] {
            guard let l = b.layer else { continue }
            Motion.fade(l, to: yes ? 1 : 0.55)
        }
    }

    /// Put the card (and the spotlight on its target) on `canvases`, and
    /// publish where it is.
    private func place(canvases: [Canvas]) {
        let screen = canvases.first(where: { c in
            target.map { c.contains(CGPoint(x: $0.midX, y: $0.midY)) } ?? false
        }) ?? canvases.first
        guard let canvas = screen else { return }
        let s = layoutText()
        let bounds = canvas.cgFrame.insetBy(dx: 12, dy: 12)
        var origin: CGPoint
        if let t = target {
            let below = t.maxY + 16 + s.height < bounds.maxY
            origin = CGPoint(
                x: min(max(bounds.minX, t.midX - s.width / 2), bounds.maxX - s.width),
                y: below ? t.maxY + 16 : max(bounds.minY, t.minY - 16 - s.height))
            light(canvas.local(t).insetBy(dx: -6, dy: -6), on: canvas)
        } else {
            origin = CGPoint(x: bounds.midX - s.width / 2, y: bounds.minY + 110)
        }
        let cgFrame = CGRect(origin: origin, size: s)
        panel.setFrame(toAppKit(cgFrame), display: true)
        panel.ignoresMouseEvents = false
        panel.orderFrontRegardless()
        guards.with { $0 = [cgFrame] }
        let toCGButton = { (b: NSView) -> CGRect in
            let inWindow = b.convert(b.bounds, to: nil)
            return toCG(self.panel.convertToScreen(inWindow))
        }
        cardButtons.with { $0 = ([toCGButton(proceed), toCGButton(cancel)], panel.windowNumber, toCG(panel.frame)) }
    }

    /// Everything but `hole` grows darker, and it gets a ring.
    private func light(_ hole: CGRect, on canvas: Canvas) {
        let outline = CGPath(roundedRect: hole, cornerWidth: 10, cornerHeight: 10, transform: nil)
        let sp = CAShapeLayer()
        let p = CGMutablePath()
        p.addRect(canvas.root.bounds)
        p.addPath(outline)
        sp.path = p
        sp.fillRule = .evenOdd
        sp.fillColor = NSColor(white: 0, alpha: 0.28).cgColor
        sp.frame = canvas.root.bounds
        let ring = CAShapeLayer()
        ring.path = outline
        ring.fillColor = nil
        ring.strokeColor = danger.cgColor
        ring.lineWidth = 3
        ring.bounds = canvas.root.bounds
        // It grows and shrinks around the hole.
        ring.anchorPoint = CGPoint(x: hole.midX / ring.bounds.width, y: hole.midY / ring.bounds.height)
        ring.position = CGPoint(x: hole.midX, y: hole.midY)
        sp.addSublayer(ring)
        canvas.show()
        Motion.still { canvas.root.addSublayer(sp) }
        Motion.fade(sp, from: 0, to: 1)
        Motion.pop(ring, from: 1.12)
        spotlight = sp
    }

    func hide() {
        generation += 1
        guard requestId != nil else { return }
        requestId = nil
        armed = false
        target = nil
        // From here on, clicks go to what is beneath it, while it fades.
        panel.ignoresMouseEvents = true
        guards.with { $0 = [] }
        cardButtons.with { $0 = ([], 0, .zero) }
        if let spotlight { Motion.drop(spotlight) }
        spotlight = nil
        let gen = generation
        Motion.fade(panel, to: 0) { [weak self] in
            guard let self, self.generation == gen else { return }
            self.panel.orderOut(nil)
            self.left?()
        }
    }

    /// Gone at once: the overlay ends.
    func close() {
        hide()
        generation += 1
        panel.orderOut(nil)
    }
}

// The command bar (⌃⌥Space) and the menu-bar item.
//
// The bar takes keys from its first moment, also while it still fades in.
// When it goes, the keys go back to the user's app at once: a double that
// takes neither keys nor clicks fades out in its place, and the pill grows
// out of it.

import AppKit
import QuartzCore

final class KeyablePanel: NSPanel {
    nonisolated override var canBecomeKey: Bool { true }
}

/// What the bar shows: the wand, the field, the microphone.
@MainActor private final class BarFace {
    static let size = NSSize(width: 640, height: 58)
    /// Room for the shadow around it.
    static let margin: CGFloat = 44
    let view: NSView
    let field = NSTextField()
    let microphone = NSImageView()

    init() {
        let content = StageView(frame: NSRect(origin: .zero, size: Self.size))
        view = Material.panel(Self.size, radius: Self.size.height / 2, content: content)
        let wand = NSImageView(frame: NSRect(x: 20, y: 15, width: 28, height: 28))
        wand.image = NSImage(systemSymbolName: "wand.and.stars", accessibilityDescription: nil)?
            .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 19, weight: .medium))
        wand.contentTintColor = .secondaryLabelColor
        content.addSubview(wand)
        field.frame = NSRect(x: 56, y: 15, width: Self.size.width - 56 - 56, height: 28)
        field.isBordered = false
        field.drawsBackground = false
        field.focusRingType = .none
        field.font = NSFont.systemFont(ofSize: 21)
        field.textColor = .labelColor
        field.cell?.usesSingleLineMode = true
        field.cell?.isScrollable = true
        content.addSubview(field)
        microphone.frame = NSRect(x: Self.size.width - 50, y: 16, width: 26, height: 26)
        microphone.image = NSImage(systemSymbolName: "waveform", accessibilityDescription: "Listening")?
            .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 18, weight: .semibold))
        microphone.contentTintColor = .systemRed
        microphone.isHidden = true
        content.addSubview(microphone)
    }

    /// Put the face into `panel`, in a layer that can grow and shrink.
    func fill(_ panel: NSPanel) {
        panel.contentView = Material.raised(view, Self.size, radius: Self.size.height / 2, margin: Self.margin)
    }

    static func panel(_ kind: NSPanel.Type) -> NSPanel {
        let p = kind.init(
            contentRect: NSRect(origin: .zero, size: size).insetBy(dx: -margin, dy: -margin), styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered, defer: false)
        p.isFloatingPanel = true
        p.hidesOnDeactivate = false
        p.level = NSWindow.Level(rawValue: NSWindow.Level.statusBar.rawValue + 2)
        p.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
        p.isOpaque = false
        p.backgroundColor = .clear
        p.hasShadow = false
        return p
    }
}

@MainActor final class CommandBar: NSObject, NSTextFieldDelegate {
    private let panel = BarFace.panel(KeyablePanel.self)
    private let face = BarFace()
    /// Stands in for the bar while it fades out.
    private lazy var double: (panel: NSPanel, face: BarFace) = {
        let (p, f) = (BarFace.panel(NSPanel.self), BarFace())
        p.ignoresMouseEvents = true
        f.field.isEditable = false
        f.fill(p)
        return (p, f)
    }()
    private var field: NSTextField { face.field }
    private let hearing = Hearing()
    /// What is typed or said answers a question.
    private var answering = false
    /// Counts how often it came or went.
    private var turns = 0
    /// A command was sent: its text, and where the bar was.
    var sent: ((_ text: String, _ from: NSRect) -> Void)?

    override init() {
        super.init()
        field.delegate = self
        face.fill(panel)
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
        ear(missing == nil)
    }

    /// The shortcut was let go: what was said counts as typed.
    func letGo() {
        guard hearing.isListening else { return }
        ear(false)
        hint("One moment…")
        hearing.finish()
    }

    /// The microphone is on, or off.
    private func ear(_ on: Bool) {
        let m = face.microphone
        m.isHidden = !on
        m.removeAllSymbolEffects()
        if on { m.addSymbolEffect(.variableColor.iterative, options: .repeating) }
    }

    private func heard(_ news: Hearing.News) {
        switch news {
        case .words(let text): field.stringValue = text
        case .slow(let why): hint(why)
        case .end(let text):
            field.stringValue = text
            submit()
        case .nothing(let why):
            ear(false)
            tell(why)
        }
    }

    /// What the empty field is for.
    private func hint(_ text: String) { fill(text, .placeholderTextColor) }

    /// What the user should read.
    func tell(_ text: String) { fill(text, .labelColor) }

    /// Show `text` while the field is empty, in letters that let all of it
    /// fit.
    private func fill(_ text: String, _ color: NSColor) {
        let most: CGFloat = 21
        var size = most
        let width = field.frame.width - 8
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
        let from = panel.frame.insetBy(dx: BarFace.margin, dy: BarFace.margin)
        if !text.isEmpty { notify(.command, 0, text) }
        hide()
        // Seen at once, before the command starts.
        if !text.isEmpty { sent?(text, from) }
    }

    func show() {
        guard let screen = NSScreen.main ?? NSScreen.screens.first else { return }
        turns += 1
        let s = panel.frame.size
        panel.setFrameOrigin(
            NSPoint(x: (screen.frame.midX - s.width / 2).rounded(), y: screen.visibleFrame.maxY - 190 - BarFace.margin))
        if !isShown {
            panel.alphaValue = 0
            if let l = panel.contentView?.layer { Motion.scale(l, from: 0.96, to: 1, Motion.quick) }
        }
        barAt.with { $0 = toCG(panel.frame.insetBy(dx: BarFace.margin, dy: BarFace.margin)) }
        panel.makeKeyAndOrderFront(nil)
        panel.makeFirstResponder(field)
        Motion.fade(panel, to: 1)
        Hearing.prepare()
        notify(.commandBarShown)
    }

    func hide() {
        guard panel.isVisible else { return }
        turns += 1
        hearing.cancel()
        fadeDouble()
        ear(false)
        invite()
        field.stringValue = ""
        panel.orderOut(nil)
        barAt.with { $0 = .zero }
        notify(.commandBarHidden)
    }

    /// The bar's double takes its place, and fades.
    private func fadeDouble() {
        let (p, f) = double
        f.field.placeholderAttributedString = field.placeholderAttributedString
        f.field.stringValue = field.stringValue
        p.setFrame(panel.frame, display: true)
        p.alphaValue = panel.alphaValue
        if let l = p.contentView?.layer { Motion.scale(l, from: 1, to: 0.97, Motion.quick) }
        p.order(.below, relativeTo: panel.windowNumber)
        let this = turns
        Motion.fade(p, to: 0) { [weak self] in
            guard let self, self.turns == this else { return }
            p.orderOut(nil)
        }
    }

    /// Gone at once: the overlay ends.
    func close() {
        hide()
        turns += 1
        double.panel.orderOut(nil)
    }

    /// The user types: that counts, and not what they said before, whose
    /// words may still come.
    func controlTextDidChange(_ note: Notification) {
        hearing.cancel()
        ear(false)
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


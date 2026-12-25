// The window that asks for the permissions the app cannot work without.
//
// Only the user can grant them, in System Settings. The window says what
// each is for, leads to its switch, and ticks it off once it is on. When all
// are, the app starts anew by itself. macOS tells a running process only
// what was granted when it first asked, so a copy of the program that ends
// at once (`deskmage permissions`) looks what is granted meanwhile.
//
// Main thread only, before the overlay runs.

import AppKit

/// A permission as the user meets it.
private struct Needed {
    /// Its bits in `od_permissions`.
    let bits: UInt32
    /// What System Settings calls it.
    let name: String
    let why: String
    /// Where its switch is.
    let pane: String
    /// What `tccutil` calls the entries behind it.
    let entries: [String]
}

/// Its name is a new one since macOS 27.
private var accessibility: String {
    if #available(macOS 27, *) { "Device Control and Data Access" } else { "Accessibility" }
}

private let everyPermission = [
    Needed(
        // Posting events comes with it.
        bits: 1 << 0 | 1 << 3, name: accessibility,
        why: "To read what is in a window, and to click and type for you.",
        pane: "Privacy_Accessibility", entries: ["Accessibility", "PostEvent"]),
    Needed(
        bits: 1 << 1, name: "Screen & System Audio Recording",
        why: "To see your screen. macOS may ask once more when Deskmage starts: click Allow.",
        pane: "Privacy_ScreenCapture", entries: ["ScreenCapture"]),
    Needed(
        bits: 1 << 2, name: "Input Monitoring",
        why: "To notice when you press Esc twice, which stops everything.",
        pane: "Privacy_ListenEvent", entries: ["ListenEvent"]),
]

/// A button that also counts the click that brings its window to the front.
private final class EagerButton: NSButton {
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
}

@MainActor final class PermissionWindow: NSObject, NSWindowDelegate {
    private struct Row {
        let needed: Needed
        let mark: NSImageView
        let button: NSButton
    }

    let window: NSWindow
    private var rows: [Row] = []
    private let hint = NSTextField(
        wrappingLabelWithString: "Is a switch on already? After an update, macOS wants to be asked again: "
            + "remove Deskmage from that list with “−”, then click Turn On… here.")
    private let wanted: UInt32
    private var granted: UInt32 = 0
    private var timer: Timer?
    /// A look at what is granted is under way.
    private var looking = false
    /// Looks since the user last went to turn one on.
    private var looks: Int?
    /// The permissions whose old entries are cleared.
    private var cleared: UInt32 = 0
    /// After so many, it seems not to work: say what may help.
    private static let patience = 20
    static let width: CGFloat = 500

    /// `wanted`: what the app needs, as bits; `granted`: what it has.
    init(wanted: UInt32, granted: UInt32) {
        self.wanted = wanted
        window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: Self.width, height: 300),
            styleMask: [.titled, .closable], backing: .buffered, defer: false)
        super.init()
        window.title = "Deskmage"
        window.isReleasedWhenClosed = false
        window.delegate = self
        window.contentView = layOut()
        show(granted)
        window.setContentSize(window.contentView?.fittingSize ?? window.frame.size)
    }

    private func layOut() -> NSView {
        let icon = NSImageView(image: NSApp.applicationIconImage)
        icon.widthAnchor.constraint(equalToConstant: 56).isActive = true
        icon.heightAnchor.constraint(equalToConstant: 56).isActive = true
        let title = NSTextField(labelWithString: "Deskmage needs your permission")
        title.font = .systemFont(ofSize: 17, weight: .semibold)
        let about = Self.text(
            "macOS lets only you turn these on, in System Settings. Deskmage starts by itself once they are on.")
        let head = NSStackView(views: [icon, Self.column([title, about], spacing: 4)])
        head.spacing = 14
        head.alignment = .centerY

        var parts: [NSView] = [head]
        for needed in everyPermission where needed.bits & wanted != 0 {
            let mark = NSImageView()
            mark.symbolConfiguration = .init(pointSize: 18, weight: .regular)
            mark.widthAnchor.constraint(equalToConstant: 24).isActive = true
            let name = NSTextField(labelWithString: needed.name)
            name.font = .systemFont(ofSize: 13, weight: .semibold)
            let button = EagerButton(title: "Turn On…", target: self, action: #selector(turnOn(_:)))
            button.tag = rows.count
            button.setContentHuggingPriority(.required, for: .horizontal)
            button.setContentCompressionResistancePriority(.required, for: .horizontal)
            let about = Self.column([name, Self.text(needed.why)], spacing: 2)
            about.setHuggingPriority(.init(1), for: .horizontal)
            let line = NSStackView(views: [mark, about, button])
            line.distribution = .fill
            line.spacing = 12
            line.alignment = .centerY
            line.widthAnchor.constraint(equalToConstant: Self.width - 48).isActive = true
            rows.append(Row(needed: needed, mark: mark, button: button))
            parts.append(line)
        }
        hint.font = .systemFont(ofSize: 11)
        hint.textColor = .secondaryLabelColor
        hint.isSelectable = false
        hint.isHidden = true
        parts.append(hint)
        let quit = EagerButton(title: "Quit", target: self, action: #selector(leave))
        let foot = NSStackView(views: [NSView(), quit])
        foot.widthAnchor.constraint(equalToConstant: Self.width - 48).isActive = true
        parts.append(foot)

        let all = Self.column(parts, spacing: 18)
        all.edgeInsets = NSEdgeInsets(top: 22, left: 24, bottom: 18, right: 24)
        all.widthAnchor.constraint(equalToConstant: Self.width).isActive = true
        return all
    }

    private static func column(_ views: [NSView], spacing: CGFloat) -> NSStackView {
        let s = NSStackView(views: views)
        s.orientation = .vertical
        s.alignment = .leading
        s.spacing = spacing
        return s
    }

    private static func text(_ s: String) -> NSTextField {
        let t = NSTextField(wrappingLabelWithString: s)
        t.font = .systemFont(ofSize: 12)
        t.textColor = .secondaryLabelColor
        t.isSelectable = false
        t.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        return t
    }

    /// Until all is granted (true), or the user quits.
    func run() -> Bool {
        window.center()
        window.makeKeyAndOrderFront(nil)
        NSApp.activate()
        let t = Timer(timeInterval: 1, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.look() }
        }
        RunLoop.main.add(t, forMode: .common)
        timer = t
        NSApp.run()
        timer?.invalidate()
        timer = nil
        window.delegate = nil
        window.close()
        return isComplete
    }

    private var isComplete: Bool { granted & wanted == wanted }

    /// The system lists the app at the switch only once the app has asked,
    /// and shows a window of its own about it the first time.
    @objc private func turnOn(_ sender: NSButton) {
        let needed = rows[sender.tag].needed
        clearOldEntries(of: needed)
        _ = od_request_permissions(needed.bits & 0b111)
        if let pane = URL(string: "x-apple.systempreferences:com.apple.preference.security?\(needed.pane)") {
            NSWorkspace.shared.open(pane)
        }
        looks = 0
    }

    /// What another build of Deskmage was allowed does not count for this
    /// one, if macOS cannot tell that they belong together. Its entry stays all
    /// the same: a switch that is on, and does nothing. So it goes first, and
    /// the system lists this build afresh.
    ///
    /// Once for each permission, as the next click may come just after the user
    /// has turned it on. And only in the app as the system starts it: under a
    /// terminal, the permission looked for is the terminal's.
    private func clearOldEntries(of needed: Needed) {
        guard cleared & needed.bits == 0, getppid() == 1, let app = Bundle.main.bundleIdentifier
        else { return }
        cleared |= needed.bits
        for entry in needed.entries {
            let reset = Process()
            reset.executableURL = URL(fileURLWithPath: "/usr/bin/tccutil")
            reset.arguments = ["reset", entry, app]
            reset.standardOutput = FileHandle.nullDevice
            reset.standardError = FileHandle.nullDevice
            // Without it the hint says what to do by hand.
            if (try? reset.run()) != nil { reset.waitUntilExit() }
        }
    }

    @objc private func leave() { stop() }

    func windowWillClose(_ notification: Notification) { stop() }

    private func stop() {
        NSApp.stop(nil)
        // stop() takes effect once an event has been processed.
        if let e = NSEvent.otherEvent(
            with: .applicationDefined, location: .zero, modifierFlags: [], timestamp: 0,
            windowNumber: 0, context: nil, subtype: 0, data1: 0, data2: 0)
        {
            NSApp.postEvent(e, atStart: true)
        }
    }

    private func look() {
        guard !looking, let program = Bundle.main.executableURL else { return }
        looking = true
        let copy = Process(), out = Pipe()
        copy.executableURL = program
        copy.arguments = ["permissions"]
        copy.standardOutput = out
        copy.standardError = FileHandle.nullDevice
        copy.terminationHandler = { [weak self] _ in
            let said = String(decoding: out.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
            let bits = UInt32(said.trimmingCharacters(in: .whitespacesAndNewlines))
            DispatchQueue.main.async { MainActor.assumeIsolated { self?.looked(bits) } }
        }
        do { try copy.run() } catch { looking = false }
    }

    private func looked(_ bits: UInt32?) {
        looking = false
        if let n = looks {
            looks = n + 1
            if n >= Self.patience && hint.isHidden {
                hint.isHidden = false
                window.setContentSize(window.contentView?.fittingSize ?? window.frame.size)
            }
        }
        guard let bits, bits != granted else { return }
        let news = bits & ~granted & wanted != 0
        show(bits)
        if isComplete { return stop() }
        // One is on: back here for the next.
        if news {
            looks = nil
            window.orderFrontRegardless()
            NSApp.activate()
        }
    }

    /// Tick off what is granted. Return presses the button of the next.
    private func show(_ bits: UInt32) {
        granted = bits
        var next = true
        for r in rows {
            let on = r.needed.bits & wanted & ~bits == 0
            r.mark.image = NSImage(
                systemSymbolName: on ? "checkmark.circle.fill" : "circle",
                accessibilityDescription: on ? "On" : "Off")
            r.mark.contentTintColor = on ? .systemGreen : .tertiaryLabelColor
            r.button.isHidden = on
            r.button.keyEquivalent = !on && next ? "\r" : ""
            if !on { next = false }
        }
    }
}

/// Ask for the permissions in `wanted` (bits as in `od_permissions`), in a
/// window. 1: all are granted and the app was started anew; 2: all are
/// granted, and whoever started this must do it again (it is no app); 0: the
/// user quit; -1: not on the main thread.
@_cdecl("od_ask_permissions")
public func od_ask_permissions(_ wanted: UInt32) -> Int32 {
    guard Thread.isMainThread else { return -1 }
    return MainActor.assumeIsolated {
        let app = NSApplication.shared
        // In the Dock, to come back to from System Settings.
        app.setActivationPolicy(.regular)
        let ask = PermissionWindow(wanted: wanted, granted: od_permissions())
        guard withExtendedLifetime(ask, { ask.run() }) else { return 0 }
        let bundle = Bundle.main.bundleURL
        guard bundle.pathExtension == "app" else { return 2 }
        let open = Process()
        open.executableURL = URL(fileURLWithPath: "/usr/bin/open")
        open.arguments = ["-n", bundle.path]
        guard (try? open.run()) != nil else { return 2 }
        open.waitUntilExit()
        return open.terminationStatus == 0 ? 1 : 2
    }
}

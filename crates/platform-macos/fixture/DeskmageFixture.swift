// DeskmageFixture — a small, deterministic AppKit app that deskmage's macOS
// tests and real-device benchmarks drive instead of the user's own apps.
//
// It shows a window with a text field ("Name"), a secure field ("Password"),
// buttons ("Save", "Delete", "Add Row"), a slider ("Volume"), a check box
// ("Sync"), a table whose rows open and have a menu, a large OCR caption and
// an animated banner; it has a menu "Rows" at the top of the screen (seen
// only while the app is active); and it reports everything that happens to it on
// stdout, one event per line, so tests can verify effects without trusting
// the accessibility API they are testing:
//
//   ready pid=<pid> window=<id> frame=<x>,<y>,<w>,<h> banner=<x>,<y>,<w>,<h> …
//   event pressed Save
//   event selected <row>    event opened <row>    event menu <row>
//   event command <title>   (of the menu at the top of the screen)
//   event loaded            (--page: the web page is there)
//   event heard <text>      (--page: its field told the page of a change)
//   event value Name=<text>
//   event value Password len=<n>        (never the password itself)
//   event key down code=<kc> synthetic=<0|1>
//   event mouse down at=<x>,<y> synthetic=<0|1>
//   event scroll dx=<dx> dy=<dy> synthetic=<0|1>   (AppKit deltas: dy > 0 is up)
//   event moved frame=<x>,<y>,<w>,<h>
//   event step over         (--text: a change that can be undone is complete)
//
// Frames are in global points with a top-left origin (CoreGraphics space).
// Commands arrive on stdin, one per line: `quit`, `move <x> <y>`,
// `add-row <text>`, `set-status <text>`, `set-password <text>`,
// `banner on|off`, `cover` (put something over the banner), `sheet` (a
// dialog of the window, all of which is the button "Keep"), `close-menu`,
// `activate`, `close-row`, `ping` (→ `pong`), and `dump`
// (→ `state name=… password_len=… status=… rows=… volume=… sync=…
// selected=…`, read from the controls themselves), and `bold` (→ `bold
// Packing|red`, what is bold in the text), and `stall <ms>` (→ `event stalls`:
// the next one to ask what "Continue" is in waits so long for the answer, and
// all others with it). The app exits when stdin closes, so
// a crashed test never leaves a fixture behind.
//
// Options: --x <pt> --y <pt> (top-left of the window), --no-banner,
// --regular (Dock icon; default is an accessory app that never takes focus),
// --crowd <n> (a strip with n bare accessibility elements, after every
// other control, so a depth-first walk reaches them first), --page (a web
// page that says it is https://fixture.example/inbox; nothing is loaded
// from the network), --text (a text, "Notes", with bold words in it; and a
// field, "Nickname", in the label that names it), --busy (what looks like the
// page https://fixture.example/pay with the button "Continue"; see `stall`).

import AppKit
import QuartzCore
import WebKit

/// Tag carried by deskmage's synthetic events (eventSourceUserData). Must
/// match `OD_SYNTHETIC_TAG` in the bridge.
let odSyntheticTag: Int64 = 0x6465_736B_6D61_6765  // "deskmage"

func emit(_ line: String) {
    FileHandle.standardOutput.write(Data((line + "\n").utf8))
}

@MainActor
func topLeftFrame(_ r: NSRect) -> NSRect {
    // AppKit's global space has a bottom-left origin on the primary screen.
    let primaryHeight = NSScreen.screens.first?.frame.height ?? 0
    return NSRect(x: r.minX, y: primaryHeight - r.maxY, width: r.width, height: r.height)
}

func fmt(_ r: NSRect) -> String {
    String(format: "%.0f,%.0f,%.0f,%.0f", r.minX, r.minY, r.width, r.height)
}

func isSynthetic(_ e: NSEvent) -> Int {
    guard let cg = e.cgEvent else { return 0 }
    return cg.getIntegerValueField(.eventSourceUserData) == odSyntheticTag ? 1 : 0
}

struct Options {
    var x: CGFloat = 40
    var y: CGFloat = 80
    var banner = true
    var regular = false
    var crowd = 0
    var page = false
    var text = false
    var busy = false

    init(_ args: [String]) {
        var it = args.dropFirst().makeIterator()
        while let a = it.next() {
            switch a {
            case "--x": x = CGFloat(Double(it.next() ?? "") ?? 40)
            case "--y": y = CGFloat(Double(it.next() ?? "") ?? 80)
            case "--no-banner": banner = false
            case "--regular": regular = true
            case "--crowd": crowd = max(0, Int(it.next() ?? "") ?? 0)
            case "--page": page = true
            case "--text": text = true
            case "--busy": busy = true
            default: break
            }
        }
    }
}

/// A strip whose accessibility children are `count` bare text elements,
/// with no views behind them.
final class Crowd: NSView {
    private var people: [NSAccessibilityElement] = []

    init(frame: NSRect, count: Int) {
        super.init(frame: frame)
        setAccessibilityElement(true)
        setAccessibilityRole(.group)
        setAccessibilityLabel("Crowd")
        people = (0..<count).map { i in
            let e = NSAccessibilityElement()
            e.setAccessibilityRole(.staticText)
            e.setAccessibilityValue("person \(i)")
            e.setAccessibilityParent(self)
            e.setAccessibilityFrameInParentSpace(NSRect(x: CGFloat(i % 100), y: 0, width: 4, height: 4))
            return e
        }
    }

    required init?(coder: NSCoder) { nil }

    override func accessibilityChildren() -> [Any]? { people }
}

/// What a browser tells of a page with one button in it.
final class Page: NSView {
    /// Says what it is in, late if it was told so.
    final class Button: NSAccessibilityElement {
        nonisolated(unsafe) weak var page: NSView?
        nonisolated(unsafe) var stall = 0

        override func accessibilityParent() -> Any? {
            if stall > 0 {
                let wait = DispatchTime.now() + .milliseconds(stall)
                stall = 0
                _ = DispatchSemaphore(value: 0).wait(timeout: wait)
            }
            return page
        }
    }

    let button = Button()

    override init(frame: NSRect) {
        super.init(frame: frame)
        setAccessibilityElement(true)
        setAccessibilityRole(NSAccessibility.Role(rawValue: "AXWebArea"))
        setAccessibilityURL(URL(string: "https://fixture.example/pay"))
        button.page = self
        button.setAccessibilityRole(.button)
        button.setAccessibilityLabel("Continue")
    }

    required init?(coder: NSCoder) { nil }

    override func accessibilityChildren() -> [Any]? { [button] }
    override func accessibilityHitTest(_ point: NSPoint) -> Any? { button }

    /// To be called once the window is where it stays.
    func place() {
        guard let window else { return }
        button.setAccessibilityFrame(window.convertToScreen(convert(bounds, to: nil)))
    }
}

/// A label with the field that it names in it, as Firefox tells of those in a
/// page. The field shows "Dana".
final class Label: NSView {
    private var parts: [NSAccessibilityElement] = []

    override init(frame: NSRect) {
        super.init(frame: frame)
        setAccessibilityElement(true)
        setAccessibilityRole(.group)
        func part(_ role: NSAccessibility.Role, _ value: String, x: CGFloat) -> NSAccessibilityElement {
            let e = NSAccessibilityElement()
            e.setAccessibilityRole(role)
            e.setAccessibilityValue(value)
            e.setAccessibilityParent(self)
            e.setAccessibilityFrameInParentSpace(NSRect(x: x, y: 0, width: 50, height: 16))
            return e
        }
        let field = part(.textField, "Dana", x: 55)
        let shown = part(.staticText, "Dana", x: 55)
        shown.setAccessibilityParent(field)
        field.setAccessibilityChildren([shown])
        field.setAccessibilityTitleUIElement(self)
        parts = [part(.staticText, "Nickname", x: 0), field]
    }

    required init?(coder: NSCoder) { nil }

    override func accessibilityChildren() -> [Any]? { parts }
}

@MainActor
final class Fixture: NSObject, NSApplicationDelegate, NSTableViewDataSource, NSTableViewDelegate,
    NSTextFieldDelegate, NSWindowDelegate, NSMenuDelegate, NSMenuItemValidation,
    WKNavigationDelegate, WKScriptMessageHandler
{
    let opts: Options
    var window: NSWindow!
    let name = NSTextField()
    let password = NSSecureTextField()
    let status = NSTextField(labelWithString: "Ready")
    let caption = NSTextField(labelWithString: "Quarterly Report 2026")
    let table = NSTableView()
    let volume = NSSlider(value: 20, minValue: 0, maxValue: 200, target: nil, action: nil)
    let sync = NSButton(checkboxWithTitle: "Sync", target: nil, action: nil)
    let notes = NSTextView(frame: NSRect(x: 380, y: 90, width: 120, height: 80))
    let banner = NSView()
    let busy = Page(frame: .zero)
    let stripe = CALayer()
    var rows = ["Groceries", "Trip ideas", "Q4 deck"]
    var saves = 0
    var monitors: [Any] = []

    init(_ opts: Options) {
        self.opts = opts
    }

    func applicationDidFinishLaunching(_ note: Notification) {
        let w: CGFloat = 520
        let h: CGFloat = 440
        let primaryHeight = NSScreen.screens.first?.frame.height ?? 900
        let rect = NSRect(x: opts.x, y: primaryHeight - opts.y - h, width: w, height: h)
        window = NSWindow(
            contentRect: rect, styleMask: [.titled, .closable], backing: .buffered, defer: false)
        window.title = "Deskmage Fixture"
        window.isReleasedWhenClosed = false
        window.level = .floating
        window.delegate = self
        let root = NSView(frame: NSRect(x: 0, y: 0, width: w, height: h))
        window.contentView = root

        // Animated banner along the top: changes on every display refresh,
        // driven by the render server (no work in this process).
        banner.frame = NSRect(x: 0, y: h - 36, width: w, height: 36)
        banner.wantsLayer = true
        banner.layer?.backgroundColor = NSColor(calibratedRed: 0.1, green: 0.2, blue: 0.5, alpha: 1).cgColor
        stripe.frame = CGRect(x: -120, y: 0, width: 120, height: 36)
        stripe.backgroundColor = NSColor(calibratedRed: 1.0, green: 0.8, blue: 0.2, alpha: 1).cgColor
        banner.layer?.addSublayer(stripe)
        banner.setAccessibilityElement(true)
        banner.setAccessibilityRole(.group)
        banner.setAccessibilityLabel("Promo banner")
        root.addSubview(banner)
        setBanner(opts.banner)

        caption.font = NSFont.systemFont(ofSize: 28, weight: .semibold)
        caption.frame = NSRect(x: 20, y: h - 86, width: 480, height: 40)
        root.addSubview(caption)

        let nameLabel = NSTextField(labelWithString: "Name")
        nameLabel.frame = NSRect(x: 20, y: h - 124, width: 90, height: 22)
        root.addSubview(nameLabel)
        name.frame = NSRect(x: 120, y: h - 126, width: 240, height: 24)
        name.placeholderString = "Your name"
        name.setAccessibilityLabel("Name")
        name.delegate = self
        root.addSubview(name)

        let passLabel = NSTextField(labelWithString: "Password")
        passLabel.frame = NSRect(x: 20, y: h - 158, width: 90, height: 22)
        root.addSubview(passLabel)
        password.frame = NSRect(x: 120, y: h - 160, width: 240, height: 24)
        password.setAccessibilityLabel("Password")
        password.delegate = self
        root.addSubview(password)

        let save = NSButton(title: "Save", target: self, action: #selector(pressed(_:)))
        save.frame = NSRect(x: 380, y: h - 128, width: 110, height: 28)
        root.addSubview(save)
        let delete = NSButton(title: "Delete", target: self, action: #selector(pressed(_:)))
        delete.frame = NSRect(x: 380, y: h - 162, width: 110, height: 28)
        root.addSubview(delete)
        let add = NSButton(title: "Add Row", target: self, action: #selector(addRowPressed(_:)))
        add.frame = NSRect(x: 380, y: h - 196, width: 110, height: 28)
        root.addSubview(add)

        volume.frame = NSRect(x: 380, y: h - 228, width: 110, height: 24)
        volume.setAccessibilityLabel("Volume")
        root.addSubview(volume)
        sync.frame = NSRect(x: 380, y: h - 256, width: 110, height: 22)
        root.addSubview(sync)

        let column = NSTableColumn(identifier: NSUserInterfaceItemIdentifier("item"))
        column.title = "Item"
        column.width = 320
        table.addTableColumn(column)
        table.headerView = nil
        table.dataSource = self
        table.delegate = self
        table.setAccessibilityLabel("Items")
        table.target = self
        table.doubleAction = #selector(rowOpened(_:))
        let menu = NSMenu()
        menu.addItem(withTitle: "Rename", action: nil, keyEquivalent: "")
        menu.delegate = self
        table.menu = menu
        let scroll = NSScrollView(frame: NSRect(x: 20, y: 50, width: 340, height: 180))
        scroll.documentView = table
        scroll.hasVerticalScroller = true
        root.addSubview(scroll)

        status.frame = NSRect(x: 20, y: 16, width: 480, height: 22)
        status.setAccessibilityLabel("Status")
        root.addSubview(status)

        NSApp.mainMenu = commands()
        if opts.crowd > 0 {
            root.addSubview(Crowd(frame: NSRect(x: 380, y: 60, width: 110, height: 20), count: opts.crowd))
        }

        if opts.page {
            let config = WKWebViewConfiguration()
            config.userContentController.add(self, name: "heard")
            let page = WKWebView(frame: NSRect(x: 380, y: 90, width: 120, height: 80), configuration: config)
            page.navigationDelegate = self
            root.addSubview(page)
            page.loadHTMLString(
                """
                <title>Inbox</title><button>Reply</button><input aria-label="To" size="8">
                <script>
                document.querySelector("input").addEventListener(
                    "input", e => webkit.messageHandlers.heard.postMessage(e.target.value))
                </script>
                """, baseURL: URL(string: "https://fixture.example/inbox"))
        }

        if opts.busy {
            busy.frame = NSRect(x: 380, y: 60, width: 110, height: 20)
            root.addSubview(busy)
            busy.place()
        }

        if opts.text {
            root.addSubview(Label(frame: NSRect(x: 380, y: 60, width: 110, height: 16)))
            let plain = NSFont.systemFont(ofSize: 11)
            let text = NSMutableAttributedString(
                string: "Packing for the lake: passport, socks and a red hat.", attributes: [.font: plain])
            for word in ["Packing", "red"] {
                let range = (text.string as NSString).range(of: word)
                text.addAttribute(.font, value: NSFont.boldSystemFont(ofSize: 11), range: range)
            }
            notes.textStorage?.setAttributedString(text)
            notes.setAccessibilityLabel("Notes")
            notes.allowsUndo = true
            root.addSubview(notes)
            monitors.append(
                NotificationCenter.default.addObserver(
                    forName: .NSUndoManagerDidCloseUndoGroup, object: nil, queue: nil
                ) { _ in emit("event step over") })
        }

        monitors.append(
            NSEvent.addLocalMonitorForEvents(matching: [.keyDown, .keyUp]) { e in
                emit("event key \(e.type == .keyDown ? "down" : "up") code=\(e.keyCode) synthetic=\(isSynthetic(e))")
                return e
            } as Any)
        monitors.append(
            NSEvent.addLocalMonitorForEvents(matching: [.flagsChanged]) { e in
                emit("event flags \(e.modifierFlags.intersection(.deviceIndependentFlagsMask).rawValue) synthetic=\(isSynthetic(e))")
                return e
            } as Any)
        monitors.append(
            NSEvent.addLocalMonitorForEvents(matching: [.scrollWheel]) { e in
                MainActor.assumeIsolated {
                    emit(String(format: "event scroll dx=%.0f dy=%.0f synthetic=%d",
                                e.scrollingDeltaX, e.scrollingDeltaY, isSynthetic(e)))
                }
                return e
            } as Any)
        monitors.append(
            NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .leftMouseUp]) { e in
                MainActor.assumeIsolated {
                    // Where AppKit will hit-test the event (not where the
                    // pointer is: posted events need not move it).
                    let p = e.window.map { $0.convertPoint(toScreen: e.locationInWindow) } ?? NSEvent.mouseLocation
                    let primaryHeight = NSScreen.screens.first?.frame.height ?? 0
                    emit(String(format: "event mouse %@ at=%.0f,%.0f synthetic=%d",
                                e.type == .leftMouseDown ? "down" : "up", p.x, primaryHeight - p.y,
                                isSynthetic(e)))
                }
                return e
            } as Any)

        if opts.regular {
            window.makeKeyAndOrderFront(nil)
            NSApp.activate()
        } else {
            // Visible above other windows, but never takes keyboard focus.
            window.orderFrontRegardless()
        }
        readCommands()
        reportReadyWhenOnScreen()
    }

    private var readyReported = false
    private var occlusionObserver: Any?

    /// `ready` means the window server shows the window (so screen capture
    /// and window lists can see it), not merely that AppKit ordered it in.
    func reportReadyWhenOnScreen() {
        if window.occlusionState.contains(.visible) {
            reportReady()
            return
        }
        occlusionObserver = NotificationCenter.default.addObserver(
            forName: NSWindow.didChangeOcclusionStateNotification, object: window, queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self, self.window.occlusionState.contains(.visible) else { return }
                self.reportReady()
            }
        }
    }

    func reportReady() {
        guard !readyReported else { return }
        readyReported = true
        if let o = occlusionObserver { NotificationCenter.default.removeObserver(o) }
        let frame = topLeftFrame(window.frame)
        let bannerRect = topLeftFrame(window.convertToScreen(banner.convert(banner.bounds, to: nil)))
        let secure = topLeftFrame(window.convertToScreen(password.convert(password.bounds, to: nil)))
        let cap = topLeftFrame(window.convertToScreen(caption.convert(caption.bounds, to: nil)))
        emit("ready pid=\(getpid()) window=\(window.windowNumber) frame=\(fmt(frame)) banner=\(fmt(bannerRect)) secure=\(fmt(secure)) caption=\(fmt(cap))")
    }

    func setBanner(_ on: Bool) {
        stripe.removeAllAnimations()
        guard on else { return }
        let a = CABasicAnimation(keyPath: "position.x")
        a.fromValue = -60
        a.toValue = banner.frame.width + 60
        a.duration = 1.2
        a.repeatCount = .infinity
        stripe.add(a, forKey: "slide")
    }

    @objc func pressed(_ sender: NSButton) {
        emit("event pressed \(sender.title)")
        if sender.title == "Save" {
            saves += 1
            status.stringValue = "Saved \(saves)"
        } else {
            status.stringValue = "\(sender.title) pressed"
        }
    }

    /// The menus at the top of the screen. Without shortcuts: they would
    /// take keys from the tests.
    func commands() -> NSMenu {
        func item(_ title: String, enabled: Bool = true, on: Bool = false) -> NSMenuItem {
            let i = NSMenuItem(title: title, action: #selector(commandChosen(_:)), keyEquivalent: "")
            i.target = self
            i.isEnabled = enabled
            i.state = on ? .on : .off
            return i
        }
        func menu(_ title: String, _ items: [NSMenuItem]) -> NSMenuItem {
            let holder = NSMenuItem(title: title, action: nil, keyEquivalent: "")
            let m = NSMenu(title: title)
            m.autoenablesItems = false
            items.forEach(m.addItem)
            holder.submenu = m
            return holder
        }
        // AppKit asks `validateMenuItem` about this one.
        let edit = menu("Edit", [item("Clear Name")])
        edit.submenu?.autoenablesItems = true
        let bar = NSMenu()
        bar.addItem(menu("Deskmage Fixture", [item("About Deskmage Fixture")]))
        bar.addItem(edit)
        bar.addItem(
            menu(
                "Rows",
                [
                    item("Add Another Row"), .separator(),
                    menu("Remove Rows", [item("Last One"), item("Every One", enabled: false)]),
                    item("Keep Sorted", on: true),
                ]))
        return bar
    }

    func validateMenuItem(_ item: NSMenuItem) -> Bool {
        item.title != "Clear Name" || !name.stringValue.isEmpty
    }

    @objc func commandChosen(_ sender: NSMenuItem) {
        emit("event command \(sender.title)")
    }

    @objc func addRowPressed(_ sender: NSButton) {
        emit("event pressed Add Row")
        addRow("Row \(rows.count + 1)")
    }

    func addRow(_ text: String) {
        rows.append(text)
        table.reloadData()
        emit("event rows \(rows.count)")
    }

    @objc func rowOpened(_ sender: NSTableView) {
        emit("event opened \(row(sender.clickedRow))")
    }

    func menuWillOpen(_ menu: NSMenu) {
        emit("event menu \(row(table.clickedRow))")
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        emit("event loaded")
    }

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
        emit("event heard \(message.body)")
    }

    func row(_ i: Int) -> String { rows.indices.contains(i) ? rows[i] : "-" }

    func controlTextDidChange(_ note: Notification) {
        guard let field = note.object as? NSTextField else { return }
        if field === password {
            emit("event value Password len=\(password.stringValue.count)")
        } else if field === name {
            emit("event value Name=\(name.stringValue)")
        }
    }

    func windowDidMove(_ note: Notification) {
        emit("event moved frame=\(fmt(topLeftFrame(window.frame)))")
    }

    func numberOfRows(in tableView: NSTableView) -> Int { rows.count }

    func tableView(_ tableView: NSTableView, viewFor col: NSTableColumn?, row: Int) -> NSView? {
        let cell = NSTextField(labelWithString: rows[row])
        cell.identifier = NSUserInterfaceItemIdentifier("cell")
        return cell
    }

    func tableViewSelectionDidChange(_ note: Notification) {
        emit("event selected \(row(table.selectedRow))")
    }

    func handle(_ line: String) {
        let parts = line.split(separator: " ", maxSplits: 1).map(String.init)
        guard let cmd = parts.first else { return }
        let arg = parts.count > 1 ? parts[1] : ""
        switch cmd {
        case "quit":
            NSApp.terminate(nil)
        case "move":
            let xy = arg.split(separator: " ").compactMap { Double($0) }
            guard xy.count == 2 else { return emit("error move needs x y") }
            let primaryHeight = NSScreen.screens.first?.frame.height ?? 0
            window.setFrameOrigin(NSPoint(x: xy[0], y: primaryHeight - xy[1] - window.frame.height))
        case "add-row":
            addRow(arg)
        case "close-row":
            if !rows.isEmpty { rows.removeLast(); table.reloadData(); emit("event rows \(rows.count)") }
        case "set-status":
            status.stringValue = arg
            emit("event status \(arg)")
        case "set-password":
            password.stringValue = arg
            emit("event value Password len=\(arg.count)")
        case "banner":
            setBanner(arg == "on")
            emit("event banner \(arg)")
        case "cover":
            let over = NSView(frame: banner.frame)
            over.setAccessibilityElement(true)
            over.setAccessibilityRole(.group)
            over.setAccessibilityLabel("Cover")
            window.contentView?.addSubview(over)
            emit("event covered")
        case "sheet":
            let sheet = NSWindow(
                contentRect: NSRect(x: 0, y: 0, width: 500, height: 420), styleMask: [.titled], backing: .buffered,
                defer: false)
            let keep = NSButton(title: "Keep", target: self, action: #selector(pressed(_:)))
            keep.bezelStyle = .regularSquare
            keep.autoresizingMask = [.width, .height]
            keep.frame = sheet.contentView?.bounds ?? .zero
            sheet.contentView?.addSubview(keep)
            window.beginSheet(sheet)
            emit("event sheet")
        case "default-button":
            // `NSWindow` takes the button that Return presses for its own.
            let buttons = window.contentView?.subviews.compactMap { $0 as? NSButton } ?? []
            for b in buttons { b.keyEquivalent = b.title == arg ? "\r" : "" }
            emit("event default \(arg)")
        case "close-menu":
            table.menu?.cancelTracking()
            emit("event menu closed")
        case "activate":
            NSApp.activate()
            window.makeKeyAndOrderFront(nil)
            emit("event activated")
        case "bold":
            guard let text = notes.textStorage else { return }
            var words: [String] = []
            text.enumerateAttribute(.font, in: NSRange(location: 0, length: text.length)) { font, range, _ in
                guard (font as? NSFont)?.fontDescriptor.symbolicTraits.contains(.bold) == true else { return }
                words.append((text.string as NSString).substring(with: range))
            }
            emit("bold \(words.joined(separator: "|"))")
        case "stall":
            busy.button.stall = Int(arg) ?? 0
            emit("event stalls")
        case "ping":
            emit("pong")
        case "dump":
            // Ground truth from the controls themselves (never the password).
            emit("state name=\(name.stringValue) password_len=\(password.stringValue.count) status=\(status.stringValue) rows=\(rows.count) volume=\(volume.intValue) sync=\(sync.state.rawValue) selected=\(row(table.selectedRow))")
        default:
            emit("error unknown command \(cmd)")
        }
    }

    func readCommands() {
        Thread.detachNewThread {
            while let line = readLine() {
                DispatchQueue.main.async {
                    MainActor.assumeIsolated { self.handle(line) }
                }
            }
            // stdin closed: the test that owns us is gone.
            DispatchQueue.main.async { exit(0) }
        }
    }
}

let options = Options(CommandLine.arguments)
let app = NSApplication.shared
app.setActivationPolicy(options.regular ? .regular : .accessory)
let fixture = Fixture(options)
app.delegate = fixture
app.run()

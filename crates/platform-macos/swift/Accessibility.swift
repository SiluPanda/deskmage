// deskmage Swift bridge — accessibility (AXUIElement).
//
// * Snapshots: a depth-first walk of an app's windows, one IPC round trip
//   per element (AXUIElementCopyMultipleAttributeValues), pruned to what is
//   visible inside its window and scroll areas.
// * Menus: the commands of an app's closed menus, read when asked for.
// * Handles: every element handed to Rust is a handle into a table here;
//   a handle is only meaningful to this process and is retired two
//   snapshots later.
// * Privacy: the value of a secure text field is never requested, so it
//   never enters deskmage's process.
// * Notifications: AXObservers on a dedicated run-loop thread call back
//   into Rust, which turns them into token invalidations.

import AppKit
import ApplicationServices

// MARK: - Limits

let maxLabelChars = 512
let maxAddressChars = 2000
/// The most of a value, and how much of a longer one is its end: `MAX_VALUE`
/// and `VALUE_END` in deskmage-core.
let maxValueChars = 20_000
let valueEndChars = 4_000

// MARK: - Handle table

/// Most handles kept; past it, those go that are older than the last two
/// snapshots of their app.
private let maxHandles = 20_000

private struct HandleEntry {
    let element: AXUIElement
    let pid: pid_t
    let epoch: UInt64
}

private struct HandleState {
    var entries: [UInt64: HandleEntry] = [:]
    var next: UInt64 = 1
    var epochs: [pid_t: UInt64] = [:]
}

private let handleTable = Locked(HandleState())

private func register(_ element: AXUIElement, pid: pid_t, epoch: UInt64) -> UInt64 {
    handleTable.with { s in
        let h = s.next
        s.next += 1
        s.entries[h] = HandleEntry(element: element, pid: pid, epoch: epoch)
        return h
    }
}

private func lookup(_ handle: UInt64) -> HandleEntry? {
    handleTable.with { $0.entries[handle] }
}

/// Start a new snapshot epoch for `pid`. The handles of earlier ones stay
/// good: a plan of several steps is made for one snapshot, and the screen is
/// looked at again between them.
private func beginEpoch(pid: pid_t) -> UInt64 {
    handleTable.with { s in
        let e = (s.epochs[pid] ?? 0) + 1
        s.epochs[pid] = e
        if s.entries.count > maxHandles {
            let epochs = s.epochs
            s.entries = s.entries.filter { $0.value.epoch + 1 >= epochs[$0.value.pid] ?? 0 }
        }
        return e
    }
}

private func currentEpoch(pid: pid_t) -> UInt64 {
    handleTable.with { $0.epochs[pid] ?? 0 }
}

// MARK: - Attribute access

/// The most seconds that an app gets to answer a request. One that stops
/// answering must not stall the engine for the default six.
private let answerWait: Float = 1.0

private let setupOnce: Void = {
    AXUIElementSetMessagingTimeout(AXUIElementCreateSystemWide(), answerWait)
}()

/// How many requests in a row an app may leave without an answer before it
/// counts as hanging: it can be busy for a moment.
private let unanswered = 4

/// Whether a request made at `asked` was waited for in vain. An app that takes
/// no requests at all says so at once, and does not hang.
private func isSilence(_ err: AXError, since asked: DispatchTime) -> Bool {
    err == .cannotComplete && DispatchTime.now() > asked + .milliseconds(Int(answerWait * 900))
}

/// Whether this thread needs every answer to what it asks, and whether it got
/// them so far (see `whole`).
private enum Answers: Int { case whatever, all, missing }

private let answersKey: pthread_key_t = {
    var key = pthread_key_t()
    pthread_key_create(&key, nil)
    return key
}()

private var answers: Answers {
    get { Answers(rawValue: Int(bitPattern: pthread_getspecific(answersKey))) ?? .whatever }
    set { pthread_setspecific(answersKey, UnsafeRawPointer(bitPattern: newValue.rawValue)) }
}

/// Make a request to an app. Where every answer is needed and one is missing,
/// no more are made: each would wait as long.
private func ask(_ request: () -> AXError) -> AXError {
    let needed = answers
    if needed == .missing { return .cannotComplete }
    let asked = DispatchTime.now()
    let err = request()
    if needed == .all, isSilence(err, since: asked) { answers = .missing }
    return err
}

/// What `read` makes of an app's answers, once it got all of them. What an app
/// does not say in time must not pass for what is not there: in some web pages
/// Return sends a message, and nobody would be asked. `nil`: it hangs.
private func whole<T>(_ read: () -> T) -> T? {
    defer { answers = .whatever }
    for _ in 0..<unanswered {
        answers = .all
        let told = read()
        if answers == .all { return told }
    }
    return nil
}

private func isAXError(_ v: AnyObject) -> Bool {
    CFGetTypeID(v) == AXValueGetTypeID()
        && AXValueGetType(unsafeDowncast(v, to: AXValue.self)) == .axError
}

private func copyAttr(_ el: AXUIElement, _ name: String) -> AnyObject? {
    var v: CFTypeRef?
    guard ask({ AXUIElementCopyAttributeValue(el, name as CFString, &v) }) == .success, let v else {
        return nil
    }
    let o = v as AnyObject
    return isAXError(o) ? nil : o
}

private func copyMany(_ el: AXUIElement, _ names: [String]) -> ([AnyObject?], AXError) {
    var values: CFArray?
    let err = ask {
        AXUIElementCopyMultipleAttributeValues(
            el, names as CFArray, AXCopyMultipleAttributeOptions(rawValue: 0), &values)
    }
    guard err == .success, let arr = values as? [AnyObject], arr.count == names.count else {
        return (Array(repeating: nil, count: names.count), err == .success ? .failure : err)
    }
    return (arr.map { isAXError($0) ? nil : $0 }, .success)
}

private func asString(_ v: AnyObject?) -> String? {
    guard let v else { return nil }
    if let s = v as? String { return s }
    if let n = v as? NSNumber { return n.stringValue }
    return nil
}

private func asBool(_ v: AnyObject?) -> Bool? {
    guard let v else { return nil }
    return (v as? NSNumber)?.boolValue
}

private func asElement(_ v: AnyObject?) -> AXUIElement? {
    guard let v, CFGetTypeID(v) == AXUIElementGetTypeID() else { return nil }
    return unsafeDowncast(v, to: AXUIElement.self)
}

private func asElements(_ v: AnyObject?) -> [AXUIElement] {
    guard let arr = v as? [AnyObject] else { return [] }
    return arr.compactMap(asElement)
}

private func asPoint(_ v: AnyObject?) -> CGPoint? {
    guard let v, CFGetTypeID(v) == AXValueGetTypeID() else { return nil }
    var p = CGPoint.zero
    return AXValueGetValue(unsafeDowncast(v, to: AXValue.self), .cgPoint, &p) ? p : nil
}

private func asSize(_ v: AnyObject?) -> CGSize? {
    guard let v, CFGetTypeID(v) == AXValueGetTypeID() else { return nil }
    var s = CGSize.zero
    return AXValueGetValue(unsafeDowncast(v, to: AXValue.self), .cgSize, &s) ? s : nil
}

private func asRange(_ v: AnyObject?) -> CFRange? {
    guard let v, CFGetTypeID(v) == AXValueGetTypeID() else { return nil }
    var r = CFRange()
    return AXValueGetValue(unsafeDowncast(v, to: AXValue.self), .cfRange, &r) ? r : nil
}

private func clip(_ s: String, _ n: Int) -> String {
    s.count <= n ? s : String(s.prefix(n))
}

/// A long value without its middle, as `shorten_value` in deskmage-core. The
/// end of all that a terminal has is the line which Return runs.
private func shorten(_ s: String) -> String {
    let u = s.unicodeScalars
    guard s.utf16.count > maxValueChars, u.count > maxValueChars else { return s }
    return String(u.prefix(maxValueChars - valueEndChars)) + "…" + String(u.suffix(valueEndChars))
}

private func settable(_ el: AXUIElement, _ name: String) -> Bool {
    var yes: DarwinBoolean = false
    return AXUIElementIsAttributeSettable(el, name as CFString, &yes) == .success && yes.boolValue
}

private func nonEmpty(_ s: String?) -> String? {
    guard let s else { return nil }
    return s.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : s
}

// MARK: - Element info

private let batchAttrs = [
    "AXRole", "AXSubrole", "AXTitle", "AXDescription", "AXPosition", "AXSize",
    "AXEnabled", "AXFocused", "AXHelp", "AXPlaceholderValue", "AXChildren", "AXSelected",
]

private let menuRoles: Set<String> = ["AXMenu", "AXMenuItem", "AXMenuBar", "AXMenuBarItem"]

/// Roles whose AXValue is worth reading (and is not a secret).
private let valueRoles: Set<String> = [
    "AXTextField", "AXTextArea", "AXStaticText", "AXComboBox", "AXCheckBox",
    "AXRadioButton", "AXSlider", "AXPopUpButton", "AXIncrementor", "AXValueIndicator",
    "AXDisclosureTriangle", "AXLevelIndicator", "AXProgressIndicator",
]

/// Roles whose label may come from a separate title element.
private let titledControls: Set<String> = [
    "AXTextField", "AXTextArea", "AXComboBox", "AXSecureTextField", "AXPopUpButton",
    "AXSlider", "AXCheckBox", "AXRadioButton", "AXTable", "AXOutline", "AXList",
    "AXDateField",
]

/// Roles that, without a label of their own, take the text of their first
/// static-text descendant (table rows and cells, icon buttons).
private let inheritsTextLabel: Set<String> = [
    "AXRow", "AXCell", "AXButton", "AXRadioButton", "AXMenuButton", "AXLink",
]

/// Those of them that a text field names too: a file's name, or a
/// reminder's title, is one in its row, for changing it there.
private let namedByField: Set<String> = ["AXRow", "AXCell"]

/// The first text below `el`, which has the role `role`, depth-first — the
/// same rule the snapshot applies, so live reads and snapshots agree.
private func descendantText(_ el: AXUIElement, role: String) -> String? {
    var stack: [(AXUIElement, Int)] = asElements(copyAttr(el, "AXChildren")).reversed().map { ($0, 1) }
    var visited = 0
    while let (e, depth) = stack.popLast(), visited < 64 {
        visited += 1
        let (v, err) = copyMany(e, ["AXRole", "AXSubrole", "AXTitle", "AXChildren"])
        guard err == .success else { continue }
        let at = asString(v[0])
        let field = at == "AXTextField" && asString(v[1]) != "AXSecureTextField" && namedByField.contains(role)
        if at == "AXStaticText" || field,
            let t = nonEmpty(asString(copyAttr(e, "AXValue"))) ?? (field ? nil : nonEmpty(asString(v[2])))
        {
            return clip(t, maxLabelChars)
        }
        if depth < 6 {
            stack.append(contentsOf: asElements(v[3]).reversed().map { ($0, depth + 1) })
        }
    }
    return nil
}

/// The text of a label, which may be in several pieces. The control that it
/// names may be in it too, and what that shows is not a part of its name.
private func textInside(_ label: AXUIElement, besides control: AXUIElement) -> String? {
    var stack = [label]
    var pieces: [String] = []
    var visited = 0
    while let e = stack.popLast(), visited < 16 {
        visited += 1
        if CFEqual(e, control) { continue }
        let (v, err) = copyMany(e, ["AXRole", "AXValue", "AXChildren"])
        guard err == .success else { continue }
        if asString(v[0]) == "AXStaticText", let t = asString(v[1]) {
            pieces.append(t)
        } else {
            stack.append(contentsOf: asElements(v[2]).reversed())
        }
    }
    return nonEmpty(pieces.joined()).map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
}

/// The value of an element with the role `role`. Firefox has no number for a
/// box that is empty, nor for the parts of a date, which show theirs as a text.
private func valueText(_ el: AXUIElement, role: String) -> String? {
    let v = copyAttr(el, "AXValue")
    if let n = v as? NSNumber, n.doubleValue.isNaN { return descendantText(el, role: role) ?? "" }
    return asString(v)
}

/// Firefox calls a date what it calls any group, with a title that says what
/// it is in the user's language. In it are a number, a stroke, and a number.
private func isDate(_ group: AXUIElement, _ children: [AXUIElement]) -> Bool {
    var pid: pid_t = 0
    guard children.count >= 5, AXUIElementGetPid(group, &pid) == .success, isGecko(pid) else { return false }
    return [0, 2].allSatisfy { asString(copyAttr(children[$0], "AXRole")) == "AXIncrementor" }
}

private struct Info {
    var role = "AXUnknown"
    var subrole: String?
    var label = ""
    var value: String?
    var frame = CGRect.zero
    var enabled = true
    var focused = false
    var selected = false
    var children: [AXUIElement] = []

    var secure: Bool { role == "AXSecureTextField" || subrole == "AXSecureTextField" }
}

/// Read one element in one round trip (two for value-bearing roles).
private func readInfo(_ el: AXUIElement) -> (Info?, AXError) {
    let (v, err) = copyMany(el, batchAttrs)
    guard err == .success else { return (nil, err) }
    var i = Info()
    i.role = asString(v[0]) ?? "AXUnknown"
    i.subrole = asString(v[1])
    if let p = asPoint(v[4]), let s = asSize(v[5]) {
        i.frame = CGRect(origin: p, size: s)
    }
    i.enabled = asBool(v[6]) ?? true
    i.focused = asBool(v[7]) ?? false
    i.children = asElements(v[10])
    // In a menu it is only the item under the pointer.
    i.selected = !menuRoles.contains(i.role) && asBool(v[11]) ?? false
    // Secure fields: never ask for the value.
    if !i.secure, valueRoles.contains(i.role), let raw = valueText(el, role: i.role) {
        i.value = shorten(raw)
    }
    var label = nonEmpty(asString(v[2])) ?? nonEmpty(asString(v[3]))
    if i.role == "AXGroup", nonEmpty(asString(v[2])) != nil, isDate(el, i.children) {
        i.role = "AXDateField"
        label = nonEmpty(asString(v[3]))
    }
    if label == nil, i.role == "AXStaticText" { label = nonEmpty(i.value) }
    if label == nil, titledControls.contains(i.role),
        let t = asElement(copyAttr(el, "AXTitleUIElement"))
    {
        label = nonEmpty(asString(copyAttr(t, "AXValue"))) ?? nonEmpty(asString(copyAttr(t, "AXTitle")))
            ?? textInside(t, besides: el)
    }
    if label == nil { label = nonEmpty(asString(v[9])) ?? nonEmpty(asString(v[8])) }
    i.label = clip(label ?? "", maxLabelChars)
    return (i, .success)
}

private func writeElement(
    _ w: inout JSONWriter, handle: UInt64, element: AXUIElement, info i: Info, parent: Int?
) {
    w.beginObject()
    w.field("handle", handle)
    w.field("identity", UInt64(CFHash(element)))
    w.field("role", i.role)
    w.field("subrole", i.subrole)
    w.field("label", i.label)
    w.field("value", i.value)
    w.field("x", Double(i.frame.minX))
    w.field("y", Double(i.frame.minY))
    w.field("w", Double(i.frame.width))
    w.field("h", Double(i.frame.height))
    w.field("enabled", i.enabled)
    w.field("focused", i.focused)
    if i.selected { w.field("selected", true) }
    w.field("secure", i.secure)
    w.field("parent", Int64(parent ?? -1))
}

// MARK: - Apps

/// Union of all active displays in global (top-left origin) points.
private func screensUnion() -> CGRect {
    var count: UInt32 = 0
    guard CGGetActiveDisplayList(0, nil, &count) == .success, count > 0 else { return .infinite }
    var ids = [CGDirectDisplayID](repeating: 0, count: Int(count))
    guard CGGetActiveDisplayList(count, &ids, &count) == .success else { return .infinite }
    return ids.prefix(Int(count)).reduce(CGRect.null) { $0.union(CGDisplayBounds($1)) }
}

private func appElement(_ pid: pid_t) -> AXUIElement {
    _ = setupOnce
    return AXUIElementCreateApplication(pid)
}

/// The app that is worked in: the one that has the keyboard, else the one in
/// front. Never deskmage itself, which has the keyboard while its command bar
/// is open.
private func frontmostPid() -> pid_t {
    _ = setupOnce
    let me = getpid()
    if let app = asElement(copyAttr(AXUIElementCreateSystemWide(), "AXFocusedApplication")) {
        var pid: pid_t = 0
        if AXUIElementGetPid(app, &pid) == .success, pid > 0, pid != me { return pid }
    }
    let front = NSWorkspace.shared.frontmostApplication?.processIdentifier ?? 0
    return front == me ? 0 : front
}

/// Whether `pid` is a live process (signal 0 checks without sending).
private func isAlive(_ pid: pid_t) -> Bool {
    kill(pid, 0) == 0 || errno == EPERM
}

/// Name and bundle id of `pid`. LaunchServices' view (NSRunningApplication)
/// lags behind newly launched apps in a process without a main run loop,
/// so fall back to the bundle around the process's executable: both paths
/// give the same answer for the same app.
private func appIdentity(_ pid: pid_t) -> (name: String, bundleId: String?) {
    if let running = NSRunningApplication(processIdentifier: pid),
        let name = running.localizedName
    {
        return (name, running.bundleIdentifier)
    }
    guard let exe = executable(pid) else { return ("pid \(pid)", nil) }
    if let dir = appBundle(pid), let bundle = Bundle(url: dir) {
        let info = bundle.infoDictionary ?? [:]
        let name = (info["CFBundleDisplayName"] as? String) ?? (info["CFBundleName"] as? String)
            ?? dir.deletingPathExtension().lastPathComponent
        return (name, bundle.bundleIdentifier)
    }
    return (exe.lastPathComponent, nil)
}

/// How long ago `pid` was started, in seconds. `nil`: there is no such
/// process, or it belongs to someone else.
private func age(_ pid: pid_t) -> Double? {
    var info = proc_bsdinfo()
    let size = Int32(MemoryLayout<proc_bsdinfo>.size)
    guard proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &info, size) == size else { return nil }
    let started = Double(info.pbi_start_tvsec) + Double(info.pbi_start_tvusec) / 1e6
    return max(0, Date().timeIntervalSince1970 - started)
}

/// The same in milliseconds; -1 for `nil`.
@_cdecl("od_test_age")
public func od_test_age(_ pid: Int32) -> Int64 {
    age(pid).map { Int64($0 * 1000) } ?? -1
}

/// For how many seconds after its start an app that answers nothing counts
/// as still starting. It refuses each request at once at first, and then has
/// no time for them.
private let startsWithin = 30.0

private func executable(_ pid: pid_t) -> URL? {
    var buf = [CChar](repeating: 0, count: 4096)
    guard proc_pidpath(pid, &buf, UInt32(buf.count)) > 0 else { return nil }
    let path = String(decoding: buf.prefix(while: { $0 != 0 }).map { UInt8(bitPattern: $0) }, as: UTF8.self)
    return URL(fileURLWithPath: path)
}

/// The app that `pid` is of, where it is installed if the system tells.
private func appBundle(_ pid: pid_t) -> URL? {
    NSRunningApplication(processIdentifier: pid)?.bundleURL ?? executable(pid).flatMap(app(around:))
}

/// The app that an executable is in. Chrome and Edge run from a copy of
/// themselves, "Google Chrome.app.bundle" in a temporary folder, so that they
/// can be updated meanwhile.
private func app(around executable: URL) -> URL? {
    var dir = executable.deletingLastPathComponent()
    while dir.path != "/" {
        if dir.pathExtension == "app" || dir.lastPathComponent.hasSuffix(".app.bundle") { return dir }
        dir = dir.deletingLastPathComponent()
    }
    return nil
}

/// How long the path of the app around an executable is; -1 for none.
@_cdecl("od_test_app_around")
public func od_test_app_around(_ executable: UnsafePointer<CChar>?) -> Int32 {
    app(around: URL(fileURLWithPath: odString(executable))).map { Int32($0.path.utf8.count) } ?? -1
}

/// The window of `pid` that has the keyboard, else its main one. An app that
/// hangs lets each question wait until it times out, so it gets only one.
private func workWindow(_ pid: pid_t) -> AXUIElement? {
    let app = appElement(pid)
    var v: CFTypeRef?
    let answer = ask { AXUIElementCopyAttributeValue(app, "AXFocusedWindow" as CFString, &v) }
    if answer == .success, let window = asElement(v as AnyObject?) { return window }
    return answer == .cannotComplete ? nil : asElement(copyAttr(app, "AXMainWindow"))
}

private func writeApp(_ w: inout JSONWriter, pid: pid_t, windowTitle: Bool, page: String? = nil) {
    let id = appIdentity(pid)
    w.beginObject("app")
    w.field("pid", Int64(pid))
    w.field("name", id.name)
    w.field("bundle_id", id.bundleId)
    w.field("url", page)
    if windowTitle {
        w.field("window_title", workWindow(pid).flatMap { asString(copyAttr($0, "AXTitle")) })
    }
    w.endObject()
}

/// That an app answers nothing, for a person too. deskmage-cli knows the end
/// of it, and the Linux backend says the same.
private func silent(_ app: String) -> String {
    "\(app) does not answer"
}

private func axErrorCode(_ e: AXError) -> String {
    switch e {
    case .apiDisabled: return "permission"
    case .invalidUIElement, .invalidUIElementObserver: return "gone"
    case .cannotComplete: return "timeout"
    case .actionUnsupported, .attributeUnsupported, .notificationUnsupported, .notImplemented:
        return "unsupported"
    case .noValue: return "not_found"
    default: return "backend"
    }
}

@_cdecl("od_ax_frontmost_pid")
public func od_ax_frontmost_pid() -> Int32 {
    frontmostPid()
}

@_cdecl("od_ax_app_info")
public func od_ax_app_info(_ pid: Int32, _ len: UnsafeMutablePointer<Int>?) -> UnsafeMutablePointer<UInt8>? {
    let pid = pid > 0 ? pid : frontmostPid()
    guard pid > 0 else { return odError("not_found", "no frontmost application", len) }
    guard isAlive(pid) else {
        return odError("not_found", "no running process with pid \(pid)", len)
    }
    // One that hangs is asked once and no more.
    answers = .all
    defer { answers = .whatever }
    // The page that has the keyboard, not one that merely shows: keys sent
    // while the address bar has it do not go to the page.
    let focused = mayShowPages(pid) ? asElement(copyAttr(appElement(pid), "AXFocusedUIElement")) : nil
    var w = JSONWriter()
    w.beginObject()
    writeApp(&w, pid: pid, windowTitle: true, page: focused.flatMap(pageAround))
    w.endObject()
    return odBuffer(w.out, len)
}

// MARK: - Web pages

/// Apps whose last snapshot had no web page in it, and left nothing out.
private let pageless = Locked<Set<pid_t>>([])

private func mayShowPages(_ pid: pid_t) -> Bool {
    !pageless.with { $0.contains(pid) }
}

/// The address of a page, if it is one on the web.
private func pageAddress(_ webArea: AXUIElement) -> String? {
    guard let url = copyAttr(webArea, "AXURL") as? URL, let scheme = url.scheme?.lowercased(),
        scheme == "http" || scheme == "https"
    else { return nil }
    return clip(url.absoluteString, maxAddressChars)
}

/// The page `el` is in: the outermost one, for an element in a frame.
private func webArea(around el: AXUIElement) -> AXUIElement? {
    var at = el
    var page: AXUIElement?
    for _ in 0..<96 {
        let (v, err) = copyMany(at, ["AXRole", "AXParent"])
        guard err == .success else { break }
        if asString(v[0]) == "AXWebArea" { page = at }
        guard let parent = asElement(v[1]) else { break }
        at = parent
    }
    return page
}

/// The address of that page.
private func pageAround(_ el: AXUIElement) -> String? {
    webArea(around: el).flatMap(pageAddress)
}

/// Is the app built on Firefox? Its pages take a text at the cursor. Those
/// of WebKit and of Chromium say so, and do nothing.
private func isGecko(_ pid: pid_t) -> Bool {
    guard let app = appBundle(pid) else { return false }
    return FileManager.default.fileExists(atPath: app.appendingPathComponent("Contents/MacOS/XUL").path)
}

/// Is it in a page that WebKit shows, in Safari or in another app?
private func isInWebKit(_ el: AXUIElement, pid: pid_t) -> Bool {
    !isGecko(pid) && !isChromium(pid) && webArea(around: el) != nil
}

/// Which of the apps that were asked about are built on Chromium.
private let chromiumApps = Locked<[URL: Bool]>([:])

/// Is the app built on Chromium (a browser, an Electron app)? Such an app
/// brings a "… Helper (Renderer)" along.
private func isChromium(_ pid: pid_t) -> Bool {
    guard let app = appBundle(pid) else { return false }
    if let known = chromiumApps.with({ $0[app] }) { return known }
    let has = hasChromium(app)
    chromiumApps.with { $0[app] = has }
    return has
}

private func hasChromium(_ app: URL) -> Bool {
    let frameworks = app.appendingPathComponent("Contents/Frameworks")
    func items(_ dir: URL) -> [String] {
        (try? FileManager.default.contentsOfDirectory(atPath: dir.path)) ?? []
    }
    func hasRenderer(_ names: [String]) -> Bool { names.contains { $0.hasSuffix("Helper (Renderer).app") } }
    let top = items(frameworks)
    return hasRenderer(top)
        || top.contains {
            $0.hasSuffix(".framework") && hasRenderer(items(frameworks.appendingPathComponent($0 + "/Helpers")))
        }
}

private func isSafari(_ pid: pid_t) -> Bool { appIdentity(pid).bundleId == "com.apple.Safari" }

/// Do the app's web pages tell what is on them only a moment after they are
/// first asked? Safari's do too, since macOS 27.
private func pagesComeLate(_ pid: pid_t) -> Bool { isSafari(pid) || isChromium(pid) }

/// Since when a browser shows no page that tells what is on it. One of
/// Chromium's is waited for until it does, or once. Safari has windows without
/// a page: it is waited for at the first look only.
private let pageMissed = Locked<[pid_t: DispatchTime]>([:])

/// How long a browser's page is waited for from then on. (In Chromium one of
/// three thousand rows took a second, and others three on a busy computer.)
private func pageWait(_ pid: pid_t) -> DispatchTimeInterval { isChromium(pid) ? .seconds(5) : .milliseconds(1500) }
/// How often it looks for it, unless told sooner: Chromium announces pages
/// it loads, but not the tree it makes for one that was there already.
private let pageLook = DispatchTimeInterval.milliseconds(100)
/// After how long, and how often from then on, it is asked what is in the
/// page. Of one that has not come all the way (a picture in it is still to
/// come) Chromium tells no sooner than something in it changes, and that may be
/// never. Asked what is at a point in it, it looks there, and tells of the page
/// along with that.
private let pageAsk = DispatchTimeInterval.seconds(1)

/// Do `body` while the window of `app` in front is a point narrower. Of a page
/// that has not come all the way, Chromium on a Mac may not even say that
/// there is one, so that nothing in it can be asked for. It tells of it as soon
/// as something in it changes, and with the window its size does. (Neither the
/// focus nor the wheel makes it tell, nor what a screen reader asks for.)
private func whileNarrower(_ app: AXUIElement, _ body: () -> Void) {
    guard let window = asElement(copyAttr(app, "AXFocusedWindow")) ?? asElement(copyAttr(app, "AXMainWindow")),
        asBool(copyAttr(window, "AXFullScreen")) != true, settable(window, "AXSize"),
        let size = asSize(copyAttr(window, "AXSize")), size.width > 100
    else { return }
    func set(_ width: CGFloat) {
        var now = CGSize(width: width, height: size.height)
        guard let v = AXValueCreate(.cgSize, &now) else { return }
        _ = AXUIElementSetAttributeValue(window, "AXSize" as CFString, v)
    }
    set(size.width - 1)
    defer { set(size.width) }
    body()
}

/// Tells a waiting thread that something changed in an app.
private final class Changes {
    private let happened = DispatchSemaphore(value: 0)
    private var watch: UInt64 = 0

    init(in pid: pid_t) {
        watch = od_ax_watch(pid, { context, _, _, _ in
            guard let context else { return }
            Unmanaged<DispatchSemaphore>.fromOpaque(context).takeUnretainedValue().signal()
        }, Unmanaged.passUnretained(happened).toOpaque())
    }

    /// Returns at the next change, or at `deadline`.
    func wait(until deadline: DispatchTime) {
        guard happened.wait(timeout: deadline) == .success else { return }
        while happened.wait(timeout: .now()) == .success {}
    }

    deinit {
        // No callback runs once this returns, so `happened` may go.
        if watch != 0 { od_ax_unwatch(watch) }
    }
}

// MARK: - Where things are in a page

/// The pages that an app made with Chromium shows. A page tells the app where
/// things are in it, and takes its time with that: while it scrolls it does so
/// about three times a second, and as long as it is still loading only along
/// with the next change in it. Until then the app says that everything is
/// where it was before. Asked what is at a point in the page, it has the page
/// look there, and hears along with that where everything is now, some
/// milliseconds later. (`deskmage_core::places` is the same for the other
/// systems.)
private struct Pages {
    /// The middle of what shows of each.
    var middles: [CGPoint]
    /// Some of what is in them, and where that was.
    var marks: [(element: AXUIElement, frame: CGRect)]
    var asked = DispatchTime.now()
}

/// The pages of each app, as they were last seen.
private let shownPages = Locked<[pid_t: Pages]>([:])
/// How many times at most an app is read for one look, if something in its
/// pages moves meanwhile. In some pages something always does.
private let pageWalks = 3
/// For so long after a page was asked it is good enough for a single element
/// where the app says that it is.
private let placesLast = DispatchTimeInterval.milliseconds(20)

/// Have the pages of `pid` that are `at` these points look where everything in
/// them is. By its second answer the app has most often heard from the page.
private func askPages(of pid: pid_t, at points: [CGPoint]) {
    let app = appElement(pid)
    for _ in 0..<2 {
        for at in points.prefix(4) {
            var hit: AXUIElement?
            let err = AXUIElementCopyElementAtPosition(app, Float(at.x), Float(at.y), &hit)
            if err == .cannotComplete { return }
        }
    }
}

/// The same for those that it was last seen to show, unless they were asked
/// within `fresh`.
private func askPages(of pid: pid_t, unlessWithin fresh: DispatchTimeInterval = .never) {
    guard isChromium(pid) else { return }
    let points = shownPages.with { all -> [CGPoint] in
        guard let pages = all[pid] else { return [] }
        if fresh != .never, pages.asked + fresh > .now() { return [] }
        all[pid]?.asked = .now()
        return pages.middles
    }
    askPages(of: pid, at: points)
}

/// Is any of what is in `pages` elsewhere than when it was read?
private func hasMoved(_ pages: Pages) -> Bool {
    for (element, was) in pages.marks {
        let (v, err) = copyMany(element, ["AXPosition", "AXSize"])
        if err == .cannotComplete { return false }
        guard err == .success, let p = asPoint(v[0]), let s = asSize(v[1]) else { continue }
        let by = [p.x - was.minX, p.y - was.minY, s.width - was.width, s.height - was.height]
        if by.contains(where: { abs($0) > 0.5 }) { return true }
    }
    return false
}

// MARK: - Snapshot

/// Walk `pid`'s windows (`pid <= 0`: the frontmost app).
@_cdecl("od_ax_snapshot")
public func od_ax_snapshot(
    _ pid: Int32, _ maxDepth: Int32, _ maxElements: Int32, _ visibleOnly: Bool,
    _ len: UnsafeMutablePointer<Int>?
) -> UnsafeMutablePointer<UInt8>? {
    guard AXIsProcessTrusted() else {
        return odError("permission", "Accessibility permission is not granted", len)
    }
    let pid = pid > 0 ? pid : frontmostPid()
    guard pid > 0 else { return odError("not_found", "no frontmost application", len) }
    let app = appElement(pid)
    // Chromium makes no tree of its pages until a client asks the app for
    // its role: what Apple recommends as the sign that one is there, and
    // without what a screen reader's own switch changes in the app.
    _ = copyAttr(app, "AXRole")
    let epoch = beginEpoch(pid: pid)
    let scope = WalkScope(
        screens: screensUnion(), depth: maxDepth > 0 ? Int(maxDepth) : 64,
        elements: maxElements > 0 ? Int(maxElements) : 5000, visibleOnly: visibleOnly)
    func look() -> (Walk?, AXError) {
        var windows: CFTypeRef?
        let err = AXUIElementCopyAttributeValue(app, "AXWindows" as CFString, &windows)
        if err != .success && err != .noValue && err != .attributeUnsupported { return (nil, err) }
        return (walk(asElements(windows as AnyObject?), scope), err)
    }
    askPages(of: pid)
    var (found, err) = look()
    if let first = found, !first.records.isEmpty, pagesComeLate(pid) {
        let now = DispatchTime.now()
        let since = pageMissed.with { missed in
            let since = missed[pid] ?? now
            missed[pid] = since
            return since
        }
        let deadline = since + pageWait(pid)
        if !first.pageIsThere, now < deadline {
            // It has only just been asked: its page comes in a moment.
            let changes = Changes(in: pid)
            var asks = now + pageAsk
            var resized = false
            while found?.pageIsThere != true, DispatchTime.now() < deadline {
                if DispatchTime.now() >= asks {
                    if let at = found?.inPage {
                        var hit: AXUIElement?
                        _ = AXUIElementCopyElementAtPosition(app, Float(at.x), Float(at.y), &hit)
                    } else if !resized, isChromium(pid) {
                        resized = true
                        whileNarrower(app) {
                            _ = awaits(pid, within: fieldWait) {
                                (found, err) = look()
                                return found?.pageIsThere == true
                            }
                        }
                        continue
                    }
                    asks = .now() + pageAsk
                }
                changes.wait(until: min(deadline, .now() + pageLook))
                (found, err) = look()
            }
        }
        if found?.pageIsThere == true, isChromium(pid) { pageMissed.with { $0[pid] = nil } }
    }
    if let first = found, asksForBoxes(pid, first) {
        // It makes its tree of the page anew for that, and is some time without one.
        let deadline = DispatchTime.now() + allWithin
        let changes = Changes(in: pid)
        while found.map({ !$0.pageIsThere || $0.boxesAreSilent }) ?? true, DispatchTime.now() < deadline {
            changes.wait(until: min(deadline, .now() + pageLook))
            if let found, found.boxesAreSilent, found.boxes.allSatisfy({ isSilent($0.element) }) { continue }
            (found, err) = look()
        }
        if let found, found.pageIsThere, found.boxesAreSilent { tellsNoMore(pid) }
    }
    var walks = 1
    while isChromium(pid), let pages = found?.pages {
        let known = shownPages.with { all in
            let known = all[pid]?.middles == pages.middles
            all[pid] = pages
            return known
        }
        if !known { askPages(of: pid, at: pages.middles) }
        guard walks < pageWalks, hasMoved(pages) else { break }
        askPages(of: pid)
        (found, err) = look()
        walks += 1
    }
    guard let found else {
        guard err == .cannotComplete else {
            return odError(axErrorCode(err), "reading windows of pid \(pid): AXError \(err.rawValue)", len)
        }
        let name = appIdentity(pid).name
        if let age = age(pid), age < startsWithin { return odError("starting", name, len) }
        return odError(axErrorCode(err), silent(name), len)
    }
    pageless.with { pids in
        if found.page == nil && !found.truncated && !found.missed { pids.insert(pid) } else { pids.remove(pid) }
    }
    var w = JSONWriter()
    w.beginObject()
    writeApp(&w, pid: pid, windowTitle: true, page: found.page.flatMap(pageAddress))
    w.beginArray("elements")
    for r in found.records {
        let handle = register(r.element, pid: pid, epoch: epoch)
        writeElement(&w, handle: handle, element: r.element, info: r.info, parent: r.parent)
        w.endObject()
    }
    w.endArray()
    w.field("truncated", found.truncated)
    w.endObject()
    return odBuffer(w.out, len)
}

private struct WalkScope {
    let screens: CGRect
    let depth: Int
    let elements: Int
    let visibleOnly: Bool
}

/// What a walk through an app's windows found, parents before children.
private struct Walk {
    var records: [(element: AXUIElement, info: Info, parent: Int?)] = []
    var truncated = false
    /// Whether something in it was not told of.
    var missed = false
    /// The first web page, and a point in it.
    var page: AXUIElement?
    var inPage: CGPoint?
    /// Whether it has anything in it yet, or another one in its window.
    var pageIsThere = false
    /// The middle of what shows of each page that is in no other one, and
    /// which of the records are in them.
    var middles: [CGPoint] = []
    var inside: [Int] = []

    /// The boxes to tick in its pages (a few stand for all), and whether none
    /// of them says if it is on.
    var boxes: [(element: AXUIElement, value: String?)] {
        let all = inside.lazy.map { records[$0] }.filter { boxRoles.contains($0.info.role) }
        return all.prefix(8).map { ($0.element, nonEmpty($0.info.value)) }
    }
    var boxesAreSilent: Bool { !boxes.isEmpty && boxes.allSatisfy { $0.value == nil } }

    /// The pages, if they show anything.
    var pages: Pages? {
        guard !middles.isEmpty, let last = inside.indices.last else { return nil }
        let some = Set((0..<5).map { $0 * last / 4 }).sorted().map { records[inside[$0]] }
        return Pages(middles: middles, marks: some.map { ($0.element, $0.info.frame) })
    }
}

/// Parts of a page that are out of view. What is in them may show all the same: many pages
/// have a part as high as the window that holds the whole text, which goes on below it. And
/// what floats over a page, such as a button to chat, may belong to its end.
///
/// Most of a long page is out of view, so it is looked for a little way only: first nearest
/// to the top of the tree, and there in what comes last, as that is where things float.
struct OutOfView<Node> {
    struct Part {
        let inside: [Node]
        let depth: Int
        let clip: CGRect
        /// Where in the walk that goes what shows in it: in which record, and as how
        /// manieth of that.
        let parent: Int
        let rank: Int
        let window: Int
    }
    /// How many nodes it may still read.
    private(set) var reads: Int
    /// Where a node is, and what is in it, if that is to be looked into.
    let read: (Node) -> (frame: CGRect, inside: [Node])?
    /// By their depth.
    private var parts: [[Part]] = []

    init(reads: Int, read: @escaping (Node) -> (frame: CGRect, inside: [Node])?) {
        self.reads = reads
        self.read = read
    }

    mutating func add(_ part: Part) {
        guard !part.inside.isEmpty else { return }
        while parts.count <= part.depth { parts.append([]) }
        parts[part.depth].append(part)
    }

    /// The next of them in which something shows, and what.
    mutating func next() -> (part: Part, shows: [Node])? {
        while reads > 0, let at = parts.firstIndex(where: { !$0.isEmpty }) {
            let part = parts[at].removeLast()
            var shows: [Node] = []
            for node in part.inside.prefix(reads) {
                reads -= 1
                guard let (frame, inside) = read(node) else { continue }
                if !frame.isEmpty, !isALine(frame), frame.intersects(part.clip) {
                    shows.append(node)
                } else {
                    add(
                        Part(
                            inside: inside, depth: part.depth + 1, clip: part.clip, parent: part.parent,
                            rank: part.rank, window: part.window))
                }
            }
            if !shows.isEmpty { return (part, shows) }
        }
        return nil
    }
}

/// Chromium has what is out of view in a page as a line at the edge of what scrolls: as
/// wide or as high as it is, and nothing the other way.
func isALine(_ f: CGRect) -> Bool { (f.width < 2) != (f.height < 2) }

/// Of so many of them a look tells, for who knows their names. More would leave no room
/// for what shows in a long page.
private let linesTold = 1000
/// After so many of them it reads no further.
private let linesRead = 10_000

/// So much is read of that in each look.
private let readsOutOfView = 120

/// Where `el` is, and what is in it if it is a plain part of a page.
private func placeOf(_ el: AXUIElement) -> (frame: CGRect, inside: [AXUIElement])? {
    let (v, err) = copyMany(el, ["AXRole", "AXPosition", "AXSize", "AXChildren"])
    guard err == .success else { return nil }
    var frame = CGRect.zero
    if let p = asPoint(v[1]), let s = asSize(v[2]) { frame = CGRect(origin: p, size: s) }
    return (frame, asString(v[0]) == "AXGroup" ? asElements(v[3]) : [])
}

/// The order in which a walk comes by records of which each is in the one that `parents`
/// says, and is the manieth there that `ranks` says.
func inOrder(_ parents: [Int?], _ ranks: [Int]) -> [Int] {
    var inside = [[Int]](repeating: [], count: parents.count)
    var stack: [Int] = []
    for (i, parent) in parents.enumerated() {
        if let parent { inside[parent].append(i) } else { stack.append(i) }
    }
    stack.reverse()
    var order: [Int] = []
    while let i = stack.popLast() {
        order.append(i)
        stack += inside[i].sorted { (ranks[$0], $0) < (ranks[$1], $1) }.reversed()
    }
    return order
}

private func walk(_ windows: [AXUIElement], _ scope: WalkScope) -> Walk {
    struct Pending {
        let element: AXUIElement
        let window: Int
        let parent: Int?
        /// As how manieth it is in that.
        let rank: Int
        let depth: Int
        let clip: CGRect
        let inPage: Bool
    }
    var stack = windows.enumerated().reversed().map {
        Pending(element: $1, window: $0, parent: nil, rank: $0, depth: 0, clip: scope.screens, inPage: false)
    }
    var out = Walk()
    // The window that the first page is in: the one in front comes first.
    var pageWindow = 0
    var depths: [Int] = []
    var ranks: [Int] = []
    // Elements whose label is filled in from their first text descendant.
    var unlabeled: [Int] = []
    let visibleOnly = scope.visibleOnly
    var outOfView = OutOfView(reads: readsOutOfView, read: placeOf)
    var inTurn = true
    var lines = 0
    while true {
        guard let item = stack.popLast() else {
            guard let (part, shows) = outOfView.next() else { break }
            inTurn = false
            stack = shows.reversed().map {
                Pending(
                    element: $0, window: part.window, parent: part.parent, rank: part.rank, depth: part.depth,
                    clip: part.clip, inPage: true)
            }
            continue
        }
        if out.records.count >= scope.elements {
            out.truncated = true
            break
        }
        let (read, err) = readInfo(item.element)
        guard let info = read else {
            if err == .cannotComplete { out.missed = true }
            continue
        }
        var visible = info.frame.width <= 0 || info.frame.height <= 0 || info.frame.intersects(item.clip)
        if visible, item.inPage, isALine(info.frame) {
            lines += 1
            visible = lines <= linesTold
            if lines > linesRead {
                out.truncated = true
                break
            }
        }
        if visibleOnly && !visible {
            if item.inPage, info.role == "AXGroup", item.depth < scope.depth, let parent = item.parent {
                outOfView.add(
                    .init(
                        inside: info.children, depth: item.depth + 1, clip: item.clip, parent: parent,
                        rank: item.rank, window: item.window))
            }
            continue
        }
        let index = out.records.count
        out.records.append((item.element, info, item.parent))
        depths.append(item.parent.map { depths[$0] + 1 } ?? 0)
        ranks.append(item.rank)
        if info.label.isEmpty, inheritsTextLabel.contains(info.role) {
            unlabeled.append(index)
        }
        if info.role == "AXWebArea" {
            if out.page == nil {
                out.page = item.element
                pageWindow = item.window
                // An empty one has no size in Chromium.
                let shown = info.frame.isEmpty ? item.clip : info.frame.intersection(item.clip)
                out.inPage = shown.isEmpty ? nil : CGPoint(x: shown.midX, y: shown.midY)
            }
            if item.window == pageWindow, !info.children.isEmpty { out.pageIsThere = true }
            let shown = info.frame.intersection(item.clip)
            if !item.inPage, !shown.isEmpty { out.middles.append(CGPoint(x: shown.midX, y: shown.midY)) }
        }
        if item.inPage, !info.frame.isEmpty { out.inside.append(index) }
        guard item.depth < scope.depth else { continue }
        var kids = info.children
        if visibleOnly, info.role == "AXTable" || info.role == "AXOutline" {
            // Only the rows on screen: off-screen rows are skipped without a
            // round trip each (a table may have thousands).
            let rows = asElements(copyAttr(item.element, "AXVisibleRows"))
            if !rows.isEmpty { kids = rows }
        }
        var childClip = item.clip
        if info.role == "AXScrollArea" || info.role == "AXWindow", info.frame.width > 0, info.frame.height > 0 {
            childClip = childClip.intersection(info.frame)
        }
        let inPage = item.inPage || info.role == "AXWebArea"
        for (rank, k) in kids.enumerated().reversed() {
            stack.append(
                Pending(
                    element: k, window: item.window, parent: index, rank: rank, depth: item.depth + 1,
                    clip: childClip, inPage: inPage))
        }
    }
    if !inTurn {
        let order = inOrder(out.records.map(\.parent), ranks)
        var now = [Int](repeating: 0, count: order.count)
        for (to, from) in order.enumerated() { now[from] = to }
        let was = out.records
        out.records = order.map { (was[$0].element, was[$0].info, was[$0].parent.map { now[$0] }) }
        depths = order.map { depths[$0] }
        unlabeled = unlabeled.map { now[$0] }
        out.inside = out.inside.map { now[$0] }.sorted()
    }
    // Rows, cells and icon buttons without their own label take the text
    // of their first static-text descendant (DFS order: descendants follow).
    for i in unlabeled {
        var j = i + 1
        while j < depths.count && depths[j] > depths[i] {
            let below = out.records[j].info
            if below.role == "AXStaticText", !below.label.isEmpty {
                out.records[i].info.label = below.label
                break
            }
            if below.role == "AXTextField", !below.secure, namedByField.contains(out.records[i].info.role),
                let name = nonEmpty(below.value)
            {
                out.records[i].info.label = clip(name, maxLabelChars)
                break
            }
            j += 1
        }
    }
    return out
}

// MARK: - Menus

/// Most that is read of closed menus: commands of one menu and of all, and
/// how long it may take. Some apps list all bookmarks or fonts in theirs.
private let menuCommandsEach = 100
private let menuCommands = 600
private let menuTime = DispatchTimeInterval.milliseconds(200)

/// The commands in the menus of `pid` at the top of the screen, and those in
/// the menus in them. Nothing opens for it. Returns the JSON `null` when the
/// app has no menus.
@_cdecl("od_ax_menus")
public func od_ax_menus(_ pid: Int32, _ len: UnsafeMutablePointer<Int>?) -> UnsafeMutablePointer<UInt8>? {
    guard AXIsProcessTrusted() else {
        return odError("permission", "Accessibility permission is not granted", len)
    }
    guard let bar = asElement(copyAttr(appElement(pid), "AXMenuBar")) else { return odBuffer("null", len) }
    struct Command {
        let element: AXUIElement
        let label: String
        let enabled: Bool
        let marked: Bool
        let menu: Int
    }
    var menus: [(element: AXUIElement, title: String, inner: Bool)] = []
    var commands: [Command] = []
    let until = DispatchTime.now() + menuTime

    func menuAmong(_ children: [AXUIElement]) -> AXUIElement? {
        children.first { asString(copyAttr($0, "AXRole")) == "AXMenu" }
    }
    func read(_ menu: AXUIElement, title: String, inner: Bool) {
        let at = menus.count
        menus.append((menu, title, inner))
        for item in asElements(copyAttr(menu, "AXChildren")).prefix(menuCommandsEach) {
            guard commands.count < menuCommands, DispatchTime.now() < until else { return }
            let (v, err) = copyMany(item, ["AXTitle", "AXEnabled", "AXMenuItemMarkChar", "AXChildren"])
            // A line between two groups has no title.
            guard err == .success, let label = nonEmpty(asString(v[0])) else { continue }
            let below = asElements(v[3])
            if !below.isEmpty {
                // What other apps offer for the selection is not its own.
                if !inner, label != "Services", let more = menuAmong(below) {
                    read(more, title: label, inner: true)
                }
                continue
            }
            commands.append(
                Command(
                    element: item, label: clip(label, maxLabelChars), enabled: asBool(v[1]) ?? true,
                    marked: nonEmpty(asString(v[2])) != nil, menu: at))
        }
    }
    for item in asElements(copyAttr(bar, "AXChildren")) {
        guard DispatchTime.now() < until, let title = nonEmpty(asString(copyAttr(item, "AXTitle"))),
            // The system's own menu, the same in every app: sleep, shut down.
            title != "Apple", let menu = menuAmong(asElements(copyAttr(item, "AXChildren")))
        else { continue }
        read(menu, title: title, inner: false)
    }

    let epoch = currentEpoch(pid: pid)
    func name(_ w: inout JSONWriter, _ el: AXUIElement) {
        w.field("handle", register(el, pid: pid, epoch: epoch))
        w.field("identity", UInt64(CFHash(el)))
    }
    var w = JSONWriter()
    w.beginObject()
    name(&w, bar)
    w.beginArray("menus")
    for m in menus {
        w.beginObject()
        name(&w, m.element)
        w.field("title", clip(m.title, maxLabelChars))
        w.field("inner", m.inner)
        w.endObject()
    }
    w.endArray()
    w.beginArray("commands")
    for c in commands {
        w.beginObject()
        name(&w, c.element)
        w.field("label", c.label)
        w.field("enabled", c.enabled)
        w.field("marked", c.marked)
        w.field("menu", Int64(c.menu))
        w.endObject()
    }
    w.endArray()
    w.endObject()
    return odBuffer(w.out, len)
}

/// Whether `item` is in a menu of the menu bar that is closed: then it is
/// nowhere on the screen, whatever place it gives.
private func isInClosedMenu(_ item: AXUIElement) -> Bool {
    var at: AXUIElement? = item
    for _ in 0..<8 {
        guard let e = at else { return false }
        let (v, err) = copyMany(e, ["AXRole", "AXParent", "AXSelected"])
        guard err == .success, let role = asString(v[0]), menuRoles.contains(role) else { return false }
        if role == "AXMenuBarItem" { return asBool(v[2]) != true }
        at = asElement(v[1])
    }
    return false
}

// MARK: - Live reads

/// Is `el` an editor in a page of Firefox's, with its text in elements of its
/// own? Once Firefox has emptied one for somebody, the cursor of some stays in
/// front of each letter that is typed.
private func isInParagraphs(_ el: AXUIElement) -> Bool {
    let inside = asElements(copyAttr(el, "AXChildren")).prefix(4)
    return inside.contains { asString(copyAttr($0, "AXRole")) == "AXGroup" }
}

/// Safari has a box for a number as a text field, with its two arrows in it.
private func hasArrows(_ field: Info) -> Bool {
    guard field.role == "AXTextField" else { return false }
    return field.children.prefix(4).contains { asString(copyAttr($0, "AXRole")) == "AXIncrementor" }
}

private func writeLive(
    _ w: inout JSONWriter, handle: UInt64, element: AXUIElement, info: Info, pid: pid_t
) {
    var info = info
    if info.role == "AXMenuItem", isInClosedMenu(element) { info.frame = .zero }
    if info.label.isEmpty, inheritsTextLabel.contains(info.role), let t = descendantText(element, role: info.role) {
        info.label = t
    }
    writeElement(&w, handle: handle, element: element, info: info, parent: nil)
    var parentLabel: String?
    if let parent = asElement(copyAttr(element, "AXParent")) {
        parentLabel = nonEmpty(asString(copyAttr(parent, "AXTitle")))
            ?? nonEmpty(asString(copyAttr(parent, "AXDescription")))
    }
    w.field("parent_label", parentLabel)
    let field = textRoles.contains(info.role)
    let page = field || mayShowPages(pid) ? webArea(around: element) : nil
    // Chrome's address bar shows a text that is put in, and Return does
    // nothing then: it looks up only what is typed.
    let typed = page != nil ? !isGecko(pid) || field && isInParagraphs(element) : field && isChromium(pid)
    if typed { w.field("by_keys", true) }
    if page != nil, hasArrows(info) { w.field("number", true) }
    writeApp(&w, pid: pid, windowTitle: false, page: page.flatMap(pageAddress))
    w.endObject()
}

/// What was found of an element, for Rust.
private enum Live {
    case told(String)
    case failed(code: String, String)

    static let none = Live.told("null")
}

/// Give Rust what `read` finds in `app`, or say that the app does not answer.
private func reply(
    from app: pid_t, _ len: UnsafeMutablePointer<Int>?, _ read: () -> Live
) -> UnsafeMutablePointer<UInt8>? {
    switch whole(read) {
    case .told(let json): return odBuffer(json, len)
    case .failed(let code, let message): return odError(code, message, len)
    case nil: return odError("timeout", silent(appIdentity(app).name), len)
    }
}

private func live(_ el: AXUIElement, pid: pid_t, handle known: UInt64? = nil) -> Live {
    let (info, err) = readInfo(el)
    guard let info else { return .failed(code: axErrorCode(err), "reading element: AXError \(err.rawValue)") }
    let handle = known ?? register(el, pid: pid, epoch: currentEpoch(pid: pid))
    var w = JSONWriter()
    writeLive(&w, handle: handle, element: el, info: info, pid: pid)
    return .told(w.out)
}

private func live(_ el: AXUIElement) -> Live {
    var pid: pid_t = 0
    guard AXUIElementGetPid(el, &pid) == .success else { return .failed(code: "gone", "element has no process") }
    return live(el, pid: pid)
}

@_cdecl("od_ax_read")
public func od_ax_read(_ handle: UInt64, _ len: UnsafeMutablePointer<Int>?) -> UnsafeMutablePointer<UInt8>? {
    guard let entry = lookup(handle) else { return odError("gone", "unknown handle \(handle)", len) }
    askPages(of: entry.pid, unlessWithin: placesLast)
    return reply(from: entry.pid, len) { live(entry.element, pid: entry.pid, handle: handle) }
}

/// The focused element of `pid` (`pid <= 0`: of the focused application).
/// Returns the JSON `null` when nothing is focused.
/// The switch that a screen reader sets in an app. It changes more than what
/// the app tells, such as how its windows move: it is on only while needed.
private let tellsAll = "AXEnhancedUserInterface"
/// The apps in which it was set, and when that was needed last.
private let toldAll = Locked<[pid_t: DispatchTime]>([:])
/// Those that tell no more with it.
private let tellNoMore = Locked<Set<pid_t>>([])
/// How long an app may take for it. Chromium waits two seconds by itself.
private let allWithin = DispatchTimeInterval.seconds(5)
/// It is taken back when nothing needed it for this long. The app makes its
/// pages' trees anew then, and a card can wait for its answer for two minutes.
private let allFor = DispatchTimeInterval.seconds(150)

/// Have `pid` tell all it knows, for a while.
private func askForAll(_ pid: pid_t) {
    guard toldAll.with({ $0.updateValue(.now(), forKey: pid) }) == nil else { return }
    let app = appElement(pid)
    if asBool(copyAttr(app, tellsAll)) == true {
        // Somebody else needs it, and takes it back.
        toldAll.with { $0[pid] = nil }
        return
    }
    _ = takenBackAtTheEnd
    // An app may answer that it does not know this, and do it.
    _ = AXUIElementSetAttributeValue(app, tellsAll as CFString, kCFBooleanTrue)
    takeBackLater(pid)
}

private func takeBack(_ pid: pid_t) {
    guard toldAll.with({ $0.removeValue(forKey: pid) }) != nil else { return }
    _ = AXUIElementSetAttributeValue(appElement(pid), tellsAll as CFString, kCFBooleanFalse)
}

private func takeBackLater(_ pid: pid_t) {
    DispatchQueue.global().asyncAfter(deadline: .now() + allFor) {
        guard let needed = toldAll.with({ $0[pid] }) else { return }
        if needed + allFor > .now() { takeBackLater(pid) } else { takeBack(pid) }
    }
}

/// Set once: no app keeps it when the program ends.
private let takenBackAtTheEnd: Void = {
    atexit {
        for pid in toldAll.with({ Array($0.keys) }) { takeBack(pid) }
    }
}()

/// `pid` was asked for all, and that did not make it tell more.
private func tellsNoMore(_ pid: pid_t) {
    tellNoMore.with { _ = $0.insert(pid) }
    takeBack(pid)
}

private let boxRoles: Set<String> = ["AXCheckBox", "AXRadioButton"]

/// Is `box` there, and does not say whether it is on?
private func isSilent(_ box: AXUIElement) -> Bool {
    let (v, err) = copyMany(box, ["AXValue"])
    return err != .invalidUIElement && nonEmpty(asString(v[0])) == nil
}

/// Are there boxes in the page of a browser made with Chromium, seen in
/// `walk`, that do not say whether they are on? Then it is asked for all, and
/// that goes on while there are any. Not an app made with Electron: it may
/// take this for a screen reader, and look different from then on.
private func asksForBoxes(_ pid: pid_t, _ walk: Walk) -> Bool {
    guard isChromium(pid), !tellNoMore.with({ $0.contains(pid) }), !walk.boxes.isEmpty,
        walk.page.flatMap(pageAddress) != nil
    else { return false }
    if walk.boxesAreSilent || toldAll.with({ $0[pid] != nil }) { askForAll(pid) }
    return walk.boxesAreSilent
}

/// Read a box that did not say whether it is ticked. A page in Chromium says
/// so only where all is asked for.
@_cdecl("od_ax_read_box")
public func od_ax_read_box(_ handle: UInt64, _ len: UnsafeMutablePointer<Int>?) -> UnsafeMutablePointer<UInt8>? {
    guard let entry = lookup(handle) else { return odError("gone", "unknown handle \(handle)", len) }
    let pid = entry.pid
    func says() -> Bool { nonEmpty(asString(copyAttr(entry.element, "AXValue"))) != nil }
    // The page may be told anew, with other elements in it.
    func isGone() -> Bool { copyMany(entry.element, ["AXRole"]).1 == .invalidUIElement }
    if isChromium(pid), !tellNoMore.with({ $0.contains(pid) }), !says() {
        askForAll(pid)
        if !awaits(pid, within: allWithin, { says() || isGone() }) { tellsNoMore(pid) }
    }
    return od_ax_read(handle, len)
}

@_cdecl("od_ax_focused")
public func od_ax_focused(_ pid: Int32, _ len: UnsafeMutablePointer<Int>?) -> UnsafeMutablePointer<UInt8>? {
    _ = setupOnce
    let root = pid > 0 ? appElement(pid) : AXUIElementCreateSystemWide()
    return reply(from: pid > 0 ? pid : frontmostPid(), len) {
        asElement(copyAttr(root, "AXFocusedUIElement")).map { live($0) } ?? .none
    }
}

/// The button that Return presses with the focus on the element `near`, or
/// (`near == 0`) in the focused window of `pid` (`pid <= 0`: of the focused
/// application): the default button of its sheet or window. Returns the JSON
/// `null` when there is none.
@_cdecl("od_ax_default_button")
public func od_ax_default_button(
    _ near: UInt64, _ pid: Int32, _ len: UnsafeMutablePointer<Int>?
) -> UnsafeMutablePointer<UInt8>? {
    _ = setupOnce
    let entry = near != 0 ? lookup(near) : nil
    if near != 0, entry == nil { return odError("gone", "unknown handle \(near)", len) }
    let app = entry?.pid ?? (pid > 0 ? pid : frontmostPid())
    return reply(from: app, len) {
        var windows: [AXUIElement] = []
        if let element = entry?.element {
            // The sheet, where it is in one: `AXWindow` is the window under it.
            // The window itself has the focus where none of its controls does.
            windows = ["AXTopLevelUIElement", "AXWindow"].compactMap { asElement(copyAttr(element, $0)) } + [element]
        } else if let window = asElement(copyAttr(appElement(app), "AXFocusedWindow")) {
            let sheets = asElements(copyAttr(window, "AXChildren")).filter {
                asString(copyAttr($0, "AXRole")) == "AXSheet"
            }
            windows = sheets + [window]
        }
        let button = windows.first.flatMap { asElement(copyAttr($0, "AXDefaultButton")) }
        return button.map { live($0) } ?? .none
    }
}

@_cdecl("od_ax_hit_test")
public func od_ax_hit_test(_ x: Double, _ y: Double, _ len: UnsafeMutablePointer<Int>?) -> UnsafeMutablePointer<UInt8>? {
    _ = setupOnce
    // Of deskmage's own windows macOS would ask on this thread, and they
    // belong to the main one.
    if isOurs(CGPoint(x: x, y: y)) { return odBuffer("null", len) }
    var el: AXUIElement?
    let err = AXUIElementCopyElementAtPosition(AXUIElementCreateSystemWide(), Float(x), Float(y), &el)
    guard err == .success, let el else {
        return err == .noValue ? odBuffer("null", len) : odError(axErrorCode(err), "hit test: AXError \(err.rawValue)", len)
    }
    var pid: pid_t = 0
    AXUIElementGetPid(el, &pid)
    let top = asPageSays(pid, el) {
        var now: AXUIElement?
        let err = AXUIElementCopyElementAtPosition(AXUIElementCreateSystemWide(), Float(x), Float(y), &now)
        return err == .success ? now : nil
    }
    AXUIElementGetPid(top, &pid)
    return reply(from: pid, len) { live(top) }
}

/// A page in Chromium answers within so long what is at a point in it. (It took
/// 16 ms at most on a slow Mac.)
private let pageAnswers = DispatchTimeInterval.milliseconds(80)

/// What is at a point where `pid` said at first that `hit` is. In a page
/// Chromium guesses at first, by where everything is: then it may say what is
/// under something that floats there. It asks the page meanwhile, and says what
/// that answered to who asks `again`.
private func asPageSays(_ pid: pid_t, _ hit: AXUIElement, _ again: () -> AXUIElement?) -> AXUIElement {
    guard isChromium(pid), webArea(around: hit) != nil else { return hit }
    var top = hit
    _ = awaits(pid, within: pageAnswers) {
        guard let now = again(), !CFEqual(now, hit) else { return false }
        top = now
        return true
    }
    return top
}

/// The element `handle`, then what holds it, up to its window or (a menu)
/// its app: handle, identity and role of each.
@_cdecl("od_ax_holders")
public func od_ax_holders(_ handle: UInt64, _ len: UnsafeMutablePointer<Int>?) -> UnsafeMutablePointer<UInt8>? {
    guard let entry = lookup(handle) else { return odError("gone", "unknown handle \(handle)", len) }
    let epoch = currentEpoch(pid: entry.pid)
    var w = JSONWriter()
    w.beginObject()
    w.beginArray("holders")
    var at: AXUIElement? = entry.element
    for i in 0..<96 {
        guard let el = at else { break }
        let (v, err) = copyMany(el, ["AXRole", "AXSubrole", "AXParent"])
        guard err == .success else {
            return odError(axErrorCode(err), "reading what holds an element: AXError \(err.rawValue)", len)
        }
        let role = asString(v[0]) ?? "AXUnknown"
        if role == "AXApplication" { break }
        w.beginObject()
        w.field("handle", i == 0 ? handle : register(el, pid: entry.pid, epoch: epoch))
        w.field("identity", UInt64(CFHash(el)))
        w.field("role", role)
        w.field("subrole", asString(v[1]))
        w.endObject()
        at = asElement(v[2])
    }
    w.endArray()
    w.endObject()
    return odBuffer(w.out, len)
}

// MARK: - Actions

/// How long an action waits for the app's reply (see `act`).
private let replyWait: Float = 0.010

/// `od_ax_perform` result: the action was delivered; the app had not
/// replied within `replyWait`.
private let delivered: Int32 = 1

/// `od_ax_perform` results for an element that a click would not go to:
/// something else of the app is on top of it, or there is another control
/// in its middle.
private let covered: Int32 = -3
private let occupied: Int32 = -4

/// `od_ax_perform` result: this element takes a number, and that is none.
private let noNumber: Int32 = -5

/// Operation codes for `od_ax_perform`.
private enum Op: Int32 {
    case press = 0, focus = 1, setValue = 2, insertText = 3, scrollBy = 4, raise = 5, open = 6, showMenu = 7
}

private func offers(_ el: AXUIElement, _ action: String) -> Bool {
    var names: CFArray?
    guard AXUIElementCopyActionNames(el, &names) == .success else { return false }
    return (names as? [String])?.contains(action) ?? false
}

/// Have `el` do one of its actions.
///
/// AppKit acts on AXPress at once but holds the reply while it flashes the
/// button (~100 ms), and an action that opens a menu does not reply until
/// the menu closes. Wait briefly: a reply carries any real error; a timeout
/// means the request was delivered and the app is handling it, exactly as a
/// hardware click would be.
private func act(_ el: AXUIElement, _ action: String) -> Int32 {
    AXUIElementSetMessagingTimeout(el, replyWait)
    let err = AXUIElementPerformAction(el, action as CFString)
    AXUIElementSetMessagingTimeout(el, 0)  // back to the global timeout
    return err == .cannotComplete ? delivered : err.rawValue
}

/// Have the app bring the element into view. 1: it was told to, and may take
/// a moment.
@_cdecl("od_ax_show")
public func od_ax_show(_ handle: UInt64) -> Int32 {
    guard let el = lookup(handle)?.element, offers(el, "AXScrollToVisible") else { return 0 }
    let told = act(el, "AXScrollToVisible")
    return told == 0 || told == delivered ? 1 : 0
}

/// What holds rows and items: a step up from one leads out of the item.
private let listRoles: Set<String> = [
    "AXTable", "AXOutline", "AXList", "AXGrid", "AXBrowser", "AXScrollArea", "AXWebArea", "AXSheet",
    "AXWindow", "AXApplication",
]

/// `el` and what is around it, up to the row or item of a list it is in.
private func upToItem(_ el: AXUIElement) -> [(element: AXUIElement, role: String, parent: AXUIElement?)] {
    var out: [(element: AXUIElement, role: String, parent: AXUIElement?)] = []
    var at: AXUIElement? = el
    while let e = at, out.count < 6 {
        let (v, err) = copyMany(e, ["AXRole", "AXParent"])
        guard err == .success, let role = asString(v[0]), !listRoles.contains(role) else { break }
        at = asElement(v[1])
        out.append((e, role, at))
        if role == "AXRow" { break }
    }
    return out
}

/// Roles that only show something: pressing one means the row it is in.
private let passiveRoles: Set<String> = ["AXStaticText", "AXCell", "AXGroup", "AXUnknown"]

/// Select the row or item that is `el`, or that `el` is part of. Rows have
/// no press action. Nil: there is none.
private func select(_ el: AXUIElement) -> Int32? {
    for (i, at) in upToItem(el).enumerated() {
        if settable(at.element, "AXSelected") {
            // Through the list, where that can be: it then drops what was
            // selected before, as a click does.
            for name in ["AXSelectedRows", "AXSelectedChildren"] {
                if let list = at.parent, settable(list, name),
                    AXUIElementSetAttributeValue(list, name as CFString, [at.element] as CFArray) == .success
                {
                    return 0
                }
            }
            return AXUIElementSetAttributeValue(at.element, "AXSelected" as CFString, kCFBooleanTrue).rawValue
        }
        if i == 0, at.role != "AXRow", !passiveRoles.contains(at.role) { return nil }
    }
    return nil
}

/// Roles that take a click for themselves, wherever they are.
private let controlRoles: Set<String> = [
    "AXButton", "AXMenuButton", "AXPopUpButton", "AXCheckBox", "AXRadioButton", "AXLink", "AXMenuItem",
    "AXMenuBarItem", "AXDisclosureTriangle", "AXTextField", "AXSecureTextField", "AXTextArea", "AXComboBox",
    "AXSlider", "AXIncrementor",
]

/// Whether `outer` is around `el` (or is `el`), and whether a control is on
/// the way there.
private func isIn(_ el: AXUIElement, _ outer: AXUIElement) -> (yes: Bool, throughControl: Bool) {
    var at: AXUIElement? = el
    var control = false
    for _ in 0..<96 {
        guard let e = at else { break }
        if CFEqual(e, outer) { return (true, control) }
        let (v, err) = copyMany(e, ["AXRole", "AXParent"])
        guard err == .success else { break }
        control = control || controlRoles.contains(asString(v[0]) ?? "")
        at = asElement(v[1])
    }
    return (false, false)
}

/// The part of `frame`, which is where `el` is, that shows in what it is in:
/// Safari has a page be as long as all that is in it, and its middle far below
/// the window. All of it, if none does.
private func showing(_ frame: CGRect, of el: AXUIElement) -> CGRect {
    var shown = frame
    var at = asElement(copyAttr(el, "AXParent"))
    for _ in 0..<96 {
        guard let e = at else { break }
        let (v, err) = copyMany(e, ["AXRole", "AXParent", "AXPosition", "AXSize"])
        guard err == .success else { break }
        let role = asString(v[0])
        if role == "AXScrollArea" || role == "AXWindow", let p = asPoint(v[2]), let s = asSize(v[3]),
            s.width > 0, s.height > 0
        {
            shown = shown.intersection(CGRect(origin: p, size: s))
        }
        if role == "AXWindow" { break }
        at = asElement(v[1])
    }
    return shown.isEmpty ? frame : shown
}

/// Click `el` with mouse events sent to its app alone: the pointer stays
/// where it is and no window comes forward. For what accessibility has no
/// action for, and only if the app itself says that `el` is what is there:
/// not a sheet or a popover over it, and not a button inside it, which
/// nobody was asked about.
private func click(_ el: AXUIElement, pid: pid_t, right: Bool = false, clicks: Int32 = 1) -> Int32 {
    func frame() -> CGRect? {
        guard let p = asPoint(copyAttr(el, "AXPosition")), let s = asSize(copyAttr(el, "AXSize")),
            s.width > 0, s.height > 0
        else { return nil }
        return CGRect(origin: p, size: s)
    }
    let isPage = isChromium(pid)
    // Chromium has what is out of view as a line at the edge of the page.
    func isALine(_ f: CGRect) -> Bool { isPage && min(f.width, f.height) < 2 }
    guard var at = frame() else { return AXError.actionUnsupported.rawValue }
    if isALine(at), offers(el, "AXScrollToVisible") {
        _ = act(el, "AXScrollToVisible")
        _ = awaits(pid, within: fieldWait) { frame().map { !isALine($0) } ?? true }
        guard let now = frame() else { return AXError.actionUnsupported.rawValue }
        at = now
    }
    func hitTest() -> AXUIElement? {
        var hit: AXUIElement?
        let err = AXUIElementCopyElementAtPosition(appElement(pid), Float(at.midX), Float(at.midY), &hit)
        return err == .success ? hit : nil
    }
    func isThere() -> Int32 {
        guard let first = hitTest() else { return covered }
        let hit = asPageSays(pid, first, hitTest)
        let inside = isIn(hit, el)
        if inside.throughControl { return occupied }
        // A hit test may stop at what holds the element. Of a line at the
        // edge that says nothing.
        return inside.yes || !isALine(at) && isIn(el, hit).yes ? 0 : covered
    }
    var there = isThere()
    if there != 0, isPage {
        // It may have been on its way there.
        _ = awaits(pid, within: fieldWait) {
            if let now = frame() { at = now }
            there = isThere()
            return there == 0
        }
    }
    guard there == 0 else { return there }
    let (x, y) = (at.midX, at.midY)
    for n in 1...clicks {
        for kind: Int32 in [1, 2] {  // down, up
            guard od_input_post_mouse(kind, right ? 1 : 0, x, y, n, 0, pid) == 0 else {
                return AXError.actionUnsupported.rawValue
            }
        }
    }
    return 0
}

/// Roles whose value is a number.
private let numberRoles: Set<String> = [
    "AXSlider", "AXIncrementor", "AXValueIndicator", "AXLevelIndicator", "AXCheckBox", "AXRadioButton",
    "AXDisclosureTriangle", "AXScrollBar", "AXSplitter",
]

/// `text` as the number it means to `el`: itself, a share of its range
/// ("50%"), or on and off.
private func number(_ text: String, for el: AXUIElement) -> Double? {
    let t = text.trimmingCharacters(in: .whitespaces).lowercased()
    if let n = Double(t) { return n }
    if t.hasSuffix("%"), let n = Double(t.dropLast().trimmingCharacters(in: .whitespaces)) {
        let low = (copyAttr(el, "AXMinValue") as? NSNumber)?.doubleValue ?? 0
        let high = (copyAttr(el, "AXMaxValue") as? NSNumber)?.doubleValue ?? 1
        return low + (high - low) * n / 100
    }
    if ["on", "true", "yes", "checked"].contains(t) { return 1 }
    if ["off", "false", "no", "unchecked"].contains(t) { return 0 }
    return nil
}

/// Roles that text is typed into.
private let textRoles: Set<String> = ["AXTextField", "AXTextArea", "AXComboBox"]

/// How long the field that takes the place of another may need to be there,
/// and how often it is looked for, unless its app tells of a change sooner.
private let fieldWait = DispatchTimeInterval.milliseconds(500)
private let fieldLook = DispatchTimeInterval.milliseconds(25)

/// Put the focus on the element of `handle`.
///
/// Some apps put another element in its place when the cursor comes:
/// Contacts does, in every field of a card. The handle then stands for that
/// one, if it has the focus, and the same role and name.
private func focus(_ handle: UInt64, _ entry: HandleEntry) -> Int32 {
    let was = readInfo(entry.element).0
    let err = AXUIElementSetAttributeValue(entry.element, "AXFocused" as CFString, kCFBooleanTrue)
    guard err == .success, let was else { return err.rawValue }
    let deadline = DispatchTime.now() + fieldWait
    var changes: Changes?
    while copyMany(entry.element, ["AXRole"]).1 == .invalidUIElement {
        if let now = asElement(copyAttr(appElement(entry.pid), "AXFocusedUIElement")),
            let info = readInfo(now).0, info.role == was.role, info.label == was.label
        {
            let its = HandleEntry(element: now, pid: entry.pid, epoch: entry.epoch)
            handleTable.with { $0.entries[handle] = its }
            break
        }
        guard DispatchTime.now() < deadline else { return AXError.invalidUIElement.rawValue }
        if changes == nil { changes = Changes(in: entry.pid) }
        changes?.wait(until: min(deadline, .now() + fieldLook))
    }
    return 0
}

/// Fill in what `handle` stands for: a text field with the focus in it, as a
/// person does. Contacts shows what is put in its other fields too, but saves
/// only the one that has the cursor, or had it.
private func fillIn(_ handle: UInt64, _ entry: HandleEntry, _ text: String) -> Int32 {
    if isUnheard(entry.element, pid: entry.pid, lines: text.contains(where: \.isNewline)) {
        return AXError.attributeUnsupported.rawValue
    }
    let (v, _) = copyMany(entry.element, ["AXRole", "AXFocused"])
    if textRoles.contains(asString(v[0]) ?? ""), asBool(v[1]) == false, settable(entry.element, "AXFocused"),
        focus(handle, entry) == AXError.invalidUIElement.rawValue
    {
        return AXError.invalidUIElement.rawValue
    }
    return setValue(lookup(handle)?.element ?? entry.element, pid: entry.pid, text)
}

/// Returns once `done`, or after `within`: whether it is.
private func awaits(_ pid: pid_t, within: DispatchTimeInterval, _ done: () -> Bool) -> Bool {
    let deadline = DispatchTime.now() + within
    var changes: Changes?
    while !done() {
        guard DispatchTime.now() < deadline else { return false }
        if changes == nil { changes = Changes(in: pid) }
        changes?.wait(until: min(deadline, .now() + fieldLook))
    }
    return true
}

/// How long Firefox may take to do to a text what it said it did: its page
/// can be busy with what the focus brought about.
private let textChangesWithin = DispatchTimeInterval.seconds(1)

/// Firefox says at once that it took a text. In its own time the cursor comes
/// into the field, then what was there, `was`, is another text, and then the
/// cursor is behind the new one, at `end`. Whatever comes next, a text or a
/// key, needs all of that: else it goes where the cursor was, and what this
/// one did is taken for its own doing. Returns whether the text has come.
private func hasCome(_ el: AXUIElement, pid: pid_t, _ was: String, end: Int) -> Bool {
    func isBehind() -> Bool {
        let at = asRange(copyAttr(el, "AXSelectedTextRange"))
        return at?.location == end && at?.length == 0
    }
    guard awaits(pid, within: textChangesWithin, { asString(copyAttr(el, "AXValue")) != was }) else { return false }
    _ = awaits(pid, within: fieldWait, isBehind)
    return true
}

private func setText(_ el: AXUIElement, pid: pid_t, _ text: String) -> Int32 {
    let gecko = isGecko(pid)
    let area = !gecko && asString(copyAttr(el, "AXRole")) == "AXTextArea"
    let was = gecko || area ? asString(copyAttr(el, "AXValue")) : nil
    // That Firefox does it again would not show.
    if was == text { return 0 }
    if area, let was, !isInWebKit(el, pid: pid), rewrite(el, pid: pid, was, as: text) { return 0 }
    let err = AXUIElementSetAttributeValue(el, "AXValue" as CFString, text as CFString)
    if err == .success, gecko, let was { _ = hasCome(el, pid: pid, was, end: text.utf16.count) }
    return err.rawValue
}

/// Make `text` of what is in a text area by changing only what differs: a new
/// value looks the same all over, and what was bold, a link or a picture in it
/// would be gone. False: it is not so now, and the value has to be set.
/// (Not in WebKit's pages. There a text for what is selected is taken, and
/// nothing comes of it.)
private func rewrite(_ el: AXUIElement, pid: pid_t, _ was: String, as text: String) -> Bool {
    guard !was.isEmpty, settable(el, "AXSelectedTextRange"), settable(el, "AXSelectedText") else { return false }
    func select(_ range: NSRange) -> Bool {
        var range = CFRange(location: range.location, length: range.length)
        guard let chosen = AXValueCreate(.cfRange, &range) else { return false }
        return AXUIElementSetAttributeValue(el, "AXSelectedTextRange" as CFString, chosen) == .success
    }
    for change in changes(from: was as NSString, to: text as NSString) {
        guard select(change.range),
            AXUIElementSetAttributeValue(el, "AXSelectedText" as CFString, change.text as CFString) == .success
        else { return false }
    }
    guard awaits(pid, within: textChangesWithin, { asString(copyAttr(el, "AXValue")) == text }) else { return false }
    // Where the cursor is after a new value.
    _ = select(NSRange(location: (text as NSString).length, length: 0))
    return true
}

/// More lines than these are not compared one by one: that takes too long.
private let mostLines = 2_000

/// What to put in place of which part of `old` to get `new`. The last one
/// comes first, so that it moves none of the others. A line that is as it was
/// stays.
private func changes(from old: NSString, to new: NSString) -> [(range: NSRange, text: String)] {
    let (were, are) = (old.components(separatedBy: "\n"), new.components(separatedBy: "\n"))
    let fewer = min(were.count, are.count)
    let first = zip(were, are).prefix { $0 == $1 }.count
    let last = zip(were.reversed(), are.reversed()).prefix(fewer - first).prefix { $0 == $1 }.count
    let (outs, ins) = (first..<were.count - last, first..<are.count - last)
    var (gone, come) = (Set(outs), Set(ins))
    if outs.count + ins.count <= mostLines {
        (gone, come) = ([], [])
        for step in are[ins].difference(from: were[outs]) {
            switch step {
            case .remove(let i, _, _): gone.insert(first + i)
            case .insert(let i, _, _): come.insert(first + i)
            }
        }
    }
    var found: [(range: NSRange, text: String)] = []
    // The next line of each, and where that of the old one starts.
    var (i, j, at) = (0, 0, 0)
    while i < were.count || j < are.count {
        let lines = were[i...].indices.prefix { gone.contains($0) }.map { were[$0] }
        let others = are[j...].indices.prefix { come.contains($0) }.map { are[$0] }
        let length = (lines.joined(separator: "\n") as NSString).length
        // Of the line ends, one goes or comes along: the one behind, or at the
        // end of the text the one before.
        let isLast = i + lines.count == were.count
        if lines.count == others.count {
            var at = at
            for (was, now) in zip(lines, others) {
                if let change = difference(was as NSString, now as NSString, at: at) { found.append(change) }
                at += (was as NSString).length + 1
            }
        } else if others.isEmpty {
            found.append((NSRange(location: isLast ? at - 1 : at, length: length + 1), ""))
        } else if lines.isEmpty {
            let text = others.joined(separator: "\n")
            found.append((NSRange(location: isLast ? at - 1 : at, length: 0), isLast ? "\n" + text : text + "\n"))
        } else if let change = difference(
            lines.joined(separator: "\n") as NSString, others.joined(separator: "\n") as NSString, at: at)
        {
            found.append(change)
        }
        if !lines.isEmpty { at += length + 1 }
        (i, j) = (i + lines.count, j + others.count)
        // Then one that both have.
        if i < were.count { at += (were[i] as NSString).length + 1 }
        (i, j) = (i + 1, j + 1)
    }
    return found.reversed()
}

/// The part of `old`, which starts at `at`, that is another one in `new`.
/// Nothing is taken apart that is one character for a reader.
private func difference(_ old: NSString, _ new: NSString, at: Int) -> (range: NSRange, text: String)? {
    func whole(_ s: NSString, _ i: Int) -> NSRange {
        i < s.length ? s.rangeOfComposedCharacterSequence(at: i) : NSRange(location: i, length: 0)
    }
    let most = min(old.length, new.length)
    var start = 0
    while start < most, old.character(at: start) == new.character(at: start) { start += 1 }
    if start == most, old.length == new.length { return nil }
    start = min(whole(old, start).location, whole(new, start).location)
    var end = 0
    while end < most - start, old.character(at: old.length - 1 - end) == new.character(at: new.length - 1 - end) {
        end += 1
    }
    for s in [old, new, old] {
        let first = whole(s, s.length - end)
        if first.location != s.length - end { end = s.length - NSMaxRange(first) }
    }
    let range = NSRange(location: start, length: old.length - start - end)
    let text = new.substring(with: NSRange(location: start, length: new.length - start - end))
    return (NSRange(location: at + range.location, length: range.length), text)
}

/// How much of `old` is replaced to get `new`, in UTF-16 units; -1 if that
/// makes something else of it.
@_cdecl("od_test_text_changes")
public func od_test_text_changes(_ old: UnsafePointer<CChar>?, _ new: UnsafePointer<CChar>?) -> Int32 {
    let (was, now) = (NSMutableString(string: odString(old)), odString(new))
    var replaced = 0
    for change in changes(from: was.copy() as? NSString ?? "", to: now as NSString) {
        replaced += change.range.length
        was.replaceCharacters(in: change.range, with: change.text)
    }
    return was as String == now ? Int32(replaced) : -1
}

/// Would `el` show what is put in there, and its page never hear of that? One
/// hears only of what is typed in an editor of Chromium's, which unlike any
/// other field there has its text inside, and in Firefox's boxes for a number.
/// Of several `lines`, some editors in Firefox make one, and break. So does
/// Draft.js in Safari, of any value that takes the place of a text: its page has
/// that, and a person sees an empty box from then on.
private func isUnheard(_ el: AXUIElement, pid: pid_t, lines: Bool) -> Bool {
    let role = asString(copyAttr(el, "AXRole"))
    if isGecko(pid) {
        return role == "AXIncrementor" || lines && textRoles.contains(role ?? "") && isInParagraphs(el)
    }
    guard role == "AXTextArea" || role == "AXTextField" else { return false }
    guard isChromium(pid) else {
        let classes = copyAttr(el, "AXDOMClassList") as? [String] ?? []
        guard classes.contains("public-DraftEditor-content") else { return false }
        return asString(copyAttr(el, "AXValue"))?.contains { !$0.isNewline } ?? false
    }
    var inside: CFIndex = 0
    let counted = ask { AXUIElementGetAttributeValueCount(el, "AXChildren" as CFString, &inside) }
    return counted == .success && inside > 0
}

/// Does what `handle` stands for take a value, of several lines if `lines` is
/// not 0? 0 for one that needs to be typed.
@_cdecl("od_ax_takes_value")
public func od_ax_takes_value(_ handle: UInt64, _ lines: Int32) -> Int32 {
    guard let entry = lookup(handle) else { return 1 }
    return whole { isUnheard(entry.element, pid: entry.pid, lines: lines != 0) } == true ? 0 : 1
}

/// What may have come of a text that `handle` took while it was empty: 1 if it
/// may show that and its page not know, 2 if it may also have put back what it
/// did not do itself. So do editors in Chromium; one of a single line is rare,
/// and a box of the browser's own with one line may be empty because its page
/// has taken the text.
@_cdecl("od_ax_taken")
public func od_ax_taken(_ handle: UInt64) -> Int32 {
    guard let entry = lookup(handle), isChromium(entry.pid) else { return 0 }
    switch whole({ asString(copyAttr(entry.element, "AXRole")) }) {
    case "AXTextArea": return 2
    case "AXTextField": return 1
    default: return 0
    }
}

/// Is `handle` a text box of the browser's own? An editor that a page made has
/// its text in elements that it draws by itself. 0 also if nobody can tell: of
/// an empty one, or in WebKit.
@_cdecl("od_ax_draws_at_once")
public func od_ax_draws_at_once(_ handle: UInt64) -> Int32 {
    guard let entry = lookup(handle) else { return 0 }
    let (el, gecko) = (entry.element, isGecko(entry.pid))
    guard gecko || isChromium(entry.pid), textRoles.contains(asString(copyAttr(el, "AXRole")) ?? ""),
        asString(copyAttr(el, "AXValue"))?.contains(where: { !$0.isNewline }) ?? false
    else { return 0 }
    if gecko { return isInParagraphs(el) ? 0 : 1 }
    var inside: CFIndex = 0
    let counted = ask { AXUIElementGetAttributeValueCount(el, "AXChildren" as CFString, &inside) }
    return counted == .success && inside == 0 ? 1 : 0
}

/// The least and the most that `handle` takes as a number go into `out`, and
/// where it stands, if that is a number. Returns 1 if it tells them.
@_cdecl("od_ax_range")
public func od_ax_range(_ handle: UInt64, _ out: UnsafeMutablePointer<Double>?) -> Int32 {
    guard let out, let entry = lookup(handle) else { return 0 }
    let (v, _) = copyMany(entry.element, ["AXMinValue", "AXMaxValue", "AXValue"])
    guard let low = v[0] as? NSNumber, let high = v[1] as? NSNumber else { return 0 }
    (out[0], out[1]) = (low.doubleValue, high.doubleValue)
    out[2] = (v[2] as? NSNumber)?.doubleValue ?? .nan
    return 1
}

private func setValue(_ el: AXUIElement, pid: pid_t, _ text: String) -> Int32 {
    guard let role = asString(copyAttr(el, "AXRole")), numberRoles.contains(role) else {
        return setText(el, pid: pid, text)
    }
    guard let n = number(text, for: el) else { return noNumber }
    if !settable(el, "AXValue"), let now = copyAttr(el, "AXValue") as? NSNumber, n == 0 || n == 1 {
        // A check box: pressed if it is not that way yet.
        return now.doubleValue == n ? 0 : act(el, "AXPress")
    }
    // Chromium takes a number only as a text. At any other it says that all is
    // well, and empties the box. A slider in a page of WebKit says so, and
    // stays where it is.
    let digits = isChromium(pid) || role == "AXSlider" && isInWebKit(el, pid: pid)
    let value: CFTypeRef = digits ? inDigits(text, n) as CFString : n as CFNumber
    return AXUIElementSetAttributeValue(el, "AXValue" as CFString, value).rawValue
}

/// The number `n` in digits: as it was written in `text`, if that has nothing
/// else.
private func inDigits(_ text: String, _ n: Double) -> String {
    let text = text.trimmingCharacters(in: .whitespaces)
    if text.allSatisfy({ "0123456789.-".contains($0) }) { return text }
    return n == n.rounded() && abs(n) < 1e15 ? String(Int64(n)) : String(n)
}

/// Whether `text`, which means the number `n`, is written as `digits` there: 1
/// for yes, 0 for no.
@_cdecl("od_test_in_digits")
public func od_test_in_digits(_ text: UnsafePointer<CChar>?, _ n: Double, _ digits: UnsafePointer<CChar>?) -> Int32 {
    inDigits(odString(text), n) == odString(digits) ? 1 : 0
}

/// Where the cursor is in a text, and how long that is. One of them is
/// another once something was put in. Nil: it is not told.
private func written(_ el: AXUIElement) -> [Int]? {
    let (v, err) = copyMany(el, ["AXNumberOfCharacters", "AXSelectedTextRange"])
    guard err == .success, let long = (v[0] as? NSNumber)?.intValue ?? asString(copyAttr(el, "AXValue"))?.utf16.count
    else { return nil }
    let chosen = asRange(v[1])
    return [long, chosen?.location ?? -1, chosen?.length ?? -1]
}

/// Whether a text can be put in at the cursor. In Firefox that is so only if
/// nothing is there yet: it puts it before what is there, wherever the cursor
/// is.
private func insertsAtCursor(_ el: AXUIElement, pid: pid_t) -> Bool {
    !isGecko(pid) || asString(copyAttr(el, "AXValue"))?.isEmpty == true
}

/// The same for the element of `handle`: 1 for yes, 0 for no.
@_cdecl("od_ax_inserts")
public func od_ax_inserts(_ handle: UInt64) -> Int32 {
    guard let entry = lookup(handle) else { return 0 }
    return whole { insertsAtCursor(entry.element, pid: entry.pid) } == true ? 1 : 0
}

/// Put `text` in at the cursor, in place of what is selected.
///
/// Some apps say that they took it, and drop it. Then it is not supported
/// after all, and the caller has it typed.
private func insert(_ el: AXUIElement, pid: pid_t, _ text: String) -> Int32 {
    guard insertsAtCursor(el, pid: pid) else { return AXError.attributeUnsupported.rawValue }
    let was = written(el)
    let err = AXUIElementSetAttributeValue(el, "AXSelectedText" as CFString, text as CFString)
    guard err == .success, !text.isEmpty, let was else { return err.rawValue }
    if isGecko(pid), hasCome(el, pid: pid, "", end: text.utf16.count) { return 0 }
    // (An editor in a page may have it further inside: there the cursor tells.)
    let taken = awaits(pid, within: fieldWait) { written(el) != was }
    return taken ? 0 : AXError.attributeUnsupported.rawValue
}

/// Returns 0 on success, 1 when an action was delivered but not yet
/// acknowledged, an AXError raw value, -1 for an unknown handle, -3 when
/// the element is covered, -4 when another control is in its middle, or -5
/// for a value that is no number where one is needed.
@_cdecl("od_ax_perform")
public func od_ax_perform(
    _ handle: UInt64, _ op: Int32, _ text: UnsafePointer<CChar>?, _ dx: Int32, _ dy: Int32
) -> Int32 {
    guard let entry = lookup(handle) else { return -1 }
    let done = perform(Op(rawValue: op), handle, entry, text, dx, dy)
    if done == 0 || done == delivered { endStep(of: entry.pid, after: Op(rawValue: op)) }
    return done
}

/// Let the app be done with what was changed in it.
///
/// A step that can be undone ends in AppKit with the event that brought it
/// about. Through accessibility there is none, and it ends with the next one.
/// Only then does the document count as changed, for which AppKit waits until
/// no event is left. If that next one was the Command of a Command-S, the S
/// is there before: the save waits for the change to be counted, that waits
/// for the save, and the app stands still for good (macOS 26 and 27).
private func endStep(of pid: pid_t, after op: Op?) {
    // In a browser, a page would hear of the key.
    guard op == .press || op == .setValue || op == .insertText,
        !isSafari(pid), !isChromium(pid), !isGecko(pid)
    else { return }
    postNothing(pid: pid)
}

private func perform(
    _ op: Op?, _ handle: UInt64, _ entry: HandleEntry, _ text: UnsafePointer<CChar>?, _ dx: Int32, _ dy: Int32
) -> Int32 {
    let el = entry.element
    switch op {
    case .press:
        if offers(el, "AXPress") { return act(el, "AXPress") }
        return select(el) ?? click(el, pid: entry.pid)
    case .open:
        if let at = upToItem(el).first(where: { offers($0.element, "AXOpen") }) { return act(at.element, "AXOpen") }
        return click(el, pid: entry.pid, clicks: 2)
    case .showMenu:
        if let at = upToItem(el).first(where: { offers($0.element, "AXShowMenu") }) {
            return act(at.element, "AXShowMenu")
        }
        return click(el, pid: entry.pid, right: true)
    case .focus:
        return focus(handle, entry)
    case .setValue:
        return fillIn(handle, entry, odString(text))
    case .insertText:
        return insert(el, pid: entry.pid, odString(text))
    case .scrollBy:
        guard let p = asPoint(copyAttr(el, "AXPosition")), let s = asSize(copyAttr(el, "AXSize")) else {
            return AXError.cannotComplete.rawValue
        }
        // A scroll-wheel event addressed to the app, in the middle of what shows
        // of the element: no pointer movement, no activation.
        let at = showing(CGRect(origin: p, size: s), of: el)
        return postScroll(x: at.midX, y: at.midY, dx: dx, dy: dy, pid: entry.pid) == 0 ? 0 : AXError.failure.rawValue
    case .raise:
        let window = asElement(copyAttr(el, "AXWindow")) ?? el
        let err = AXUIElementPerformAction(window, "AXRaise" as CFString)
        NSRunningApplication(processIdentifier: entry.pid)?.activate()
        return err.rawValue
    case nil:
        return AXError.illegalArgument.rawValue
    }
}

// MARK: - Launching apps

private let appDirectories = [
    "/Applications", "/Applications/Utilities", "/System/Applications",
    "/System/Applications/Utilities", NSHomeDirectory() + "/Applications",
    // Safari is updated apart from the system. What stands for it in
    // /Applications is a hidden link, which is not among the items there.
    "/System/Cryptexes/App/System/Applications",
]

/// The apps in those folders, and in the folders inside them that are not
/// apps themselves (Adobe's are in one each).
private func installedApps() -> [URL] {
    func items(_ dir: URL) -> [URL] {
        (try? FileManager.default.contentsOfDirectory(
            at: dir, includingPropertiesForKeys: [.isDirectoryKey], options: .skipsHiddenFiles)) ?? []
    }
    func isFolder(_ url: URL) -> Bool {
        (try? url.resourceValues(forKeys: [.isDirectoryKey]))?.isDirectory ?? false
    }
    var top: [URL] = []
    var deeper: [URL] = []
    for item in appDirectories.flatMap({ items(URL(fileURLWithPath: $0)) }) {
        if item.pathExtension.lowercased() == "app" {
            top.append(item)
        } else if isFolder(item) {
            deeper += items(item).filter { $0.pathExtension.lowercased() == "app" }
        }
    }
    return top + deeper
}

private func findApp(_ name: String) -> URL? {
    if name.hasPrefix("/") && name.hasSuffix(".app") {
        return FileManager.default.fileExists(atPath: name) ? URL(fileURLWithPath: name) : nil
    }
    if name.contains("."), let url = NSWorkspace.shared.urlForApplication(withBundleIdentifier: name) {
        return url
    }
    let wanted = name.lowercased().hasSuffix(".app") ? name.lowercased() : name.lowercased() + ".app"
    return installedApps().first { $0.lastPathComponent.lowercased() == wanted }
}

/// Is a window of `pid` on a screen, in the Dock not counted? The Finder's
/// desktop is no window.
private func showsWindow(_ pid: pid_t) -> Bool {
    asElements(copyAttr(appElement(pid), "AXWindows")).contains {
        asString(copyAttr($0, "AXRole")) == "AXWindow"
            && (copyAttr($0, "AXMinimized") as? NSNumber)?.boolValue != true
    }
}

/// Whether `pid` hangs, so that every request to it waits until it times out.
private func hangs(_ pid: pid_t) -> Bool {
    let app = appElement(pid)
    return whole { copyAttr(app, "AXRole") } == nil
}

/// Launch or activate an app by name, bundle id or absolute `.app` path. One
/// that is running without a window is opened as by a click in the Dock, so
/// that it makes one. One that hangs is told of and left alone: whoever opened
/// it would wait half a minute for a window.
/// Returns the app record once it is running (activation is reported by
/// AX notifications; the engine waits for it).
@_cdecl("od_ax_open_app")
public func od_ax_open_app(_ name: UnsafePointer<CChar>?, _ len: UnsafeMutablePointer<Int>?) -> UnsafeMutablePointer<UInt8>? {
    let name = odString(name)
    let lower = name.lowercased()
    let running = NSWorkspace.shared.runningApplications.first {
        $0.bundleIdentifier?.lowercased() == lower || $0.localizedName?.lowercased() == lower
            || ($0.bundleURL?.path == name)
    }
    if let running, running.bundleURL == nil || showsWindow(running.processIdentifier) {
        running.activate()
        var w = JSONWriter()
        w.beginObject()
        writeApp(&w, pid: running.processIdentifier, windowTitle: false)
        w.endObject()
        return odBuffer(w.out, len)
    }
    if let running, running.isFinishedLaunching, hangs(running.processIdentifier) {
        return odError("timeout", silent(running.localizedName ?? name), len)
    }
    guard let url = running?.bundleURL ?? findApp(name) else {
        return odError("not_found", "no application named \(name)", len)
    }
    let config = NSWorkspace.OpenConfiguration()
    config.activates = true
    let done = DispatchSemaphore(value: 0)
    let result = Locked<(pid_t, String?)>((0, nil))
    NSWorkspace.shared.openApplication(at: url, configuration: config) { app, error in
        result.with { $0 = (app?.processIdentifier ?? 0, error?.localizedDescription) }
        done.signal()
    }
    guard done.wait(timeout: .now() + 15) == .success else {
        return odError("timeout", "launching \(name) took longer than 15 s", len)
    }
    let (pid, error) = result.with { $0 }
    guard pid > 0 else { return odError("backend", error ?? "could not launch \(name)", len) }
    var w = JSONWriter()
    w.beginObject()
    writeApp(&w, pid: pid, windowTitle: false)
    w.endObject()
    return odBuffer(w.out, len)
}

/// Does the app at `url` open web pages?
private func isBrowser(_ app: URL) -> Bool {
    let types = Bundle(url: app)?.infoDictionary?["CFBundleURLTypes"] as? [[String: Any]] ?? []
    return types.contains { ($0["CFBundleURLSchemes"] as? [String])?.contains { $0.lowercased() == "https" } ?? false }
}

/// Open a web page: in the frontmost app if it is a browser, else in the
/// default one. Returns the browser's record once it has the page
/// (activation is reported by AX notifications; the engine waits for it).
@_cdecl("od_ax_open_url")
public func od_ax_open_url(_ url: UnsafePointer<CChar>?, _ len: UnsafeMutablePointer<Int>?) -> UnsafeMutablePointer<UInt8>? {
    guard let url = URL(string: odString(url)), let scheme = url.scheme?.lowercased(),
        scheme == "http" || scheme == "https", url.host != nil
    else { return odError("unsupported", "only web pages (http, https) are opened", len) }
    let front = appBundle(frontmostPid()).flatMap { $0.pathExtension == "app" && isBrowser($0) ? $0 : nil }
    guard let browser = front ?? NSWorkspace.shared.urlForApplication(toOpen: url) else {
        return odError("not_found", "no web browser is installed", len)
    }
    let config = NSWorkspace.OpenConfiguration()
    config.activates = true
    let done = DispatchSemaphore(value: 0)
    let result = Locked<(pid_t, String?)>((0, nil))
    NSWorkspace.shared.open([url], withApplicationAt: browser, configuration: config) { app, error in
        result.with { $0 = (app?.processIdentifier ?? 0, error?.localizedDescription) }
        done.signal()
    }
    guard done.wait(timeout: .now() + 15) == .success else {
        return odError("timeout", "opening the page took longer than 15 s", len)
    }
    let (pid, error) = result.with { $0 }
    guard pid > 0 else { return odError("backend", error ?? "could not open the page", len) }
    var w = JSONWriter()
    w.beginObject()
    writeApp(&w, pid: pid, windowTitle: false)
    w.endObject()
    return odBuffer(w.out, len)
}

/// The names of the open apps the user knows about (those in the Dock),
/// the frontmost first: `{"apps":["Notes",…]}`.
@_cdecl("od_ax_apps")
public func od_ax_apps(_ len: UnsafeMutablePointer<Int>?) -> UnsafeMutablePointer<UInt8>? {
    let windows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID)
        as? [[String: AnyObject]] ?? []
    var pids = windows.compactMap { ($0[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value }
    // Those with no window on screen. Without a main run loop this list may
    // be old, so each is looked up again below.
    pids += NSWorkspace.shared.runningApplications.map(\.processIdentifier)
    var seen: Set<pid_t> = [getpid()]
    var w = JSONWriter()
    w.beginObject()
    w.beginArray("apps")
    for pid in pids where seen.insert(pid).inserted {
        guard let app = NSRunningApplication(processIdentifier: pid), app.activationPolicy == .regular,
            !app.isTerminated, let name = app.localizedName
        else { continue }
        w.value(name)
    }
    w.endArray()
    w.endObject()
    return odBuffer(w.out, len)
}

/// The names of the installed apps, in alphabetical order:
/// `{"apps":["Calculator",…]}`.
@_cdecl("od_ax_installed")
public func od_ax_installed(_ len: UnsafeMutablePointer<Int>?) -> UnsafeMutablePointer<UInt8>? {
    // The Finder is no app of those folders, and always runs.
    let names = Set(installedApps().map { $0.deletingPathExtension().lastPathComponent } + ["Finder"])
    var w = JSONWriter()
    w.beginObject()
    w.beginArray("apps")
    for name in names.sorted(by: { $0.localizedStandardCompare($1) == .orderedAscending }) { w.value(name) }
    w.endArray()
    w.endObject()
    return odBuffer(w.out, len)
}

// MARK: - Secure fields (for screenshot masking)

/// An AX read: the value, or the error that kept it back.
enum AXRead<T> {
    case ok(T)
    case failed(AXError)
}

/// What the secure-field walk reads of one element.
struct SecureWalkItem<Node> {
    var role: String?
    var subrole: String?
    /// `.null` when its position or size could not be read.
    var frame: CGRect
    var children: [Node]
}

/// Walks one app's windows for the secure text fields that can show in a
/// region. A part it cannot see (an app that will not list its windows, an
/// element that cannot be read, a tree too large to finish, a secure field
/// that will not say where it is) makes it give up with nil: the caller
/// then masks the app's windows there whole, as a field could be anywhere
/// in them.
struct SecureWalk<Node: Hashable> {
    let region: CGRect
    /// The most elements it reads; an app with more is given up on.
    let cap: Int
    let read: (Node) -> AXRead<SecureWalkItem<Node>>
    /// The fields in a page, wherever in that they are, as its app tells. A part of a
    /// page may lie outside the region, and one in it show there. `nil`: the app does
    /// not tell, and the walk leaves out nothing of the page.
    let fieldsInPage: (Node) -> [Node]?

    func fields(in windows: AXRead<[Node]>) -> [CGRect]? {
        // Each with whether it is in a page that does not tell of its fields.
        var stack: [(node: Node, untold: Bool)]
        switch windows {
        case .ok(let w): stack = w.map { ($0, false) }
        // No windows to list, or no app any more.
        case .failed(.noValue), .failed(.attributeUnsupported), .failed(.invalidUIElement): return []
        case .failed: return nil
        }
        var seen = Set<Node>()
        var rects: [CGRect] = []
        while let (el, inUntold) = stack.popLast() {
            // An AX tree can loop back on itself: each element once.
            guard seen.insert(el).inserted else { continue }
            if seen.count > cap { return nil }
            let item: SecureWalkItem<Node>
            switch read(el) {
            case .ok(let v): item = v
            // Gone since its parent listed it.
            case .failed(.invalidUIElement): continue
            case .failed: return nil
            }
            let f = item.frame
            let outside = !f.isNull && f.width > 0 && f.height > 0 && !f.intersects(region)
            if outside, !inUntold { continue }
            if item.role == "AXSecureTextField" || item.subrole == "AXSecureTextField" {
                guard !f.isNull else { return nil }
                if !outside { rects.append(f) }
                continue
            }
            var untold = inUntold
            if item.role == "AXWebArea" {
                let fields = fieldsInPage(el)
                untold = fields == nil
                stack += (fields ?? []).map { ($0, false) }
            }
            stack += item.children.map { ($0, untold) }
        }
        return rects
    }
}

/// The most elements one app's secure-field walk reads.
private let secureWalkCap = 6000

/// The window server draws the cursor and the menu bar's backdrop. It
/// serves no accessibility (every read fails), and shows no text field.
private func isWindowServer(_ pid: pid_t) -> Bool {
    var buf = [UInt8](repeating: 0, count: 4096)
    let n = proc_pidpath(pid, &buf, UInt32(buf.count))
    guard n > 0 else { return false }
    // The bytes written, up to the NUL that ends them.
    let bytes = buf.prefix(Int(n)).prefix { $0 != 0 }
    let path = String(decoding: bytes, as: UTF8.self)
    return path.hasPrefix("/System/Library/PrivateFrameworks/SkyLight.framework/")
        && path.hasSuffix("/WindowServer")
}

private func windowList(_ app: AXUIElement) -> AXRead<[AXUIElement]> {
    var v: CFTypeRef?
    let err = AXUIElementCopyAttributeValue(app, "AXWindows" as CFString, &v)
    guard err == .success else { return .failed(err) }
    return .ok(asElements(v as AnyObject?))
}

private func secureWalkRead(_ el: AXUIElement) -> AXRead<SecureWalkItem<AXUIElement>> {
    let (v, err) = copyMany(el, ["AXRole", "AXSubrole", "AXPosition", "AXSize", "AXChildren"])
    guard err == .success else { return .failed(err) }
    var frame = CGRect.null
    if let p = asPoint(v[2]), let s = asSize(v[3]) { frame = CGRect(origin: p, size: s) }
    return .ok(SecureWalkItem(role: asString(v[0]), subrole: asString(v[1]), frame: frame, children: asElements(v[4])))
}

/// The text fields in `page`, those for passwords among them, and the pages in it, which
/// may hold more. `nil`: its app does not tell.
private func fields(in page: AXUIElement) -> [AXUIElement]? {
    let about: [String: Any] = [
        "AXSearchKey": ["AXTextFieldSearchKey", "AXFrameSearchKey"], "AXDirection": "AXDirectionNext",
        "AXResultsLimit": 1000,
    ]
    var found: CFTypeRef?
    let err = AXUIElementCopyParameterizedAttributeValue(
        page, "AXUIElementsForSearchPredicate" as CFString, about as CFDictionary, &found)
    switch err {
    case .success: return asElements(found)
    case .noValue: return []
    default: return nil
    }
}

func boundsOf(_ info: [String: AnyObject]) -> CGRect? {
    (info[kCGWindowBounds as String] as? NSDictionary).flatMap { CGRect(dictionaryRepresentation: $0 as CFDictionary) }
}

/// Writes up to `capacity` rects (x, y, w, h in global points) to mask in
/// a capture of the region, and returns how many there are (may exceed
/// `capacity`), or -1: each secure text field that can show there, and
/// the windows there of any app whose secure fields cannot all be found.
///
/// With `windowId` 0 that means every other process's on-screen window that
/// intersects the region. A window-only capture (`windowId` set) shows that
/// window alone, so only its app is walked; if the window is gone, -1, so
/// the caller captures nothing rather than something unmasked.
@_cdecl("od_ax_secure_rects")
public func od_ax_secure_rects(
    _ x: Double, _ y: Double, _ width: Double, _ height: Double, _ windowId: UInt32,
    _ out: UnsafeMutablePointer<Double>?, _ capacity: Int32
) -> Int32 {
    guard AXIsProcessTrusted() else { return -1 }
    let region = CGRect(x: x, y: y, width: width, height: height)
    // Each app that can show in the capture, with its windows there.
    var apps: [pid_t: [CGRect]] = [:]
    if windowId != 0 {
        // Off-screen windows too: a window-only capture can show them.
        guard let info = (CGWindowListCopyWindowInfo(.optionIncludingWindow, CGWindowID(windowId))
                as? [[String: AnyObject]])?.first,
            let pid = (info[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value
        else { return -1 }
        if pid != getpid() { apps[pid, default: []].append(boundsOf(info) ?? region) }
    } else {
        guard let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID)
                as? [[String: AnyObject]]
        else { return -1 }
        for info in list {
            guard let pid = (info[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value, pid != getpid(),
                let bounds = boundsOf(info), bounds.intersects(region)
            else { continue }
            apps[pid, default: []].append(bounds)
        }
    }
    let walk = SecureWalk<AXUIElement>(
        region: region, cap: secureWalkCap, read: secureWalkRead, fieldsInPage: fields)
    var rects: [CGRect] = []
    for (pid, windows) in apps where !isWindowServer(pid) {
        if isChromium(pid) {
            // Or a field is told to be where it was before its page moved.
            let known = shownPages.with { $0[pid]?.middles } ?? []
            askPages(of: pid, at: known + windows.map { CGPoint(x: $0.midX, y: $0.midY) })
        }
        if let found = walk.fields(in: windowList(appElement(pid))) {
            rects += found
        } else {
            rects += windows.map { $0.intersection(region) }.filter { !$0.isNull && !$0.isEmpty }
        }
    }
    if let out {
        for (i, r) in rects.prefix(Int(max(capacity, 0))).enumerated() {
            out[i * 4] = r.minX
            out[i * 4 + 1] = r.minY
            out[i * 4 + 2] = r.width
            out[i * 4 + 3] = r.height
        }
    }
    return Int32(rects.count)
}

/// Test hook: the secure-field walk over made-up trees, element by
/// element as AX would answer. Returns bits, each set when the walk did
/// the right thing: 1 an app that cannot list its windows is given up on;
/// 2 one with none to list has no fields; 4 a tree that loops is walked
/// once and its field found; 8 a tree past the cap is given up on, while
/// 16 one of exactly the cap is walked through; 32 a secure field with no
/// frame gives the app up; 64 an element that cannot be read does, while
/// 128 one that vanished is passed over; 256 only fields in the region are
/// reported, 512 also those in a page in a part that lies outside it, and 1024
/// where the page does not tell of its fields.
@_cdecl("od_test_secure_walk")
public func od_test_secure_walk() -> Int32 {
    let region = CGRect(x: 0, y: 0, width: 100, height: 100)
    let inside = CGRect(x: 10, y: 10, width: 20, height: 10)
    func item(_ role: String, _ frame: CGRect = .null, _ children: [Int] = []) -> AXRead<SecureWalkItem<Int>> {
        .ok(SecureWalkItem(role: role, subrole: nil, frame: frame, children: children))
    }
    func walk(_ tree: [Int: AXRead<SecureWalkItem<Int>>], cap: Int = 50) -> SecureWalk<Int> {
        SecureWalk(
            region: region, cap: cap, read: { tree[$0] ?? .failed(.invalidUIElement) },
            // A page tells of every field in it, also of those elsewhere.
            fieldsInPage: { page in page == 2 ? [4, 5] : nil })
    }
    let field = item("AXSecureTextField", inside)
    var bits: Int32 = 0
    if walk([:]).fields(in: .failed(.cannotComplete)) == nil { bits |= 1 }
    if walk([:]).fields(in: .failed(.noValue)) == [] { bits |= 2 }
    let loop = [1: item("AXWindow", region, [2]), 2: item("AXGroup", region, [1, 3]), 3: field]
    if walk(loop, cap: 3).fields(in: .ok([1])) == [inside] { bits |= 4 }
    // A window holding a field and then a crowd, which is walked first.
    func crowd(_ n: Int) -> [Int: AXRead<SecureWalkItem<Int>>] {
        var t = [1: item("AXWindow", region, [2] + Array(3..<(3 + n))), 2: field]
        for i in 3..<(3 + n) { t[i] = item("AXStaticText", inside) }
        return t
    }
    if walk(crowd(48), cap: 49).fields(in: .ok([1])) == nil { bits |= 8 }
    if walk(crowd(48), cap: 50).fields(in: .ok([1])) == [inside] { bits |= 16 }
    let blind = [1: item("AXWindow", region, [2]), 2: item("AXSecureTextField")]
    if walk(blind).fields(in: .ok([1])) == nil { bits |= 32 }
    let stuck: [Int: AXRead<SecureWalkItem<Int>>] = [1: item("AXWindow", region, [2, 3]), 2: field, 3: .failed(.cannotComplete)]
    if walk(stuck).fields(in: .ok([1])) == nil { bits |= 64 }
    let gone = [1: item("AXWindow", region, [2, 4]), 2: field]
    if walk(gone).fields(in: .ok([1])) == [inside] { bits |= 128 }
    let far = [1: item("AXWindow", region, [2, 3]), 2: field, 3: item("AXSecureTextField", CGRect(x: 500, y: 0, width: 20, height: 10))]
    if walk(far).fields(in: .ok([1])) == [inside] { bits |= 256 }
    let below = CGRect(x: 0, y: 500, width: 100, height: 100)
    let page = [
        1: item("AXWindow", region, [2]), 2: item("AXWebArea", region, [3]), 3: item("AXGroup", below, [4, 5]),
        4: field, 5: item("AXSecureTextField", below),
    ]
    if walk(page).fields(in: .ok([1])) == [inside] { bits |= 512 }
    let silent = [
        1: item("AXWindow", region, [6]), 6: item("AXWebArea", region, [3]), 3: item("AXGroup", below, [4, 5]),
        4: field, 5: item("AXSecureTextField", below),
    ]
    if walk(silent).fields(in: .ok([1])) == [inside] { bits |= 1024 }
    return bits
}

/// Test hook: what is looked for in parts of a page that are out of view, in
/// made-up pages. Returns bits, each set when it did the right thing: 1 what
/// shows in a part that does not is found, with its place in the walk; 2 so is
/// what is further down in there, but nothing without a size; 4 it looks nearest
/// to the top of the tree first, and there in what comes last; 8 it stops after so
/// many; 16 what was found late is put where it belongs; 32 a line at the edge, as
/// Chromium has them, shows nothing.
@_cdecl("od_test_out_of_view")
public func od_test_out_of_view() -> Int32 {
    let view = CGRect(x: 0, y: 0, width: 100, height: 100)
    let (shows, above) = (CGRect(x: 0, y: 10, width: 50, height: 20), CGRect(x: 0, y: -500, width: 100, height: 100))
    func pages(_ tree: [Int: (CGRect, [Int])], reads: Int = 50) -> OutOfView<Int> {
        OutOfView(reads: reads) { tree[$0].map { (frame: $0.0, inside: $0.1) } }
    }
    func part(_ inside: [Int], depth: Int = 3, rank: Int = 0) -> OutOfView<Int>.Part {
        .init(inside: inside, depth: depth, clip: view, parent: 7, rank: rank, window: 0)
    }
    var bits: Int32 = 0
    var body = pages([1: (above, []), 2: (shows, [3]), 3: (shows, [])])
    body.add(part([1, 2], rank: 4))
    if let (at, found) = body.next(), found == [2], at.parent == 7, at.rank == 4, at.depth == 3, body.next() == nil {
        bits |= 1
    }
    var deep = pages([1: (above, [2, 4]), 2: (.zero, [3]), 3: (shows, []), 4: (.zero, [])])
    deep.add(part([1]))
    if let (at, found) = deep.next(), found == [3], at.depth == 5, at.parent == 7, deep.next() == nil { bits |= 2 }
    // A chat button in the page's end, and a long text before that.
    var long = pages([1: (shows, []), 2: (shows, []), 3: (shows, [])])
    long.add(part([1], depth: 5))
    long.add(part([2], depth: 4))
    long.add(part([3], depth: 4))
    if long.next()?.shows == [3], long.next()?.shows == [2], long.next()?.shows == [1] { bits |= 4 }
    var far = pages(Dictionary(uniqueKeysWithValues: (1...60).map { ($0, ($0 == 60 ? shows : above, [])) }))
    far.add(part(Array(1...60)))
    if far.next() == nil, far.reads == 0 { bits |= 8 }
    // 0 [1 [2], 3, 4 in the place between], and another window.
    if inOrder([nil, 0, 1, 0, 0, nil, 4], [0, 0, 0, 2, 1, 1, 0]) == [0, 1, 2, 4, 6, 3, 5] { bits |= 16 }
    let (edge, dot) = (CGRect(x: 0, y: 99, width: 50, height: 1), CGRect(x: 0, y: 50, width: 1, height: 1))
    var lines = pages([1: (edge, [2, 3]), 2: (edge, []), 3: (dot, [])])
    lines.add(part([1]))
    if let (at, found) = lines.next(), found == [3], at.depth == 4, lines.next() == nil { bits |= 32 }
    return bits
}

// MARK: - Notifications

/// Callback into Rust: (context, pid, notification name, element identity).
public typealias ODAXCallback = @convention(c) (UnsafeMutableRawPointer?, Int32, UnsafePointer<CChar>?, UInt64) -> Void

private final class AXWatch: @unchecked Sendable {
    let pid: pid_t
    let app: AXUIElement
    let observer: AXObserver
    let callback: ODAXCallback
    let context: UnsafeMutableRawPointer?
    private let stopped = Locked(false)

    init(pid: pid_t, app: AXUIElement, observer: AXObserver, callback: @escaping ODAXCallback, context: UnsafeMutableRawPointer?) {
        self.pid = pid
        self.app = app
        self.observer = observer
        self.callback = callback
        self.context = context
    }

    private var source: CFRunLoopSource { AXObserverGetRunLoopSource(observer) }
    var isHeard: Bool { CFRunLoopContainsSource(axThread.runLoop, source, .defaultMode) }

    /// Hear what the app tells from here on, and has told since it was asked
    /// to: that waits in the observer's port.
    ///
    /// A browser's pages are in processes of their own. What those are to
    /// tell macOS notes on the main queue, one notification at a time, and
    /// reads when it is told of such a process: here, on the observer thread,
    /// with no lock. Read while it grows, that list ends in a crash. So it is
    /// complete before anything is heard.
    func begin() {
        if mainLoopRuns.with({ $0 }) {
            DispatchQueue.main.async { self.listen() }
        } else {
            listen()
        }
    }

    private func listen() {
        // The main queue may get to this only after the watch was stopped.
        stopped.with { stopped in
            guard !stopped else { return }
            // Adding a source is thread-safe; wake the loop so it is picked up.
            CFRunLoopAddSource(axThread.runLoop, source, .defaultMode)
            CFRunLoopWakeUp(axThread.runLoop)
        }
    }

    /// On the observer thread, so no callback for this watch is running (but
    /// the caller's own) or can start once this returns.
    func stop() {
        stopped.with { $0 = true }
        for n in watchedNotifications {
            AXObserverRemoveNotification(observer, app, n as CFString)
        }
        CFRunLoopRemoveSource(axThread.runLoop, source, .defaultMode)
    }
}

/// A thread that runs a CFRunLoop forever, for observers and taps.
final class RunLoopThread: @unchecked Sendable {
    let runLoop: CFRunLoop
    let thread: Thread

    init(name: String) {
        let ready = DispatchSemaphore(value: 0)
        let loop = Locked<CFRunLoop?>(nil)
        thread = Thread {
            loop.with { $0 = CFRunLoopGetCurrent() }
            // A port keeps the run loop alive with no other sources.
            RunLoop.current.add(Port(), forMode: .default)
            ready.signal()
            while true { RunLoop.current.run() }
        }
        thread.name = name
        thread.qualityOfService = .userInteractive
        thread.start()
        ready.wait()
        runLoop = loop.with { $0! }
    }

    /// Run `body` on this thread and wait for it (inline if already here).
    func sync(_ body: @escaping @Sendable () -> Void) {
        if Thread.current == thread {
            body()
            return
        }
        let done = DispatchSemaphore(value: 0)
        CFRunLoopPerformBlock(runLoop, CFRunLoopMode.defaultMode.rawValue) {
            body()
            done.signal()
        }
        CFRunLoopWakeUp(runLoop)
        done.wait()
    }
}

private let axThread = RunLoopThread(name: "deskmage.ax-observers")
private let watches = Locked<(next: UInt64, table: [UInt64: AXWatch])>((1, [:]))

private let watchedNotifications = [
    "AXValueChanged", "AXUIElementDestroyed", "AXFocusedUIElementChanged",
    "AXFocusedWindowChanged", "AXMainWindowChanged", "AXWindowCreated", "AXWindowMoved",
    "AXWindowResized", "AXWindowMiniaturized", "AXTitleChanged", "AXLayoutChanged", "AXCreated",
    "AXMoved", "AXResized", "AXSelectedChildrenChanged", "AXSelectedTextChanged",
    "AXSelectedRowsChanged", "AXRowCountChanged", "AXMenuOpened", "AXMenuClosed",
    "AXApplicationActivated", "AXApplicationDeactivated", "AXApplicationHidden",
    "AXApplicationShown", "AXLoadComplete", "AXLayoutComplete",
]

private let observerCallback: AXObserverCallback = { _, element, notification, refcon in
    guard let refcon else { return }
    let watch = Unmanaged<AXWatch>.fromOpaque(refcon).takeUnretainedValue()
    let identity = UInt64(CFHash(element))
    // The callback may stop this very watch (inline, on this thread): the
    // watch and its observer stay alive until the callback has returned.
    withExtendedLifetime(watch) {
        (notification as String).withCString { watch.callback(watch.context, watch.pid, $0, identity) }
    }
}

/// Start delivering `pid`'s AX notifications to `callback` on the observer
/// thread. Returns a watch id (0 on failure).
@_cdecl("od_ax_watch")
public func od_ax_watch(_ pid: Int32, _ callback: ODAXCallback?, _ context: UnsafeMutableRawPointer?) -> UInt64 {
    guard let callback, AXIsProcessTrusted() else { return 0 }
    var observer: AXObserver?
    guard AXObserverCreate(pid, observerCallback, &observer) == .success, let observer else { return 0 }
    let app = appElement(pid)
    let watch = AXWatch(pid: pid, app: app, observer: observer, callback: callback, context: context)
    let refcon = Unmanaged.passUnretained(watch).toOpaque()
    var registered = 0
    for n in watchedNotifications where AXObserverAddNotification(observer, app, n as CFString, refcon) == .success {
        registered += 1
    }
    guard registered > 0 else { return 0 }
    let id = watches.with { w -> UInt64 in
        let id = w.next
        w.next += 1
        w.table[id] = watch
        return id
    }
    watch.begin()
    return id
}

/// Stop a watch. When this returns, its callback will not be called again,
/// so the caller may give its context up. Called from that callback (on
/// the observer thread), it stops the watch at once and the callback
/// finishes; the caller keeps the context alive until it has returned.
@_cdecl("od_ax_unwatch")
public func od_ax_unwatch(_ id: UInt64) {
    guard let watch = watches.with({ $0.table.removeValue(forKey: id) }) else { return }
    axThread.sync { watch.stop() }
}

/// For the tests of when a watch hears anything; no app is asked. A bit for
/// each rule that holds: 1 not before the main queue has got to it; 2 at once
/// where nothing serves that queue; 4 not once it is stopped; 8 nor when the
/// main queue gets to it after that.
@_cdecl("od_test_watch")
public func od_test_watch() -> Int32 {
    var observer: AXObserver?
    guard AXObserverCreate(getpid(), observerCallback, &observer) == .success, let observer else { return 0 }
    let watch = AXWatch(pid: getpid(), app: appElement(getpid()), observer: observer, callback: { _, _, _, _ in }, context: nil)
    var bits: Int32 = 0
    let ran = mainLoopRuns.with { runs in
        defer { runs = true }
        return runs
    }
    watch.begin()
    if !watch.isHeard { bits |= 1 }
    mainLoopRuns.with { $0 = false }
    watch.begin()
    if watch.isHeard { bits |= 2 }
    axThread.sync { watch.stop() }
    if !watch.isHeard { bits |= 4 }
    watch.begin()
    if !watch.isHeard { bits |= 8 }
    mainLoopRuns.with { $0 = ran }
    return bits
}

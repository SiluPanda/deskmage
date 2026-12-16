// opendive Swift bridge — accessibility (AXUIElement).
//
// * Snapshots: a depth-first walk of an app's windows, one IPC round trip
//   per element (AXUIElementCopyMultipleAttributeValues), pruned to what is
//   visible inside its window and scroll areas.
// * Handles: every element handed to Rust is a handle into a table here;
//   a handle is only meaningful to this process and is retired two
//   snapshots later.
// * Privacy: the value of a secure text field is never requested, so it
//   never enters opendive's process.
// * Notifications: AXObservers on a dedicated run-loop thread call back
//   into Rust, which turns them into token invalidations.

import AppKit
import ApplicationServices

// MARK: - Limits

let maxLabelChars = 512
let maxValueChars = 2000

// MARK: - Handle table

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

/// Start a new snapshot epoch for `pid` and retire handles older than the
/// previous one.
private func beginEpoch(pid: pid_t) -> UInt64 {
    handleTable.with { s in
        let e = (s.epochs[pid] ?? 0) + 1
        s.epochs[pid] = e
        s.entries = s.entries.filter { $0.value.pid != pid || $0.value.epoch + 1 >= e }
        return e
    }
}

private func currentEpoch(pid: pid_t) -> UInt64 {
    handleTable.with { $0.epochs[pid] ?? 0 }
}

// MARK: - Attribute access

private let setupOnce: Void = {
    // Bound every AX request: an app that stops answering must not stall
    // the engine for the default six seconds.
    AXUIElementSetMessagingTimeout(AXUIElementCreateSystemWide(), 1.0)
}()

private func isAXError(_ v: AnyObject) -> Bool {
    CFGetTypeID(v) == AXValueGetTypeID()
        && AXValueGetType(unsafeDowncast(v, to: AXValue.self)) == .axError
}

private func copyAttr(_ el: AXUIElement, _ name: String) -> AnyObject? {
    var v: CFTypeRef?
    guard AXUIElementCopyAttributeValue(el, name as CFString, &v) == .success, let v else {
        return nil
    }
    let o = v as AnyObject
    return isAXError(o) ? nil : o
}

private func copyMany(_ el: AXUIElement, _ names: [String]) -> ([AnyObject?], AXError) {
    var values: CFArray?
    let err = AXUIElementCopyMultipleAttributeValues(
        el, names as CFArray, AXCopyMultipleAttributeOptions(rawValue: 0), &values)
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

private func clip(_ s: String, _ n: Int) -> String {
    s.count <= n ? s : String(s.prefix(n))
}

private func nonEmpty(_ s: String?) -> String? {
    guard let s else { return nil }
    return s.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : s
}

// MARK: - Element info

private let batchAttrs = [
    "AXRole", "AXSubrole", "AXTitle", "AXDescription", "AXPosition", "AXSize",
    "AXEnabled", "AXFocused", "AXHelp", "AXPlaceholderValue", "AXChildren",
]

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
]

/// Roles that, without a label of their own, take the text of their first
/// static-text descendant (table rows and cells, icon buttons).
private let inheritsTextLabel: Set<String> = [
    "AXRow", "AXCell", "AXButton", "AXRadioButton", "AXMenuButton", "AXLink",
]

/// The first static-text label below `el`, depth-first — the same rule the
/// snapshot applies, so live reads and snapshots agree.
private func descendantText(_ el: AXUIElement) -> String? {
    var stack: [(AXUIElement, Int)] = asElements(copyAttr(el, "AXChildren")).reversed().map { ($0, 1) }
    var visited = 0
    while let (e, depth) = stack.popLast(), visited < 64 {
        visited += 1
        let (v, err) = copyMany(e, ["AXRole", "AXValue", "AXTitle", "AXChildren"])
        guard err == .success else { continue }
        if asString(v[0]) == "AXStaticText",
            let t = nonEmpty(asString(v[1])) ?? nonEmpty(asString(v[2]))
        {
            return clip(t, maxLabelChars)
        }
        if depth < 6 {
            stack.append(contentsOf: asElements(v[3]).reversed().map { ($0, depth + 1) })
        }
    }
    return nil
}

private struct Info {
    var role = "AXUnknown"
    var subrole: String?
    var label = ""
    var value: String?
    var frame = CGRect.zero
    var enabled = true
    var focused = false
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
    // Secure fields: never ask for the value.
    if !i.secure, valueRoles.contains(i.role), let raw = asString(copyAttr(el, "AXValue")) {
        i.value = clip(raw, maxValueChars)
    }
    var label = nonEmpty(asString(v[2])) ?? nonEmpty(asString(v[3]))
    if label == nil, i.role == "AXStaticText" { label = nonEmpty(i.value) }
    if label == nil, titledControls.contains(i.role),
        let t = asElement(copyAttr(el, "AXTitleUIElement"))
    {
        label = nonEmpty(asString(copyAttr(t, "AXValue"))) ?? nonEmpty(asString(copyAttr(t, "AXTitle")))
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

private func frontmostPid() -> pid_t {
    _ = setupOnce
    if let app = asElement(copyAttr(AXUIElementCreateSystemWide(), "AXFocusedApplication")) {
        var pid: pid_t = 0
        if AXUIElementGetPid(app, &pid) == .success, pid > 0 { return pid }
    }
    return NSWorkspace.shared.frontmostApplication?.processIdentifier ?? 0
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
    var buf = [CChar](repeating: 0, count: 4096)
    guard proc_pidpath(pid, &buf, UInt32(buf.count)) > 0 else { return ("pid \(pid)", nil) }
    let path = String(decoding: buf.prefix(while: { $0 != 0 }).map { UInt8(bitPattern: $0) }, as: UTF8.self)
    let exe = URL(fileURLWithPath: path)
    var dir = exe.deletingLastPathComponent()
    while dir.path != "/" && dir.pathExtension != "app" {
        dir = dir.deletingLastPathComponent()
    }
    if dir.pathExtension == "app", let bundle = Bundle(url: dir) {
        let info = bundle.infoDictionary ?? [:]
        let name = (info["CFBundleDisplayName"] as? String) ?? (info["CFBundleName"] as? String)
            ?? dir.deletingPathExtension().lastPathComponent
        return (name, bundle.bundleIdentifier)
    }
    return (exe.lastPathComponent, nil)
}

private func writeApp(_ w: inout JSONWriter, pid: pid_t, windowTitle: Bool) {
    let id = appIdentity(pid)
    w.beginObject("app")
    w.field("pid", Int64(pid))
    w.field("name", id.name)
    w.field("bundle_id", id.bundleId)
    if windowTitle {
        let app = appElement(pid)
        let win = asElement(copyAttr(app, "AXFocusedWindow")) ?? asElement(copyAttr(app, "AXMainWindow"))
        w.field("window_title", win.flatMap { asString(copyAttr($0, "AXTitle")) })
    }
    w.endObject()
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
    var w = JSONWriter()
    w.beginObject()
    writeApp(&w, pid: pid, windowTitle: true)
    w.endObject()
    return odBuffer(w.out, len)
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
    var windowsRef: CFTypeRef?
    let windowsErr = AXUIElementCopyAttributeValue(app, "AXWindows" as CFString, &windowsRef)
    if windowsErr != .success && windowsErr != .noValue && windowsErr != .attributeUnsupported {
        return odError(axErrorCode(windowsErr), "reading windows of pid \(pid): AXError \(windowsErr.rawValue)", len)
    }
    let windows = asElements(windowsRef as AnyObject?)
    let epoch = beginEpoch(pid: pid)
    let screens = screensUnion()
    let depthLimit = maxDepth > 0 ? Int(maxDepth) : 64
    let limit = maxElements > 0 ? Int(maxElements) : 5000

    struct Pending {
        let element: AXUIElement
        let parent: Int?
        let depth: Int
        let clip: CGRect
    }
    var stack = windows.reversed().map { Pending(element: $0, parent: nil, depth: 0, clip: screens) }
    var w = JSONWriter()
    w.beginObject()
    writeApp(&w, pid: pid, windowTitle: true)
    w.beginArray("elements")
    var count = 0
    var depths: [Int] = []
    var labels: [String] = []
    var roles: [String] = []
    var truncated = false
    // Elements whose label is filled in from their first text descendant.
    var unlabeled: [Int] = []
    var records: [(UInt64, AXUIElement, Info, Int?)] = []
    while let item = stack.popLast() {
        if count >= limit {
            truncated = true
            break
        }
        guard let info = readInfo(item.element).0 else { continue }
        let visible = info.frame.width <= 0 || info.frame.height <= 0 || info.frame.intersects(item.clip)
        if visibleOnly && !visible { continue }
        let index = count
        count += 1
        let handle = register(item.element, pid: pid, epoch: epoch)
        records.append((handle, item.element, info, item.parent))
        depths.append(item.depth)
        labels.append(info.label)
        roles.append(info.role)
        if info.label.isEmpty, inheritsTextLabel.contains(info.role) {
            unlabeled.append(index)
        }
        guard item.depth < depthLimit else { continue }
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
        for k in kids.reversed() {
            stack.append(Pending(element: k, parent: index, depth: item.depth + 1, clip: childClip))
        }
    }
    // Rows, cells and icon buttons without their own label take the text
    // of their first static-text descendant (DFS order: descendants follow).
    for i in unlabeled {
        var j = i + 1
        while j < count && depths[j] > depths[i] {
            if roles[j] == "AXStaticText", !labels[j].isEmpty {
                labels[i] = labels[j]
                break
            }
            j += 1
        }
    }
    for (i, r) in records.enumerated() {
        var info = r.2
        info.label = labels[i]
        writeElement(&w, handle: r.0, element: r.1, info: info, parent: r.3)
        w.endObject()
    }
    w.endArray()
    w.field("truncated", truncated)
    w.endObject()
    return odBuffer(w.out, len)
}

// MARK: - Live reads

private func writeLive(
    _ w: inout JSONWriter, handle: UInt64, element: AXUIElement, info: Info, pid: pid_t
) {
    var info = info
    if info.label.isEmpty, inheritsTextLabel.contains(info.role), let t = descendantText(element) {
        info.label = t
    }
    writeElement(&w, handle: handle, element: element, info: info, parent: nil)
    var parentLabel: String?
    if let parent = asElement(copyAttr(element, "AXParent")) {
        parentLabel = nonEmpty(asString(copyAttr(parent, "AXTitle")))
            ?? nonEmpty(asString(copyAttr(parent, "AXDescription")))
    }
    w.field("parent_label", parentLabel)
    writeApp(&w, pid: pid, windowTitle: false)
    w.endObject()
}

@_cdecl("od_ax_read")
public func od_ax_read(_ handle: UInt64, _ len: UnsafeMutablePointer<Int>?) -> UnsafeMutablePointer<UInt8>? {
    guard let entry = lookup(handle) else { return odError("gone", "unknown handle \(handle)", len) }
    let (info, err) = readInfo(entry.element)
    guard let info else {
        return odError(axErrorCode(err), "reading element: AXError \(err.rawValue)", len)
    }
    var w = JSONWriter()
    writeLive(&w, handle: handle, element: entry.element, info: info, pid: entry.pid)
    return odBuffer(w.out, len)
}

private func liveRecord(_ el: AXUIElement, _ len: UnsafeMutablePointer<Int>?) -> UnsafeMutablePointer<UInt8>? {
    var pid: pid_t = 0
    guard AXUIElementGetPid(el, &pid) == .success else { return odError("gone", "element has no process", len) }
    let (info, err) = readInfo(el)
    guard let info else { return odError(axErrorCode(err), "reading element: AXError \(err.rawValue)", len) }
    let handle = register(el, pid: pid, epoch: currentEpoch(pid: pid))
    var w = JSONWriter()
    writeLive(&w, handle: handle, element: el, info: info, pid: pid)
    return odBuffer(w.out, len)
}

/// The focused element of `pid` (`pid <= 0`: of the focused application).
/// Returns the JSON `null` when nothing is focused.
@_cdecl("od_ax_focused")
public func od_ax_focused(_ pid: Int32, _ len: UnsafeMutablePointer<Int>?) -> UnsafeMutablePointer<UInt8>? {
    _ = setupOnce
    let root = pid > 0 ? appElement(pid) : AXUIElementCreateSystemWide()
    guard let el = asElement(copyAttr(root, "AXFocusedUIElement")) else { return odBuffer("null", len) }
    return liveRecord(el, len)
}

@_cdecl("od_ax_hit_test")
public func od_ax_hit_test(_ x: Double, _ y: Double, _ len: UnsafeMutablePointer<Int>?) -> UnsafeMutablePointer<UInt8>? {
    _ = setupOnce
    var el: AXUIElement?
    let err = AXUIElementCopyElementAtPosition(AXUIElementCreateSystemWide(), Float(x), Float(y), &el)
    guard err == .success, let el else {
        return err == .noValue ? odBuffer("null", len) : odError(axErrorCode(err), "hit test: AXError \(err.rawValue)", len)
    }
    return liveRecord(el, len)
}

// MARK: - Actions

/// How long a press waits for the app's reply (see `.press` below).
private let pressReplyWait: Float = 0.010

/// `od_ax_perform` result: the press was delivered; the app had not
/// replied within `pressReplyWait`.
private let pressDelivered: Int32 = 1

/// Operation codes for `od_ax_perform`.
private enum Op: Int32 {
    case press = 0, focus = 1, setValue = 2, insertText = 3, scrollBy = 4, raise = 5
}

/// Returns 0 on success, 1 when a press was delivered but not yet
/// acknowledged, an AXError raw value, or -1 for an unknown handle.
@_cdecl("od_ax_perform")
public func od_ax_perform(
    _ handle: UInt64, _ op: Int32, _ text: UnsafePointer<CChar>?, _ dx: Int32, _ dy: Int32
) -> Int32 {
    guard let entry = lookup(handle) else { return -1 }
    let el = entry.element
    switch Op(rawValue: op) {
    case .press:
        // AppKit acts on AXPress at once but holds the reply while it
        // flashes the button (~100 ms), and a press that opens a menu does
        // not reply until the menu closes. Wait briefly: a reply carries any
        // real error; a timeout means the request was delivered and the app
        // is handling it, exactly as a hardware click would be.
        AXUIElementSetMessagingTimeout(el, pressReplyWait)
        let err = AXUIElementPerformAction(el, "AXPress" as CFString)
        AXUIElementSetMessagingTimeout(el, 0)  // back to the global timeout
        return err == .cannotComplete ? pressDelivered : err.rawValue
    case .focus:
        return AXUIElementSetAttributeValue(el, "AXFocused" as CFString, kCFBooleanTrue).rawValue
    case .setValue:
        return AXUIElementSetAttributeValue(el, "AXValue" as CFString, odString(text) as CFString).rawValue
    case .insertText:
        return AXUIElementSetAttributeValue(el, "AXSelectedText" as CFString, odString(text) as CFString).rawValue
    case .scrollBy:
        guard let p = asPoint(copyAttr(el, "AXPosition")), let s = asSize(copyAttr(el, "AXSize")) else {
            return AXError.cannotComplete.rawValue
        }
        // A scroll-wheel event addressed to the app at the element's center:
        // no pointer movement, no activation.
        return postScroll(x: p.x + s.width / 2, y: p.y + s.height / 2, dx: dx, dy: dy, pid: entry.pid) == 0 ? 0 : AXError.failure.rawValue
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
]

private func findApp(_ name: String) -> URL? {
    if name.hasPrefix("/") && name.hasSuffix(".app") {
        return FileManager.default.fileExists(atPath: name) ? URL(fileURLWithPath: name) : nil
    }
    if name.contains("."), let url = NSWorkspace.shared.urlForApplication(withBundleIdentifier: name) {
        return url
    }
    let wanted = name.lowercased().hasSuffix(".app") ? name.lowercased() : name.lowercased() + ".app"
    for dir in appDirectories {
        guard let items = try? FileManager.default.contentsOfDirectory(atPath: dir) else { continue }
        if let hit = items.first(where: { $0.lowercased() == wanted }) {
            return URL(fileURLWithPath: dir).appendingPathComponent(hit)
        }
    }
    return nil
}

/// Launch or activate an app by name, bundle id or absolute `.app` path.
/// Returns the app record once it is running (activation is reported by
/// AX notifications; the engine waits for it).
@_cdecl("od_ax_open_app")
public func od_ax_open_app(_ name: UnsafePointer<CChar>?, _ len: UnsafeMutablePointer<Int>?) -> UnsafeMutablePointer<UInt8>? {
    let name = odString(name)
    let lower = name.lowercased()
    if let running = NSWorkspace.shared.runningApplications.first(where: {
        $0.bundleIdentifier?.lowercased() == lower || $0.localizedName?.lowercased() == lower
            || ($0.bundleURL?.path == name)
    }) {
        running.activate()
        var w = JSONWriter()
        w.beginObject()
        writeApp(&w, pid: running.processIdentifier, windowTitle: false)
        w.endObject()
        return odBuffer(w.out, len)
    }
    guard let url = findApp(name) else { return odError("not_found", "no application named \(name)", len) }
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

// MARK: - Secure fields (for screenshot masking)

/// Writes up to `capacity` rects (x, y, w, h in global points) of secure
/// text fields that can show in a capture of the region, and returns how
/// many were found (may exceed `capacity`), or -1.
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
    var pids = Set<pid_t>()
    if windowId != 0 {
        // Off-screen windows too: a window-only capture can show them.
        guard let info = (CGWindowListCopyWindowInfo(.optionIncludingWindow, CGWindowID(windowId))
                as? [[String: AnyObject]])?.first,
            let pid = (info[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value
        else { return -1 }
        if pid != getpid() { pids.insert(pid) }
    } else {
        guard let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID)
                as? [[String: AnyObject]]
        else { return -1 }
        for info in list {
            guard let pid = (info[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value, pid != getpid(),
                let b = info[kCGWindowBounds as String] as? NSDictionary,
                let bounds = CGRect(dictionaryRepresentation: b as CFDictionary), bounds.intersects(region)
            else { continue }
            pids.insert(pid)
        }
    }
    var rects: [CGRect] = []
    for pid in pids {
        let app = appElement(pid)
        var stack = asElements(copyAttr(app, "AXWindows"))
        var visited = 0
        while let el = stack.popLast(), visited < 6000 {
            visited += 1
            let (v, err) = copyMany(el, ["AXRole", "AXSubrole", "AXPosition", "AXSize", "AXChildren"])
            guard err == .success else { continue }
            var frame = CGRect.null
            if let p = asPoint(v[2]), let s = asSize(v[3]) { frame = CGRect(origin: p, size: s) }
            if !frame.isNull, frame.width > 0, frame.height > 0, !frame.intersects(region) { continue }
            let role = asString(v[0]), sub = asString(v[1])
            if role == "AXSecureTextField" || sub == "AXSecureTextField" {
                if !frame.isNull { rects.append(frame) }
                continue
            }
            stack.append(contentsOf: asElements(v[4]))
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

// MARK: - Notifications

/// Callback into Rust: (context, pid, notification name, element identity).
public typealias ODAXCallback = @convention(c) (UnsafeMutableRawPointer?, Int32, UnsafePointer<CChar>?, UInt64) -> Void

private final class AXWatch: @unchecked Sendable {
    let pid: pid_t
    let app: AXUIElement
    let observer: AXObserver
    let callback: ODAXCallback
    let context: UnsafeMutableRawPointer?

    init(pid: pid_t, app: AXUIElement, observer: AXObserver, callback: @escaping ODAXCallback, context: UnsafeMutableRawPointer?) {
        self.pid = pid
        self.app = app
        self.observer = observer
        self.callback = callback
        self.context = context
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

private let axThread = RunLoopThread(name: "opendive.ax-observers")
private let watches = Locked<(next: UInt64, table: [UInt64: AXWatch])>((1, [:]))

private let watchedNotifications = [
    "AXValueChanged", "AXUIElementDestroyed", "AXFocusedUIElementChanged",
    "AXFocusedWindowChanged", "AXMainWindowChanged", "AXWindowCreated", "AXWindowMoved",
    "AXWindowResized", "AXWindowMiniaturized", "AXTitleChanged", "AXLayoutChanged", "AXCreated",
    "AXMoved", "AXResized", "AXSelectedChildrenChanged", "AXSelectedTextChanged",
    "AXSelectedRowsChanged", "AXRowCountChanged", "AXMenuOpened", "AXMenuClosed",
    "AXApplicationActivated", "AXApplicationDeactivated", "AXApplicationHidden",
    "AXApplicationShown",
]

private let observerCallback: AXObserverCallback = { _, element, notification, refcon in
    guard let refcon else { return }
    let watch = Unmanaged<AXWatch>.fromOpaque(refcon).takeUnretainedValue()
    let identity = UInt64(CFHash(element))
    (notification as String).withCString { watch.callback(watch.context, watch.pid, $0, identity) }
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
    // Adding a source is thread-safe; wake the loop so it is picked up.
    CFRunLoopAddSource(axThread.runLoop, AXObserverGetRunLoopSource(observer), .defaultMode)
    CFRunLoopWakeUp(axThread.runLoop)
    return id
}

/// Stop a watch. When this returns, its callback will not be called again,
/// so the caller may free the context.
@_cdecl("od_ax_unwatch")
public func od_ax_unwatch(_ id: UInt64) {
    guard let watch = watches.with({ $0.table.removeValue(forKey: id) }) else { return }
    // On the observer thread, so no callback for this watch is running or
    // can start once this returns.
    let loop = Unchecked(axThread.runLoop)
    axThread.sync {
        for n in watchedNotifications {
            AXObserverRemoveNotification(watch.observer, watch.app, n as CFString)
        }
        CFRunLoopRemoveSource(loop.value, AXObserverGetRunLoopSource(watch.observer), .defaultMode)
    }
}

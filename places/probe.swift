// probe.swift: what makes Chromium on a Mac tell of a page that has not come all the way, and how soon it knows what is at a point.
// Use: probe "Google Chrome" NUDGE   or   probe "Google Chrome" at "Row 13". For machines that are thrown away.
import AppKit
import ApplicationServices

setvbuf(stdout, nil, _IOLBF, 0)
func get(_ el: AXUIElement, _ name: String) -> AnyObject? {
    var v: CFTypeRef?
    return AXUIElementCopyAttributeValue(el, name as CFString, &v) == .success ? v as AnyObject? : nil
}
func elements(_ v: AnyObject?) -> [AXUIElement] {
    (v as? [AnyObject] ?? []).filter { CFGetTypeID($0) == AXUIElementGetTypeID() }.map { unsafeDowncast($0, to: AXUIElement.self) }
}
func role(_ el: AXUIElement) -> String { get(el, "AXRole") as? String ?? "?" }
func name(_ el: AXUIElement) -> String {
    for key in ["AXTitle", "AXDescription", "AXValue"] { if let s = get(el, key) as? String, !s.isEmpty { return String(s.prefix(30)) } }
    return ""
}
func frame(_ el: AXUIElement) -> CGRect {
    var (p, s) = (CGPoint.zero, CGSize.zero)
    if let v = get(el, "AXPosition"), CFGetTypeID(v) == AXValueGetTypeID() { AXValueGetValue(unsafeDowncast(v, to: AXValue.self), .cgPoint, &p) }
    if let v = get(el, "AXSize"), CFGetTypeID(v) == AXValueGetTypeID() { AXValueGetValue(unsafeDowncast(v, to: AXValue.self), .cgSize, &s) }
    return CGRect(origin: p, size: s)
}
func told(_ r: CGRect) -> String { "(\(Int(r.minX)),\(Int(r.minY)),\(Int(r.width))x\(Int(r.height)))" }
let wanted = CommandLine.arguments[1], nudge = CommandLine.arguments[2]
guard let running = NSWorkspace.shared.runningApplications.first(where: { $0.localizedName == wanted && $0.activationPolicy == .regular }) else { print("   probe: no \(wanted)"); exit(0) }
let app = AXUIElementCreateApplication(running.processIdentifier), all = AXUIElementCreateSystemWide()
_ = get(app, "AXRole")
let began = DispatchTime.now().uptimeNanoseconds
func now() -> Int { Int((DispatchTime.now().uptimeNanoseconds - began) / 1_000_000) }
/// Every element of the app, no more than 800, with how deep it is.
func tree() -> [(AXUIElement, Int)] {
    var out: [(AXUIElement, Int)] = [], stack = elements(get(app, "AXWindows")).map { ($0, 0) }
    while let (el, d) = stack.popLast(), out.count < 800 { out.append((el, d)); stack += elements(get(el, "AXChildren")).reversed().map { ($0, d + 1) } }
    return out
}
func page(_ t: [(AXUIElement, Int)]) -> AXUIElement? { t.first { role($0.0) == "AXWebArea" }?.0 }
func state() -> String {
    let t = tree()
    guard let i = t.firstIndex(where: { role($0.0) == "AXWebArea" }) else { return "\(t.count) elements, no page" }
    let inside = t[(i + 1)...].prefix { $0.1 > t[i].1 }.count, p = t[i].0
    return "\(t.count) elements, page \(told(frame(p))) with \(inside) in it, loaded \(get(p, "AXLoaded").map { "\($0)" } ?? "-"), progress \(get(p, "AXLoadingProgress").map { "\($0)" } ?? "-")"
}
func hit(_ of: AXUIElement, _ at: CGPoint) -> AXUIElement? { var el: AXUIElement?; return AXUIElementCopyElementAtPosition(of, Float(at.x), Float(at.y), &el) == .success ? el : nil }

if nudge == "at" {
    // What is at the middle of this row, asked again and again: when does the answer change?
    for _ in 0..<60 where page(tree()) == nil { Thread.sleep(forTimeInterval: 0.1) }
    Thread.sleep(forTimeInterval: 1)
    for (way, of) in [("the app", app), ("the system", all), ("the app", app), ("the system", all)] {
        guard let row = tree().first(where: { role($0.0) == "AXLink" && name($0.0) == CommandLine.arguments[3] })?.0 else { print("   probe: no such row"); exit(0) }
        let f = frame(row), at = CGPoint(x: f.midX, y: f.midY)
        // Something else first, so that nothing is known of this place.
        _ = hit(of, CGPoint(x: at.x, y: 300)); Thread.sleep(forTimeInterval: 0.6)
        var last = "", lines: [String] = [], t0 = DispatchTime.now().uptimeNanoseconds, n = 0
        while true {
            let ms = Double(DispatchTime.now().uptimeNanoseconds - t0) / 1e6
            if ms > 700 { break }
            let h = hit(of, at); n += 1
            let what = h.map { "\(role($0)) \"\(name($0))\" \(told(frame($0)))" } ?? "nothing"
            if what != last { lines.append(String(format: "%.1f ms (%d): ", ms, n) + what); last = what }
            Thread.sleep(forTimeInterval: 0.002)
        }
        print("   \(way), \(CommandLine.arguments[3]) at \(told(f)):"); for l in lines { print("      \(l)") }
        t0 = 0
    }
    exit(0)
}
let t = tree(), window = elements(get(app, "AXWindows")).first.map(frame) ?? .zero, middle = CGPoint(x: window.midX, y: window.midY)
print("   \(nudge): \(state()); window \(told(window)), focused \(get(app, "AXFocusedUIElement").map { role(unsafeDowncast($0, to: AXUIElement.self)) } ?? "-")")
if nudge == "nothing" {
    for (el, d) in t where frame(el).height > 200 { print("      \(String(repeating: " ", count: d))\(role(el)) \"\(name(el))\" \(told(frame(el))) \(elements(get(el, "AXChildren")).count) in it") }
}
func nudgeIt(_ i: Int) {
    for what in nudge.split(separator: "+") {
        switch what {
        case "app": let h = hit(app, middle); if i == 0 { print("      the app says: \(h.map { "\(role($0)) \(told(frame($0)))" } ?? "nothing")") }
        case "system": let h = hit(all, middle); if i == 0 { print("      the system says: \(h.map { "\(role($0)) \(told(frame($0)))" } ?? "nothing")") }
        case "read":
            if let p = page(tree()) { var names: CFArray?; AXUIElementCopyAttributeNames(p, &names); for n in names as? [String] ?? [] { _ = get(p, n) } }
        case "manual": if i == 0 { print("      \(AXUIElementSetAttributeValue(app, "AXManualAccessibility" as CFString, kCFBooleanTrue).rawValue)") }
        case "enhanced": if i == 0 { print("      \(AXUIElementSetAttributeValue(app, "AXEnhancedUserInterface" as CFString, kCFBooleanTrue).rawValue)") }
        case "show": if i == 0, let p = page(tree()) { print("      \(AXUIElementPerformAction(p, "AXScrollToVisible" as CFString).rawValue)") }
        case "focus": if i == 0, let p = page(tree()) { print("      \(AXUIElementSetAttributeValue(p, "AXFocused" as CFString, kCFBooleanTrue).rawValue)") }
        case "wheel0", "wheel1":
            if i < 2, let e = CGEvent(scrollWheelEvent2Source: nil, units: .pixel, wheelCount: 1, wheel1: what == "wheel0" ? 0 : i == 0 ? -1 : 1, wheel2: 0, wheel3: 0) { e.location = middle; e.postToPid(running.processIdentifier) }
        case "view":
            if i == 0, let v = tree().first(where: { role($0.0) == "AXScrollArea" && frame($0.0).height > 200 })?.0 { print("      \(AXUIElementSetAttributeValue(v, "AXFocused" as CFString, kCFBooleanTrue).rawValue)") }
        case "viewread":
            if let v = tree().first(where: { role($0.0) == "AXScrollArea" && frame($0.0).height > 200 })?.0 {
                var names: CFArray?; AXUIElementCopyAttributeNames(v, &names); for n in names as? [String] ?? [] { _ = get(v, n) }
                if i == 0 { print("      \((names as? [String] ?? []).joined(separator: " "))") }
            }
        case "resize":
            if i < 2, let w = elements(get(app, "AXWindows")).first { var size = CGSize(width: window.width - (i == 0 ? 1 : 0), height: window.height); if let v = AXValueCreate(.cgSize, &size) { print("      \(AXUIElementSetAttributeValue(w, "AXSize" as CFString, v).rawValue)") } }
        case "shift":
            if i == 0 { for down in [true, false] { let e = CGEvent(keyboardEventSource: nil, virtualKey: 56, keyDown: down); e?.flags = down ? .maskShift : []; e?.postToPid(running.processIdentifier) } }
        case "off": if i == 3 { print("      \(AXUIElementSetAttributeValue(app, "AXEnhancedUserInterface" as CFString, kCFBooleanFalse).rawValue)") }
        case "move":
            if let e = CGEvent(mouseEventSource: nil, mouseType: .mouseMoved, mouseCursorPosition: CGPoint(x: middle.x + Double(i % 2), y: middle.y), mouseButton: .left) { e.postToPid(running.processIdentifier) }
        default: break
        }
    }
}
var last = ""
for i in 0..<60 {
    nudgeIt(i); Thread.sleep(forTimeInterval: 0.15)
    let s = state(); if s != last { print("      \(now()) ms: \(s)"); last = s }
    if now() > 9000 || page(tree()).map({ !elements(get($0, "AXChildren")).isEmpty }) == true { break }
}

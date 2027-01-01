// showing.swift: how a browser on a Mac tells what shows in its page, and how long it takes for that.
// Use: showing "Google Chrome". Reads only. For machines that are thrown away.
//
// 1. AXUIElementsForSearchPredicate with AXVisibleOnly: everything that shows, in one answer.
// 2. What is at some points of the page, and what that is in.
import AppKit
import ApplicationServices

func get(_ el: AXUIElement, _ name: String) -> AnyObject? {
    var v: CFTypeRef?
    return AXUIElementCopyAttributeValue(el, name as CFString, &v) == .success ? v as AnyObject? : nil
}
func elements(_ v: AnyObject?) -> [AXUIElement] {
    (v as? [AnyObject] ?? []).filter { CFGetTypeID($0) == AXUIElementGetTypeID() }.map { unsafeDowncast($0, to: AXUIElement.self) }
}
func element(_ v: AnyObject?) -> AXUIElement? { v.flatMap { elements([$0] as AnyObject).first } }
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
func told(_ r: CGRect) -> String { "(\(Int(r.minX)),\(Int(r.minY)),\(Int(r.width)),\(Int(r.height)))" }
func ms(_ f: () -> Void) -> Double {
    let t = DispatchTime.now().uptimeNanoseconds
    f()
    return Double(DispatchTime.now().uptimeNanoseconds - t) / 1e6
}
func f1(_ x: Double) -> String { String(format: "%.1f", x) }

let wanted = CommandLine.arguments[1]
guard let running = NSWorkspace.shared.runningApplications.first(where: { $0.localizedName == wanted && $0.activationPolicy == .regular }) else {
    print("   showing: no \(wanted)")
    exit(0)
}
let app = AXUIElementCreateApplication(running.processIdentifier)
_ = get(app, "AXRole")
var page: AXUIElement?
var level = elements(get(app, "AXWindows"))
for _ in 0..<40 where page == nil && !level.isEmpty {
    page = level.first { role($0) == "AXWebArea" }
    level = level.flatMap { elements(get($0, "AXChildren")) }
}
guard let page else {
    print("   showing: \(wanted) has no page")
    exit(0)
}
var window = frame(page)
if let w = elements(get(app, "AXWindows")).first { window = window.intersection(frame(w)) }
var names: CFArray?
AXUIElementCopyParameterizedAttributeNames(page, &names)
let offers = (names as? [String] ?? []).contains("AXUIElementsForSearchPredicate")
print("   showing: \(wanted), page \(told(frame(page))), in view \(told(window)), offers the search: \(offers)")

for visible in [true, false] {
    for limit in [200, 1500] {
        let all: [String: Any] = [
            "AXSearchKey": "AXAnyTypeSearchKey", "AXDirection": "AXDirectionNext", "AXVisibleOnly": visible,
            "AXImmediateDescendantsOnly": false, "AXResultsLimit": limit,
        ]
        var found: CFTypeRef?
        var err = AXError.success
        let took = (0..<4).map { _ in
            ms { err = AXUIElementCopyParameterizedAttributeValue(page, "AXUIElementsForSearchPredicate" as CFString, all as CFDictionary, &found) }
        }
        let these = elements(found as AnyObject?)
        var (empty, away) = (0, 0)
        for el in these {
            let r = frame(el)
            if r.width <= 0 || r.height <= 0 { empty += 1 } else if !r.intersects(window) { away += 1 }
        }
        print("   showing: visible only \(visible), at most \(limit): \(these.count) told (error \(err.rawValue)) in \(took.map(f1).joined(separator: "/")) ms, \(empty) without a size, \(away) not in view")
        if visible, limit == 200 {
            let of = these.filter { ["Import now", "Accept cookies", "Chat with us", "Import file"].contains(name($0)) }
            print("   showing: among them \(of.map { "\(role($0)) \(name($0)) \(told(frame($0)))" })")
        }
    }
}

// What floats shows at some point: in the middle, or at an edge.
for (x, y) in [(0.5, 0.5), (0.5, 0.3), (0.05, 0.5), (0.95, 0.5), (0.5, 0.97), (0.5, 0.02), (0.96, 0.85), (0.96, 0.95), (0.04, 0.95)] {
    let at = CGPoint(x: window.minX + window.width * x, y: window.minY + window.height * y)
    var (hits, took): ([String], [Double]) = ([], [])
    var last: AXUIElement?
    for _ in 0..<3 {
        var hit: AXUIElement?
        took.append(ms { _ = AXUIElementCopyElementAtPosition(app, Float(at.x), Float(at.y), &hit) })
        hits.append(hit.map { "\(role($0)) \(name($0))" } ?? "nothing")
        last = hit
    }
    var (up, outside, steps) = (last, "", 0)
    let climb = ms {
        while let el = up, role(el) != "AXWebArea", steps < 60 {
            let r = frame(el)
            if !r.intersects(window), outside.isEmpty { outside = "\(role(el)) \(told(r)) is out of view" }
            (up, steps) = (element(get(el, "AXParent")), steps + 1)
        }
    }
    print("   showing: at \(Int(at.x)),\(Int(at.y)): \(Set(hits).count == 1 ? hits[0] : hits.joined(separator: " | ")) in \(took.map(f1).joined(separator: "/")) ms; \(steps) up in \(f1(climb)) ms; \(outside)")
}

// play STEP…: works the keyboard and the pointer as a person would, and says when it did what.
//   bar | type:TEXT | return | esc | esc2 | wait:SECONDS | card:SECONDS (waits for the card) | move:X,Y | click:X,Y | cancel | continue
// "cancel" and "continue" find Deskmage's approval card and click its button.
import AppKit
let source = CGEventSource(stateID: .hidSystemState), start = Date()
func nap(_ s: Double) { usleep(useconds_t(s * 1_000_000)) }
func key(_ code: CGKeyCode, _ down: Bool, _ flags: CGEventFlags = [], _ text: String? = nil) {
    let e = CGEvent(keyboardEventSource: source, virtualKey: code, keyDown: down)!
    e.flags = flags
    if let text { let u = Array(text.utf16); e.keyboardSetUnicodeString(stringLength: u.count, unicodeString: u) }
    e.post(tap: .cghidEventTap)
}
func press(_ code: CGKeyCode, _ flags: CGEventFlags = []) { key(code, true, flags); nap(0.05); key(code, false, flags); nap(0.03) }
func mouse(_ t: CGEventType, _ p: CGPoint) { CGEvent(mouseEventSource: source, mouseType: t, mouseCursorPosition: p, mouseButton: .left)!.post(tap: .cghidEventTap) }
func move(_ to: CGPoint) {
    let from = CGEvent(source: nil)!.location, far = hypot(to.x - from.x, to.y - from.y)
    let time = 0.28 + 0.13 * log2(1 + far / 60), steps = max(8, Int(time * 60))
    for i in 1...steps {
        let t = Double(i) / Double(steps), e = t * t * t * (t * (6 * t - 15) + 10), bow = sin(e * .pi) * far * 0.04
        mouse(.mouseMoved, CGPoint(x: from.x + (to.x - from.x) * e, y: from.y + (to.y - from.y) * e - bow)); nap(time / Double(steps))
    }
}
func click(_ p: CGPoint) { move(p); nap(0.3); mouse(.leftMouseDown, p); nap(0.09); mouse(.leftMouseUp, p) }
func card(quiet: Bool = false) -> CGRect? {
    let all = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] ?? []
    let ours = all.filter { ($0[kCGWindowOwnerName as String] as? String ?? "").lowercased().contains("deskmage") }
    let boxes = ours.compactMap { CGRect(dictionaryRepresentation: $0[kCGWindowBounds as String] as! CFDictionary) }
    if !quiet { print("   windows:", boxes.map { "\(Int($0.minX)),\(Int($0.minY)) \(Int($0.width))x\(Int($0.height))" }.joined(separator: "  ")) }
    return boxes.first { $0.width >= 380 && $0.width <= 520 && $0.height >= 90 && $0.height <= 320 }
}
func say(_ s: String) { print(String(format: "%6.2f  %@", Date().timeIntervalSince(start), s)); fflush(stdout) }
func point(_ s: Substring) -> CGPoint { let a = s.split(separator: ",").map { Double($0)! }; return CGPoint(x: a[0], y: a[1]) }
for a in CommandLine.arguments.dropFirst() {
    say(a)
    let p = a.split(separator: ":", maxSplits: 1), v = p.count > 1 ? p[1] : ""
    switch p[0] {
    case "bar":
        let f: CGEventFlags = [.maskControl, .maskAlternate]
        key(59, true, .maskControl); nap(0.02); key(58, true, f); nap(0.02); press(49, f); key(58, false, .maskControl); nap(0.01); key(59, false)
    case "type":
        for c in v { key(0, true, [], String(c)); nap(0.012); key(0, false, [], String(c)); nap(Double.random(in: 0.03...0.085) + (c == " " ? 0.03 : 0)) }
    case "return": press(36)
    case "option": key(58, true, .maskAlternate); nap(Double(v)!); key(58, false)  // The Option key alone.
    case "esc": press(53)
    case "esc2": press(53); nap(0.12); press(53)
    case "wait": nap(Double(v)!)
    case "move": move(point(v))
    case "click": click(point(v))
    case "card":  // Waits for the card.
        let until = Date().addingTimeInterval(Double(v)!)
        while card(quiet: true) == nil, Date() < until { nap(0.05) }
        say(card(quiet: true) == nil ? "NO CARD" : "the card is there")
    case "cancel", "continue":
        guard let r = card() else { say("no card"); continue }
        // The panel may be larger than the card (its shadow): the card is 400 wide and in the middle.
        let right = r.midX + 200, low = r.maxY
        click(CGPoint(x: right - 20 - (p[0] == "cancel" ? 112 + 8 + 56 : 56), y: low - 20 - 16))
    default: say("unknown step \(a)"); exit(2)
    }
}
say("end")

// deskmage Swift bridge — synthetic input (CGEvent) and the physical-input
// tap (CGEventTap).
//
// * Every event deskmage posts carries `odSyntheticTag` in
//   eventSourceUserData, so the tap can tell it from the human's input.
// * Modifier state of the synthetic stream is tracked here and set
//   explicitly on every event; it never leaks from or into the hardware
//   modifier state.
// * Local-event suppression is off: posting never locks out the user's own
//   mouse and keyboard.
// * The tap runs on its own CFRunLoop thread and calls Rust synchronously,
//   so the Esc×2 kill switch releases held keys before the tap callback
//   returns.

import ApplicationServices
import Foundation

// MARK: - Posting

/// The event source for everything deskmage posts (private state: our
/// modifiers are ours alone).
private let eventSource: Unchecked<CGEventSource?> = {
    let s = CGEventSource(stateID: .privateState)
    s?.localEventsSuppressionInterval = 0
    return Unchecked(s)
}()

/// Modifier flags the synthetic stream holds, per destination (0: the HID
/// stream; otherwise a pid posted to directly). A modifier held for one
/// destination never leaks into events for another, matching how
/// `SafeInput` tracks held keys.
private let syntheticFlags = Locked<[Int32: CGEventFlags]>([:])

private func heldFlags(_ pid: Int32) -> CGEventFlags {
    syntheticFlags.with { $0[max(pid, 0)] ?? [] }
}

private let modifierFlags: [UInt16: CGEventFlags] = [
    55: .maskCommand, 54: .maskCommand,
    56: .maskShift, 60: .maskShift,
    58: .maskAlternate, 61: .maskAlternate,
    59: .maskControl, 62: .maskControl,
    63: .maskSecondaryFn,
]

private func tagAndPost(_ e: CGEvent, pid: Int32) {
    e.setIntegerValueField(.eventSourceUserData, value: odSyntheticTag)
    if pid > 0 {
        e.postToPid(pid)
    } else {
        e.post(tap: .cghidEventTap)
    }
}

/// Post one key transition (`pid <= 0`: the system-wide HID stream).
/// Modifier keys are posted as flags-changed events, as hardware does.
/// Returns 0, or -1 if the event could not be created.
@_cdecl("od_input_post_key")
public func od_input_post_key(_ keycode: UInt16, _ down: Bool, _ pid: Int32) -> Int32 {
    guard let e = CGEvent(keyboardEventSource: eventSource.value, virtualKey: keycode, keyDown: down) else {
        return -1
    }
    let flags = syntheticFlags.with { all -> CGEventFlags in
        let dest = max(pid, 0)
        var f = all[dest] ?? []
        if let m = modifierFlags[keycode] {
            if down { f.insert(m) } else { f.remove(m) }
            all[dest] = f.isEmpty ? nil : f
        }
        return f
    }
    if modifierFlags[keycode] != nil { e.type = .flagsChanged }
    e.flags = flags
    tagAndPost(e, pid: pid)
    return 0
}

/// Send the app `pid` an event that does nothing: Shift comes up, and was not
/// down.
func postNothing(pid: Int32) {
    guard pid > 0, let e = CGEvent(keyboardEventSource: eventSource.value, virtualKey: 56, keyDown: false) else {
        return
    }
    e.type = .flagsChanged
    e.flags = heldFlags(pid)
    tagAndPost(e, pid: pid)
}

/// Type `text` as Unicode (independent of the keyboard layout), in chunks
/// of at most 16 UTF-16 units per event.
@_cdecl("od_input_post_text")
public func od_input_post_text(_ text: UnsafePointer<CChar>?, _ pid: Int32) -> Int32 {
    let units = Array(odString(text).utf16)
    let flags = heldFlags(pid)
    var i = 0
    while i < units.count {
        var end = min(i + 16, units.count)
        // Never split a surrogate pair across events.
        if end < units.count, UTF16.isLeadSurrogate(units[end - 1]) { end -= 1 }
        let chunk = Array(units[i..<end])
        for down in [true, false] {
            guard let e = CGEvent(keyboardEventSource: eventSource.value, virtualKey: 0, keyDown: down) else {
                return -1
            }
            chunk.withUnsafeBufferPointer { e.keyboardSetUnicodeString(stringLength: chunk.count, unicodeString: $0.baseAddress) }
            e.flags = flags
            tagAndPost(e, pid: pid)
        }
        i = end
    }
    return 0
}

/// Core modifier bits (cmd 1, ctrl 2, alt 4, shift 8, fn 16) as flags.
private func flags(fromBits bits: UInt8) -> CGEventFlags {
    var f: CGEventFlags = []
    if bits & 1 != 0 { f.insert(.maskCommand) }
    if bits & 2 != 0 { f.insert(.maskControl) }
    if bits & 4 != 0 { f.insert(.maskAlternate) }
    if bits & 8 != 0 { f.insert(.maskShift) }
    if bits & 16 != 0 { f.insert(.maskSecondaryFn) }
    return f
}

/// kind: 0 move, 1 down, 2 up, 3 drag. button: 0 left, 1 right, 2 other.
/// `mods`: modifier bits held for this event (in addition to any modifier
/// keys the synthetic stream holds).
@_cdecl("od_input_post_mouse")
public func od_input_post_mouse(
    _ kind: Int32, _ button: Int32, _ x: Double, _ y: Double, _ clicks: Int32, _ mods: UInt8,
    _ pid: Int32
) -> Int32 {
    let b: CGMouseButton = button == 1 ? .right : button == 2 ? .center : .left
    let type: CGEventType
    switch (kind, b) {
    case (0, _): type = .mouseMoved
    case (1, .left): type = .leftMouseDown
    case (1, .right): type = .rightMouseDown
    case (1, _): type = .otherMouseDown
    case (2, .left): type = .leftMouseUp
    case (2, .right): type = .rightMouseUp
    case (2, _): type = .otherMouseUp
    case (3, .left): type = .leftMouseDragged
    case (3, .right): type = .rightMouseDragged
    case (3, _): type = .otherMouseDragged
    default: return -2
    }
    guard let e = CGEvent(mouseEventSource: eventSource.value, mouseType: type,
                          mouseCursorPosition: CGPoint(x: x, y: y), mouseButton: b)
    else { return -1 }
    e.setIntegerValueField(.mouseEventClickState, value: Int64(max(clicks, 1)))
    e.flags = heldFlags(pid).union(flags(fromBits: mods))
    if pid > 0 {
        let code = address(e, pid: pid, at: CGPoint(x: x, y: y))
        if code != 0 && (kind != 0 || code == -4) { return code }
    }
    tagAndPost(e, pid: pid)
    return 0
}

/// Address a pointer event for `pid` to its window under `p`: 0 done,
/// -3 no window of the process there, -4 this macOS cannot address it.
private func address(_ e: CGEvent, pid: Int32, at p: CGPoint) -> Int32 {
    guard let (window, local) = windowOf(pid: pid, at: p) else { return -3 }
    return setTargetWindow(e, window: window, local: local) ? 0 : -4
}

/// A pixel-precise scroll-wheel event at a global point: 0 posted, -1 no
/// event, -3 / -4 as for `address`.
///
/// deskmage's convention is the DOM's: `dy > 0` scrolls down (towards the
/// end of the content), `dx > 0` scrolls right. CGEvent wheels count the
/// other way (positive = up / left), so both are negated here, the one
/// place every scroll passes through.
func postScroll(x: Double, y: Double, dx: Int32, dy: Int32, pid: Int32) -> Int32 {
    let flip = { (v: Int32) -> Int32 in v == Int32.min ? Int32.max : -v }
    guard let e = CGEvent(scrollWheelEvent2Source: eventSource.value, units: .pixel,
                          wheelCount: 2, wheel1: flip(dy), wheel2: flip(dx), wheel3: 0)
    else { return -1 }
    e.location = CGPoint(x: x, y: y)
    e.flags = heldFlags(pid)
    if pid > 0 {
        let code = address(e, pid: pid, at: e.location)
        if code != 0 { return code }
    }
    tagAndPost(e, pid: pid)
    return 0
}

@_cdecl("od_input_post_scroll")
public func od_input_post_scroll(_ x: Double, _ y: Double, _ dx: Int32, _ dy: Int32, _ pid: Int32) -> Int32 {
    postScroll(x: x, y: y, dx: dx, dy: dy, pid: pid)
}

/// The pointer's global position; false if it could not be read.
@_cdecl("od_input_cursor")
public func od_input_cursor(_ out: UnsafeMutablePointer<Double>?) -> Bool {
    guard let out, let e = CGEvent(source: nil) else { return false }
    out[0] = e.location.x
    out[1] = e.location.y
    return true
}

/// Test support: post a key event *without* deskmage's tag, exactly as
/// another process (or the hardware) would. It grants nothing any process
/// could not already do; tests use it with a process-scoped tap to stand in
/// for the human without touching the user's apps.
@_cdecl("od_test_post_untagged_key")
public func od_test_post_untagged_key(_ keycode: UInt16, _ down: Bool, _ pid: Int32) -> Int32 {
    guard let e = CGEvent(keyboardEventSource: nil, virtualKey: keycode, keyDown: down) else { return -1 }
    if pid > 0 { e.postToPid(pid) } else { e.post(tap: .cghidEventTap) }
    return 0
}

// MARK: - The physical-input tap

/// Callback into Rust: (context, kind, keycode, autorepeat, x, y,
/// monotonic ns, synthetic).
/// kind: 0 key down, 1 key up, 2 flags changed, 3 mouse moved/dragged,
/// 4 mouse down, 5 mouse up, 6 scroll, 7 the tap was disabled by the system
/// and has been re-enabled.
public typealias ODInputCallback = @convention(c) (
    UnsafeMutableRawPointer?, Int32, Int32, Bool, Double, Double, UInt64, Bool
) -> Void

private final class Tap: @unchecked Sendable {
    var port: CFMachPort?
    var source: CFRunLoopSource?
    let callback: ODInputCallback
    let context: UnsafeMutableRawPointer?

    init(callback: @escaping ODInputCallback, context: UnsafeMutableRawPointer?) {
        self.callback = callback
        self.context = context
    }
}

private let tapThread = RunLoopThread(name: "deskmage.input-tap")
private let taps = Locked<(next: UInt64, table: [UInt64: Tap])>((1, [:]))

private let tapCallback: CGEventTapCallBack = { _, type, event, refcon in
    guard let refcon else { return Unmanaged.passUnretained(event) }
    let tap = Unmanaged<Tap>.fromOpaque(refcon).takeUnretainedValue()
    // The callback may stop this very tap (inline, on this thread): the tap
    // and its port stay alive until the callback has returned.
    return withExtendedLifetime(tap) { deliverTapEvent(tap, type, event) }
}

private func deliverTapEvent(_ tap: Tap, _ type: CGEventType, _ event: CGEvent) -> Unmanaged<CGEvent>? {
    let now = clock_gettime_nsec_np(CLOCK_UPTIME_RAW)
    let synthetic = event.getIntegerValueField(.eventSourceUserData) == odSyntheticTag
    let p = event.location
    let kind: Int32
    switch type {
    case .keyDown: kind = 0
    case .keyUp: kind = 1
    case .flagsChanged: kind = 2
    case .mouseMoved, .leftMouseDragged, .rightMouseDragged, .otherMouseDragged: kind = 3
    case .leftMouseDown, .rightMouseDown, .otherMouseDown: kind = 4
    case .leftMouseUp, .rightMouseUp, .otherMouseUp: kind = 5
    case .scrollWheel: kind = 6
    case .tapDisabledByTimeout, .tapDisabledByUserInput:
        // The system disables a tap that is too slow; never stay disabled.
        if let port = tap.port { CGEvent.tapEnable(tap: port, enable: true) }
        tap.callback(tap.context, 7, 0, false, 0, 0, now, false)
        return Unmanaged.passUnretained(event)
    default:
        return Unmanaged.passUnretained(event)
    }
    let keycode = Int32(event.getIntegerValueField(.keyboardEventKeycode))
    let autorepeat = event.getIntegerValueField(.keyboardEventAutorepeat) != 0
    tap.callback(tap.context, kind, keycode, autorepeat, p.x, p.y, now, synthetic)
    return Unmanaged.passUnretained(event)
}

/// Install a listen-only tap. `pid <= 0`: the HID stream (all physical
/// input; needs Input Monitoring). `pid > 0`: only events delivered to that
/// process. Returns a tap id, or 0 if the tap could not be created.
@_cdecl("od_input_tap_start")
public func od_input_tap_start(_ pid: Int32, _ callback: ODInputCallback?, _ context: UnsafeMutableRawPointer?) -> UInt64 {
    guard let callback else { return 0 }
    let tap = Tap(callback: callback, context: context)
    var mask: CGEventMask = 0
    for t: CGEventType in [
        .keyDown, .keyUp, .flagsChanged, .mouseMoved, .leftMouseDown, .leftMouseUp,
        .rightMouseDown, .rightMouseUp, .otherMouseDown, .otherMouseUp, .leftMouseDragged,
        .rightMouseDragged, .otherMouseDragged, .scrollWheel,
    ] {
        mask |= CGEventMask(1) << CGEventMask(t.rawValue)
    }
    let refcon = Unmanaged.passUnretained(tap).toOpaque()
    let port: CFMachPort?
    if pid > 0 {
        port = CGEvent.tapCreateForPid(pid: pid, place: .headInsertEventTap, options: .listenOnly,
                                       eventsOfInterest: mask, callback: tapCallback, userInfo: refcon)
    } else {
        port = CGEvent.tapCreate(tap: .cghidEventTap, place: .headInsertEventTap, options: .listenOnly,
                                 eventsOfInterest: mask, callback: tapCallback, userInfo: refcon)
    }
    guard let port, let source = CFMachPortCreateRunLoopSource(nil, port, 0) else { return 0 }
    tap.port = port
    tap.source = source
    let id = taps.with { t -> UInt64 in
        let id = t.next
        t.next += 1
        t.table[id] = tap
        return id
    }
    let loop = Unchecked(tapThread.runLoop)
    let boxed = Unchecked((port, source))
    tapThread.sync {
        CFRunLoopAddSource(loop.value, boxed.value.1, .commonModes)
        CGEvent.tapEnable(tap: boxed.value.0, enable: true)
    }
    return id
}

/// Remove a tap. When this returns its callback will not run again, so the
/// caller may give its context up. Called from that callback (on the tap
/// thread), it removes the tap at once and the callback finishes; the
/// caller keeps the context alive until it has returned.
@_cdecl("od_input_tap_stop")
public func od_input_tap_stop(_ id: UInt64) {
    guard let tap = taps.with({ $0.table.removeValue(forKey: id) }) else { return }
    let loop = Unchecked(tapThread.runLoop)
    tapThread.sync {
        if let port = tap.port {
            CGEvent.tapEnable(tap: port, enable: false)
            CFMachPortInvalidate(port)
        }
        if let source = tap.source { CFRunLoopRemoveSource(loop.value, source, .commonModes) }
    }
}

/// True if a listen-only HID tap can be created (Input Monitoring granted).
@_cdecl("od_input_tap_available")
public func od_input_tap_available() -> Bool {
    CGPreflightListenEventAccess()
}

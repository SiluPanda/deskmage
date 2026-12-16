// opendive Swift bridge — shared plumbing for every module.
//
// Data crosses the boundary in two ways only:
// * C scalars, and caller-owned buffers the caller sizes;
// * UTF-8 JSON in a buffer this side allocates with malloc. Rust copies it
//   out and returns it with `od_free`. Nothing else is ever freed by Rust.

import CoreGraphics
import Foundation

/// Tag carried in `eventSourceUserData` by every synthetic event opendive
/// posts ("opendive" in ASCII). The physical-input tap uses it to tell our
/// events from the human's.
let odSyntheticTag: Int64 = 0x6F70_656E_6469_7665

/// A value guarded by a lock, for state shared between the threads that
/// call into the bridge (tokio workers, the tap thread, the AX run loop).
final class Locked<T>: @unchecked Sendable {
    private var value: T
    private let lock = NSLock()

    init(_ value: T) { self.value = value }

    func with<R>(_ body: (inout T) throws -> R) rethrows -> R {
        lock.lock()
        defer { lock.unlock() }
        return try body(&value)
    }
}

/// Carries a value the compiler cannot prove Sendable (a CoreFoundation
/// object) into a closure; each use site states why that is safe.
struct Unchecked<T>: @unchecked Sendable {
    let value: T
    init(_ value: T) { self.value = value }
}

/// Minimal JSON writer: enough for the flat records the bridge returns,
/// with correct string escaping.
struct JSONWriter {
    private(set) var out = ""
    private var needsComma = [false]

    init() { out.reserveCapacity(4096) }

    private mutating func separate() {
        if needsComma[needsComma.count - 1] { out.append(",") }
        needsComma[needsComma.count - 1] = true
    }

    mutating func beginObject(_ key: String? = nil) {
        if let key { self.key(key) } else { separate() }
        out.append("{")
        needsComma.append(false)
    }

    mutating func endObject() {
        out.append("}")
        needsComma.removeLast()
    }

    mutating func beginArray(_ key: String? = nil) {
        if let key { self.key(key) } else { separate() }
        out.append("[")
        needsComma.append(false)
    }

    mutating func endArray() {
        out.append("]")
        needsComma.removeLast()
    }

    private mutating func key(_ k: String) {
        separate()
        JSONWriter.appendString(&out, k)
        out.append(":")
    }

    mutating func field(_ k: String, _ v: String?) {
        key(k)
        if let v { JSONWriter.appendString(&out, v) } else { out.append("null") }
    }

    mutating func field(_ k: String, _ v: Bool) {
        key(k)
        out.append(v ? "true" : "false")
    }

    mutating func field(_ k: String, _ v: Int64) {
        key(k)
        out.append(String(v))
    }

    mutating func field(_ k: String, _ v: UInt64) {
        key(k)
        out.append(String(v))
    }

    mutating func field(_ k: String, _ v: Double) {
        key(k)
        out.append(v.isFinite ? String(v) : "0")
    }

    mutating func value(_ v: String) {
        separate()
        JSONWriter.appendString(&out, v)
    }

    static func appendString(_ out: inout String, _ s: String) {
        out.append("\"")
        for u in s.unicodeScalars {
            switch u {
            case "\"": out.append("\\\"")
            case "\\": out.append("\\\\")
            case "\n": out.append("\\n")
            case "\r": out.append("\\r")
            case "\t": out.append("\\t")
            case _ where u.value < 0x20:
                out.append(String(format: "\\u%04x", u.value))
            default:
                out.unicodeScalars.append(u)
            }
        }
        out.append("\"")
    }
}

/// Copy `s` into a malloc'd buffer for Rust; the length goes to `len`.
func odBuffer(_ s: String, _ len: UnsafeMutablePointer<Int>?) -> UnsafeMutablePointer<UInt8>? {
    let bytes = Array(s.utf8)
    guard let p = malloc(max(bytes.count, 1))?.assumingMemoryBound(to: UInt8.self) else {
        len?.pointee = 0
        return nil
    }
    bytes.withUnsafeBufferPointer { src in
        if let base = src.baseAddress { p.update(from: base, count: src.count) }
    }
    len?.pointee = bytes.count
    return p
}

/// A JSON error record: `{"error":{"code":…,"message":…}}`.
func odError(_ code: String, _ message: String, _ len: UnsafeMutablePointer<Int>?)
    -> UnsafeMutablePointer<UInt8>?
{
    var w = JSONWriter()
    w.beginObject()
    w.beginObject("error")
    w.field("code", code)
    w.field("message", message)
    w.endObject()
    w.endObject()
    return odBuffer(w.out, len)
}

/// Frees a buffer returned by any `od_*` function.
@_cdecl("od_free")
public func od_free(_ p: UnsafeMutableRawPointer?) {
    free(p)
}

/// Read a NUL-terminated UTF-8 string from Rust.
func odString(_ p: UnsafePointer<CChar>?) -> String {
    guard let p else { return "" }
    return String(cString: p)
}

// ------------------------------------------- events posted to a process
//
// The window server fills in the target window and the window-relative
// location of the events it routes. An event posted straight to a process
// (`CGEvent.postToPid`) carries neither: AppKit then hit-tests the window's
// top-left corner (measured), so the event must be addressed by hand.

/// The CGEvent field AppKit reads as the event's window number
/// (undocumented; measured: `NSEvent(cgEvent:).windowNumber` reads field 51
/// and ignores the documented "window under mouse pointer" fields).
private let appKitWindowNumberField = CGEventField(rawValue: 51)

private typealias SetWindowLocation = @convention(c) (CGEvent, CGPoint) -> Void

/// `CGEventSetWindowLocation` (private, resolved at run time): the
/// window-relative, top-left-origin point AppKit hit-tests with.
nonisolated(unsafe) private let setWindowLocation: SetWindowLocation? = {
    guard let sym = dlsym(UnsafeMutableRawPointer(bitPattern: -2), "CGEventSetWindowLocation") else { return nil }
    return unsafeBitCast(sym, to: SetWindowLocation.self)
}()

/// Address a process-posted event to `window` at `local` (top-left origin,
/// in the window's points). False if this macOS offers no way to: the
/// caller must not post it, or it would land on the window's corner.
func setTargetWindow(_ e: CGEvent, window: Int, local: CGPoint) -> Bool {
    guard let setWindowLocation, let field = appKitWindowNumberField else { return false }
    e.setIntegerValueField(field, value: Int64(window))
    e.setIntegerValueField(.mouseEventWindowUnderMousePointer, value: Int64(window))
    e.setIntegerValueField(.mouseEventWindowUnderMousePointerThatCanHandleThisEvent, value: Int64(window))
    setWindowLocation(e, local)
    return true
}

/// The frontmost on-screen window of `pid` containing the global point `p`,
/// and `p` in that window's coordinates (top-left origin).
func windowOf(pid: Int32, at p: CGPoint) -> (window: Int, local: CGPoint)? {
    guard let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID)
        as? [[String: Any]]
    else { return nil }
    for w in list {  // front to back
        guard (w[kCGWindowOwnerPID as String] as? Int32) == pid,
            (w[kCGWindowAlpha as String] as? Double ?? 1) > 0,
            let b = w[kCGWindowBounds as String] as? NSDictionary,
            let r = CGRect(dictionaryRepresentation: b as CFDictionary), r.contains(p),
            let n = w[kCGWindowNumber as String] as? Int
        else { continue }
        return (n, CGPoint(x: p.x - r.minX, y: p.y - r.minY))
    }
    return nil
}

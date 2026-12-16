// opendive Swift bridge — system facts: TCC permissions and displays.
//
// Every export is a plain C function (`@_cdecl`) taking and returning C
// scalars and caller-owned buffers, so the Rust side needs no Swift
// metadata and nothing crosses the boundary that Rust must free.

import ApplicationServices
import CoreGraphics

/// Granted permissions as a bit set:
/// bit 0 Accessibility, bit 1 Screen Recording, bit 2 Input Monitoring
/// (listen), bit 3 synthetic-event posting.
/// Preflight only: never prompts.
@_cdecl("od_permissions")
public func od_permissions() -> UInt32 {
    var bits: UInt32 = 0
    if AXIsProcessTrusted() { bits |= 1 << 0 }
    if CGPreflightScreenCaptureAccess() { bits |= 1 << 1 }
    if CGPreflightListenEventAccess() { bits |= 1 << 2 }
    if CGPreflightPostEventAccess() { bits |= 1 << 3 }
    return bits
}

/// Values written per display by `od_displays`.
let displayRecord = 8

/// Writes up to `capacity` records of 8 doubles —
/// `id, x, y, width, height, scale, max_refresh_hz, is_main` — and returns
/// the number of active displays (which may exceed `capacity`), or -1.
@_cdecl("od_displays")
public func od_displays(_ out: UnsafeMutablePointer<Double>?, _ capacity: Int32) -> Int32 {
    var count: UInt32 = 0
    guard CGGetActiveDisplayList(0, nil, &count) == .success else { return -1 }
    var ids = [CGDirectDisplayID](repeating: 0, count: Int(count))
    guard CGGetActiveDisplayList(count, &ids, &count) == .success else { return -1 }
    guard let out else { return Int32(count) }
    let main = CGMainDisplayID()
    for (i, id) in ids.prefix(Int(max(capacity, 0))).enumerated() {
        let bounds = CGDisplayBounds(id)
        let current = CGDisplayCopyDisplayMode(id)
        var scale = 1.0
        if let m = current, m.width > 0 {
            scale = Double(m.pixelWidth) / Double(m.width)
        }
        // The panel's maximum: the fastest mode it offers.
        var hz = current?.refreshRate ?? 0
        if let modes = CGDisplayCopyAllDisplayModes(id, nil) as? [CGDisplayMode] {
            for m in modes { hz = max(hz, m.refreshRate) }
        }
        let r = out + i * displayRecord
        r[0] = Double(id)
        r[1] = bounds.origin.x
        r[2] = bounds.origin.y
        r[3] = bounds.size.width
        r[4] = bounds.size.height
        r[5] = scale
        r[6] = hz
        r[7] = id == main ? 1 : 0
    }
    return Int32(count)
}

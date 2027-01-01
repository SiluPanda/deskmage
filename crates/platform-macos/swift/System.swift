// deskmage Swift bridge — system facts: TCC permissions and displays.
//
// Every export is a plain C function (`@_cdecl`) taking and returning C
// scalars and caller-owned buffers, so the Rust side needs no Swift
// metadata and nothing crosses the boundary that Rust must free.

import AppKit
import ApplicationServices
import CoreGraphics
import IOKit.hid
import ScreenCaptureKit

/// What System Settings calls the permission to use other apps: each macOS
/// has a name of its own for it.
let accessibilityName: StaticString =
    if #available(macOS 27.3, *) {
        "System & App Protection Override"
    } else if #available(macOS 27, *) {
        "Device Control and Data Access"
    } else {
        "Accessibility"
    }

/// That name, as a C string that is never freed.
@_cdecl("od_accessibility_name")
public func od_accessibility_name() -> UnsafePointer<CChar> {
    // A static string ends with a NUL.
    UnsafeRawPointer(accessibilityName.utf8Start).assumingMemoryBound(to: CChar.self)
}

/// How to ask macOS about every app, not just some. Since 27.3 a person can
/// allow only the apps they choose, and AXIsProcessTrusted() says yes to
/// that too. Looked up as the program runs, because older SDKs do not know
/// the two names; empty on an older macOS.
private let aboutEveryApp: [String: String] = {
    func named(_ name: String) -> String? {
        let anyLibrary = UnsafeMutableRawPointer(bitPattern: -2)  // RTLD_DEFAULT
        return dlsym(anyLibrary, name)?.load(as: Unmanaged<CFString>?.self)?
            .takeUnretainedValue() as String?
    }
    guard let which = named("kAXTrustedCheckOptionTargetBundleIdentifier"),
        let every = named("kAXTrustedCheckTargetAllApplications")
    else { return [:] }
    return [which: every]
}()

/// Whether macOS lets this process use every app.
private func mayUseEveryApp() -> Bool {
    aboutEveryApp.isEmpty
        ? AXIsProcessTrusted() : AXIsProcessTrustedWithOptions(aboutEveryApp as CFDictionary)
}

/// Granted permissions as a bit set:
/// bit 0 Accessibility, for every app, bit 1 Screen Recording, bit 2 Input
/// Monitoring (listen), bit 3 synthetic-event posting; bit 4 instead of bit
/// 0 when macOS allows only some apps.
/// Preflight only: never prompts.
@_cdecl("od_permissions")
public func od_permissions() -> UInt32 {
    var bits: UInt32 = 0
    if mayUseEveryApp() { bits |= 1 << 0 } else if AXIsProcessTrusted() { bits |= 1 << 4 }
    if CGPreflightScreenCaptureAccess() { bits |= 1 << 1 }
    if CGPreflightListenEventAccess() { bits |= 1 << 2 }
    if CGPreflightPostEventAccess() { bits |= 1 << 3 }
    return bits
}

/// Ask macOS for the permissions in `mask` (bits as in `od_permissions`).
/// It shows its own prompt where it has one and lists the app under
/// Privacy & Security, where the user grants it. Since macOS 27.3 it shows
/// none, and names the app only behind the "+" there. Returns the bits
/// granted now; most grants take effect only after a relaunch.
@_cdecl("od_request_permissions")
public func od_request_permissions(_ mask: UInt32) -> UInt32 {
    if mask & (1 << 0) != 0 {
        // kAXTrustedCheckOptionPrompt's value, spelled out: the imported
        // global is not concurrency-safe under Swift 6.
        var options: [String: Any] = aboutEveryApp
        options["AXTrustedCheckOptionPrompt"] = true
        _ = AXIsProcessTrustedWithOptions(options as CFDictionary)
    }
    if mask & (1 << 1) != 0 {
        _ = CGRequestScreenCaptureAccess()
        askForScreen()
    }
    if mask & (1 << 2) != 0 { _ = IOHIDRequestAccess(kIOHIDRequestTypeListenEvent) }
    if mask & (1 << 3) != 0 { _ = CGRequestPostEventAccess() }
    return od_permissions()
}

/// Ask for Screen Recording in a way that works more than once.
///
/// macOS lists the app when it asks, but drops the question without a word
/// while another of its questions is open: the one about Accessibility, say.
/// And CGRequestScreenCaptureAccess() asks only once in the life of a process.
/// Once the app is listed, this shows nothing. (Tried on macOS 15, 26 and 27.)
func askForScreen() {
    SCShareableContent.getExcludingDesktopWindows(true, onScreenWindowsOnly: true) { _, _ in }
}

/// A modal alert with one OK button, for an app started without a
/// terminal. Main thread only (returns false elsewhere).
@_cdecl("od_alert")
public func od_alert(_ title: UnsafePointer<CChar>?, _ text: UnsafePointer<CChar>?) -> Bool {
    guard Thread.isMainThread else { return false }
    let (t, m) = (odString(title), odString(text))
    MainActor.assumeIsolated {
        let app = NSApplication.shared
        app.setActivationPolicy(.accessory)
        app.activate()
        let alert = NSAlert()
        alert.messageText = t
        alert.informativeText = m
        alert.alertStyle = .warning
        alert.addButton(withTitle: "OK")
        alert.runModal()
    }
    return true
}

/// Is the place on any display? Posted elsewhere, a click goes to the nearest
/// edge of one.
@_cdecl("od_on_a_display")
public func od_on_a_display(_ x: Double, _ y: Double) -> Bool {
    var count: UInt32 = 0
    return CGGetDisplaysWithPoint(CGPoint(x: x, y: y), 0, nil, &count) == .success && count > 0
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

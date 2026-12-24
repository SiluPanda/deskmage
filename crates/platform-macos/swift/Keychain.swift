// Read-only keychain lookups for API keys. Nothing here writes to a
// keychain, and nothing asks the user: an item that would need their
// approval is reported as such (Rust explains how to grant it).
//
// Two switches keep a lookup from prompting. An `LAContext` that allows no
// interaction covers the data protection keychain. A file-based keychain
// (the login keychain, where `security add-generic-password` puts items)
// ignores it: it checks the item's access list and shows a dialog unless
// the process has turned keychain user interaction off. That switch,
// `SecKeychainSetUserInteractionAllowed`, is process-wide and deprecated
// along with the rest of SecKeychain since macOS 10.10, yet it is still
// the only one. It is looked up at run time (so nothing is compiled
// against a deprecated declaration), turned off for the length of each
// lookup under a lock, and put back after. Where it cannot be turned off,
// no lookup runs.

import Foundation
import LocalAuthentication
import Security

private typealias InteractionGet = @convention(c) (UnsafeMutablePointer<DarwinBoolean>) -> OSStatus
private typealias InteractionSet = @convention(c) (DarwinBoolean) -> OSStatus
private typealias CopyMatching = (CFDictionary, UnsafeMutablePointer<CFTypeRef?>?) -> OSStatus

/// The legacy keychain user-interaction switch (nil: this macOS has none).
private let legacyInteraction: (get: InteractionGet, set: InteractionSet)? = {
    let everywhere = UnsafeMutableRawPointer(bitPattern: -2)  // RTLD_DEFAULT
    guard let get = dlsym(everywhere, "SecKeychainGetUserInteractionAllowed"),
          let set = dlsym(everywhere, "SecKeychainSetUserInteractionAllowed")
    else { return nil }
    return (unsafeBitCast(get, to: InteractionGet.self), unsafeBitCast(set, to: InteractionSet.self))
}()

/// Serializes lookups, as the switch is process-wide. Recursive so the
/// test hook can hold it around a lookup.
private let keychainLookups = NSRecursiveLock()

/// `body` with keychain user interaction off, the switch put back as it
/// was afterwards; nil (`body` not run) if the switch cannot be thrown.
private func withoutKeychainUI<R>(_ body: () -> R) -> R? {
    keychainLookups.lock()
    defer { keychainLookups.unlock() }
    guard let legacy = legacyInteraction else { return nil }
    var was: DarwinBoolean = true
    guard legacy.get(&was) == errSecSuccess, legacy.set(false) == errSecSuccess else { return nil }
    defer { _ = legacy.set(was) }
    return body()
}

/// The lookup, with `copy` standing for `SecItemCopyMatching`.
private func findGenericPassword(
    _ service: UnsafePointer<CChar>?,
    _ account: UnsafePointer<CChar>?,
    _ out: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>?,
    _ len: UnsafeMutablePointer<Int>?,
    _ status: UnsafeMutablePointer<Int32>?,
    copy: CopyMatching
) -> Int32 {
    out?.pointee = nil
    len?.pointee = 0
    // The data protection keychain: fail instead of prompting.
    let context = LAContext()
    context.interactionNotAllowed = true
    let query: [String: Any] = [
        kSecClass as String: kSecClassGenericPassword,
        kSecAttrService as String: odString(service),
        kSecAttrAccount as String: odString(account),
        kSecMatchLimit as String: kSecMatchLimitOne,
        kSecReturnData as String: true,
        kSecUseAuthenticationContext as String: context,
    ]
    var item: CFTypeRef?
    // A file-based keychain: the same, through the legacy switch.
    guard let st = withoutKeychainUI({ copy(query as CFDictionary, &item) }) else {
        status?.pointee = errSecUnimplemented
        return 0
    }
    status?.pointee = st
    guard st == errSecSuccess else { return 0 }
    guard let data = item as? Data,
          let p = malloc(max(data.count, 1))?.assumingMemoryBound(to: UInt8.self)
    else {
        status?.pointee = errSecAllocate
        return 0
    }
    data.copyBytes(to: p, count: data.count)
    out?.pointee = p
    len?.pointee = data.count
    return 1
}

/// Copies the generic password `service` / `account` into a malloc'd
/// buffer (`*out`, `*len`); Rust wipes it and frees it with `od_free`.
/// Returns 1 found, else 0 with the reason in `*status` (an OSStatus, which
/// Rust sorts into missing, needs approval and failed).
@_cdecl("od_keychain_find")
public func od_keychain_find(
    _ service: UnsafePointer<CChar>?,
    _ account: UnsafePointer<CChar>?,
    _ out: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>?,
    _ len: UnsafeMutablePointer<Int>?,
    _ status: UnsafeMutablePointer<Int32>?
) -> Int32 {
    findGenericPassword(service, account, out, len, status, copy: SecItemCopyMatching)
}

/// Test hook: a lookup down the same path, with a stand-in for
/// `SecItemCopyMatching` that reads the switch and finds nothing. No
/// keychain is touched. Returns -1 without the switch, else bits: 1 if
/// interaction was off during the lookup, 2 if it was back as before
/// afterwards, 4 if a lookup that began with it already off left it off,
/// 8 if the lookup reported the stand-in's "not found".
@_cdecl("od_test_keychain_ui_guard")
public func od_test_keychain_ui_guard() -> Int32 {
    guard let legacy = legacyInteraction else { return -1 }
    keychainLookups.lock()
    defer { keychainLookups.unlock() }
    func allowed() -> Bool? {
        var now: DarwinBoolean = false
        return legacy.get(&now) == errSecSuccess ? now.boolValue : nil
    }
    guard let before = allowed() else { return -1 }
    var during: Bool?
    let probe: CopyMatching = { _, _ in
        during = allowed()
        return errSecItemNotFound
    }
    var status: Int32 = 0
    var bits: Int32 = 0
    let found = findGenericPassword("dev.deskmage.app.test", "probe", nil, nil, &status, copy: probe)
    if during == false { bits |= 1 }
    if allowed() == before { bits |= 2 }
    if found == 0 && status == errSecItemNotFound { bits |= 8 }
    // As if the host had already turned it off.
    _ = legacy.set(false)
    _ = findGenericPassword("dev.deskmage.app.test", "probe", nil, nil, &status, copy: probe)
    if allowed() == false { bits |= 4 }
    _ = legacy.set(DarwinBoolean(before))
    return bits
}

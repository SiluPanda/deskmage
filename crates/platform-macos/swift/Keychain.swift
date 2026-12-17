// Read-only keychain lookups for API keys. Nothing here writes to a
// keychain, and nothing asks the user: an item that would need their
// approval is reported as such (Rust explains how to grant it).

import Foundation
import LocalAuthentication
import Security

/// Copies the generic password `service` / `account` into a malloc'd
/// buffer (`*out`, `*len`); Rust wipes it and frees it with `od_free`.
/// Returns 1 found, 0 no such item, -1 it needs the user's approval, -2
/// another failure (`*status` holds the OSStatus in every case).
@_cdecl("od_keychain_find")
public func od_keychain_find(
    _ service: UnsafePointer<CChar>?,
    _ account: UnsafePointer<CChar>?,
    _ out: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>?,
    _ len: UnsafeMutablePointer<Int>?,
    _ status: UnsafeMutablePointer<Int32>?
) -> Int32 {
    out?.pointee = nil
    len?.pointee = 0
    // Fail instead of prompting.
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
    let st = SecItemCopyMatching(query as CFDictionary, &item)
    status?.pointee = st
    switch st {
    case errSecSuccess:
        guard let data = item as? Data,
              let p = malloc(max(data.count, 1))?.assumingMemoryBound(to: UInt8.self)
        else { return -2 }
        data.copyBytes(to: p, count: data.count)
        out?.pointee = p
        len?.pointee = data.count
        return 1
    case errSecItemNotFound:
        return 0
    case errSecInteractionNotAllowed, errSecAuthFailed, errSecUserCanceled:
        return -1
    default:
        return -2
    }
}

//! Credential Manager, read only: `CredReadW` and nothing else.

#![allow(unsafe_code)]

use opendive_core::platform::{PlatformError, PlatformResult};
use opendive_core::secret::{Secret, SecretStore};
use windows::Win32::Foundation::ERROR_NOT_FOUND;
use windows::Win32::Security::Credentials::{CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW};
use windows::core::HSTRING;
use zeroize::Zeroize;

use crate::cred::{decode_blob, target};

/// API keys in the Windows Credential Manager ([`crate::cred`]).
#[derive(Clone, Copy, Debug, Default)]
pub struct CredentialManager;

impl SecretStore for CredentialManager {
    fn find(&self, service: &str, account: &str) -> PlatformResult<Option<Secret>> {
        let name = HSTRING::from(target(service, account));
        let mut cred: *mut CREDENTIALW = core::ptr::null_mut();
        // SAFETY: `name` is a NUL-terminated wide string that outlives the
        // call; `cred` receives a buffer Windows allocates, freed below.
        let read = unsafe { CredReadW(&name, CRED_TYPE_GENERIC, None, &mut cred) };
        if let Err(e) = read {
            return if e.code() == ERROR_NOT_FOUND.to_hresult() {
                Ok(None)
            } else {
                Err(PlatformError::Backend(format!("Credential Manager: {e}")))
            };
        }
        // SAFETY: CredReadW succeeded, so `cred` points to a CREDENTIALW
        // whose blob is `CredentialBlobSize` bytes (or null), all owned by
        // this process until CredFree. The bytes are copied, the original
        // wiped, and the buffer freed exactly once.
        unsafe {
            let c = &*cred;
            let blob: &mut [u8] = if c.CredentialBlob.is_null() || c.CredentialBlobSize == 0 {
                &mut []
            } else {
                std::slice::from_raw_parts_mut(c.CredentialBlob, c.CredentialBlobSize as usize)
            };
            let secret = decode_blob(blob);
            blob.zeroize();
            CredFree(cred as *const core::ffi::c_void);
            Ok(secret)
        }
    }
}

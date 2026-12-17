//! The macOS keychain as a read-only [`SecretStore`] for API keys.
//!
//! Keys are generic passwords under the service
//! [`KEYCHAIN_SERVICE`](opendive_core::secret::KEYCHAIN_SERVICE), one
//! account per provider. Users store one with
//! `security add-generic-password -s dev.opendive.app -a gemini -w`: with
//! no value after `-w`, `security` asks for the key, so it stays out of
//! shell history. opendive only reads keys, never with a prompt, and wipes
//! every copy it makes.

use opendive_core::platform::{PlatformError, PlatformResult};
use opendive_core::secret::{Secret, SecretStore};
use zeroize::Zeroize;

use crate::ffi::{self, KeychainFind};

/// The user's keychains, read-only.
#[derive(Clone, Copy, Debug, Default)]
pub struct MacKeychain;

impl SecretStore for MacKeychain {
    fn find(&self, service: &str, account: &str) -> PlatformResult<Option<Secret>> {
        match ffi::keychain_find(service, account) {
            KeychainFind::Found(bytes) => match String::from_utf8(bytes) {
                Ok(s) => Ok(Secret::new(s)),
                Err(e) => {
                    e.into_bytes().zeroize();
                    Err(PlatformError::Backend(format!(
                        "the keychain item {service} / {account} is not text"
                    )))
                }
            },
            KeychainFind::Missing => Ok(None),
            KeychainFind::NeedsApproval => Err(PlatformError::PermissionDenied(format!(
                "the keychain item {service} / {account} needs your approval before opendive \
                 can read it: allow opendive in Keychain Access, or store the key again with \
                 `security add-generic-password -U -s {service} -a {account} -w`"
            ))),
            KeychainFind::Failed(status) => Err(PlatformError::Backend(format!(
                "keychain lookup of {service} / {account} failed (OSStatus {status})"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Read-only, and for an item that cannot exist: nothing is written
    /// and nothing can prompt.
    #[test]
    fn a_missing_key_is_none_without_any_prompt() {
        let account = format!("opendive-test-absent-{}", std::process::id());
        let found = MacKeychain.find("dev.opendive.app.test", &account).unwrap();
        assert!(found.is_none());
    }
}

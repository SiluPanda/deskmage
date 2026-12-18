//! The macOS keychain as a read-only [`SecretStore`] for API keys.
//!
//! Keys are generic passwords under the service
//! [`KEYCHAIN_SERVICE`](opendive_core::secret::KEYCHAIN_SERVICE), one
//! account per provider. Users store one with
//! `security add-generic-password -s dev.opendive.app -a gemini -T /path/to/opendive -w`
//! ([`store_command`] spells it out for the running program): with no
//! value after `-w`, `security` asks for the key, so it stays out of shell
//! history, and `-T` puts opendive on the item's access list. Without it
//! the item trusts only `security`, and opendive would need the user's
//! approval to read it.
//!
//! opendive only reads keys, and never with a prompt: the bridge refuses
//! the data protection keychain's prompts with an `LAContext` that allows
//! no interaction, and a file-based keychain's (the login keychain's) by
//! turning keychain user interaction off for the length of the lookup. An
//! item that needs approval is reported, with how to grant it. Every copy
//! opendive makes is wiped.

use opendive_core::platform::{PlatformError, PlatformResult};
use opendive_core::secret::{Secret, SecretStore};
use zeroize::Zeroize;

use crate::ffi::{self, KEYCHAIN_UNGUARDED, KeychainFind};

/// The user's keychains, read-only.
#[derive(Clone, Copy, Debug, Default)]
pub struct MacKeychain;

/// `path` as one shell word.
fn shell_word(path: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-+:@%".contains(c);
    if !path.is_empty() && path.chars().all(plain) {
        path.to_string()
    } else {
        format!("'{}'", path.replace('\'', r"'\''"))
    }
}

/// This program's path, for an access list.
fn this_program() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.to_str().map(shell_word))
        .unwrap_or_else(|| "/path/to/opendive".into())
}

/// The command that stores a key opendive (this very program) may read
/// without asking: `security` asks for the key itself.
pub fn store_command(service: &str, account: &str) -> String {
    format!(
        "security add-generic-password -s {service} -a {account} -T {} -w",
        this_program()
    )
}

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
                 can read it, and opendive never asks: add {} to the item's Access Control in \
                 Keychain Access, or store the key again with \
                 `security delete-generic-password -s {service} -a {account}` and then `{}`",
                this_program(),
                store_command(service, account)
            ))),
            KeychainFind::Failed(KEYCHAIN_UNGUARDED) => Err(PlatformError::Unsupported(format!(
                "this macOS offers no way to read the keychain item {service} / {account} \
                 without risking a prompt, so opendive does not look: give the key in the \
                 environment instead"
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

    #[test]
    fn the_store_command_puts_this_program_on_the_access_list() {
        let cmd = store_command("dev.opendive.app", "gemini");
        let exe = std::env::current_exe().unwrap();
        assert!(
            cmd.starts_with("security add-generic-password -s dev.opendive.app -a gemini -T "),
            "{cmd}"
        );
        assert!(cmd.contains(exe.to_str().unwrap()), "{cmd}");
        assert!(cmd.ends_with(" -w"), "{cmd}");
        assert_eq!(
            shell_word("/usr/local/bin/opendive"),
            "/usr/local/bin/opendive"
        );
        assert_eq!(
            shell_word("/Users/a b/it's/opendive"),
            r"'/Users/a b/it'\''s/opendive'"
        );
    }
}

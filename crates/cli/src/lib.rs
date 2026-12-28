//! The `deskmage` command-line interface, as a library so every command is
//! testable. `app.rs` parses the arguments, `main.rs` only starts it.

#![forbid(unsafe_code)]

pub mod app;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
pub mod bar;
pub mod check;
// The daemon and the MCP bridge talk over a Unix socket, or a named pipe
// on Windows.
#[cfg(unix)]
pub mod daemon;
#[cfg(windows)]
#[path = "daemon_windows.rs"]
pub mod daemon;
pub mod decider;
pub mod demo;
pub mod doctor;
pub mod inspect;
#[cfg(any(unix, windows))]
pub mod mcp;
pub mod models;
#[cfg(target_os = "macos")]
pub mod native;
#[cfg(target_os = "linux")]
#[path = "native_linux.rs"]
pub mod native;
#[cfg(windows)]
#[path = "native_windows.rs"]
pub mod native;
pub mod playbook;
#[cfg(any(unix, windows))]
mod retry;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
pub mod session;
pub mod signals;
pub mod task;
pub mod told;
pub mod voice;

use deskmage_core::action::ExecMode;
use deskmage_core::secret::SecretStore;

/// The OS keychain, read-only, where deskmage has one (macOS: the login
/// keychain; Linux: the Secret Service; Windows: Credential Manager).
pub fn keychain() -> Option<&'static dyn SecretStore> {
    #[cfg(target_os = "macos")]
    return Some(&deskmage_platform_macos::keychain::MacKeychain);
    #[cfg(target_os = "linux")]
    return Some(&deskmage_platform_linux::secret::SecretService);
    #[cfg(windows)]
    return Some(&deskmage_platform_win::CredentialManager);
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    None
}

/// A command that stores `account`'s key where [`keychain`] reads it. Each
/// asks for the key itself, which keeps it out of shell history.
pub fn store_key_command(account: &str) -> String {
    use deskmage_core::secret::KEYCHAIN_SERVICE;
    // macOS: `-T` puts this program on the item's access list, or reading
    // it would need the user's approval.
    #[cfg(target_os = "macos")]
    return deskmage_platform_macos::keychain::store_command(KEYCHAIN_SERVICE, account);
    #[cfg(target_os = "linux")]
    return format!(
        "secret-tool store --label=\"deskmage {account}\" service {KEYCHAIN_SERVICE} account {account}"
    );
    #[cfg(windows)]
    return format!("cmdkey /generic:{KEYCHAIN_SERVICE}/{account} /user:{account} /pass");
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    format!("(no keychain here; {KEYCHAIN_SERVICE} / {account} cannot be stored)")
}

/// Parse an execution mode name (`background`, `auto`, `drive`, `guide`,
/// `dry_run` or `dry-run`).
pub fn parse_mode(s: &str) -> Result<ExecMode, String> {
    serde_json::from_value(serde_json::Value::String(s.replace('-', "_"))).map_err(|_| {
        format!("unknown mode {s:?} (expected background, auto, drive, guide or dry-run)")
    })
}

pub fn mode_name(m: ExecMode) -> &'static str {
    match m {
        ExecMode::Background => "background",
        ExecMode::Drive => "drive",
        ExecMode::Auto => "auto",
        ExecMode::Guide => "guide",
        ExecMode::DryRun => "dry-run",
    }
}

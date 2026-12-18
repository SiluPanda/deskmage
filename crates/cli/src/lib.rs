//! The `opendive` command-line interface, as a library so every command is
//! testable. `main.rs` only parses arguments.

#![forbid(unsafe_code)]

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
pub mod voice;

use opendive_core::action::ExecMode;
use opendive_core::secret::SecretStore;

/// The OS keychain, read-only, where opendive has one (macOS: the login
/// keychain; Linux: the Secret Service; Windows: Credential Manager).
pub fn keychain() -> Option<&'static dyn SecretStore> {
    #[cfg(target_os = "macos")]
    return Some(&opendive_platform_macos::keychain::MacKeychain);
    #[cfg(target_os = "linux")]
    return Some(&opendive_platform_linux::secret::SecretService);
    #[cfg(windows)]
    return Some(&opendive_platform_win::CredentialManager);
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    None
}

/// Parse an execution mode name (`background`, `drive`, `guide`, `dry_run`
/// or `dry-run`).
pub fn parse_mode(s: &str) -> Result<ExecMode, String> {
    serde_json::from_value(serde_json::Value::String(s.replace('-', "_")))
        .map_err(|_| format!("unknown mode {s:?} (expected background, drive, guide or dry-run)"))
}

pub fn mode_name(m: ExecMode) -> &'static str {
    match m {
        ExecMode::Background => "background",
        ExecMode::Drive => "drive",
        ExecMode::Guide => "guide",
        ExecMode::DryRun => "dry-run",
    }
}

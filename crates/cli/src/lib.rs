//! The `opendive` command-line interface, as a library so every command is
//! testable. `main.rs` only parses arguments.

#![forbid(unsafe_code)]

pub mod check;
pub mod daemon;
pub mod doctor;
pub mod inspect;
pub mod mcp;
#[cfg(target_os = "macos")]
pub mod native;

use opendive_core::action::ExecMode;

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

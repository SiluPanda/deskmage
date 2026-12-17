//! `opendive doctor`: what this machine can do, and what is missing.

use opendive_bench::report::Environment;
use opendive_core::geometry::DisplayInfo;
use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
pub struct PermissionStatus {
    pub name: &'static str,
    pub granted: bool,
    /// Where the user grants it.
    pub grant_in: &'static str,
}

#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub version: &'static str,
    pub protocol: String,
    pub machine: String,
    pub os: String,
    pub permissions: Vec<PermissionStatus>,
    /// The default sound output is muted (`None`: unknown, or no mute
    /// control). Read only.
    pub sound_muted: Option<bool>,
    pub displays: Vec<DisplayInfo>,
    /// Chromium-family browsers found (candidates for the CDP fast path).
    pub browsers: Vec<&'static str>,
    pub notes: Vec<String>,
}

const CHROMIUM_BROWSERS: &[(&str, &str)] = &[
    ("Google Chrome", "Google Chrome.app"),
    ("Chromium", "Chromium.app"),
    ("Arc", "Arc.app"),
    ("Microsoft Edge", "Microsoft Edge.app"),
    ("Brave", "Brave Browser.app"),
    ("Vivaldi", "Vivaldi.app"),
];

pub fn gather() -> Report {
    gather_with(Environment::detect())
}

/// [`gather`] with the toolchain/OS facts supplied (`Environment::detect`
/// spawns `sysctl`, `sw_vers` and `rustc`).
pub fn gather_with(env: Environment) -> Report {
    let mut notes = Vec::new();
    #[allow(unused_mut)]
    let mut permissions = Vec::new();
    #[allow(unused_mut)]
    let mut displays = Vec::new();
    #[cfg(not(target_os = "macos"))]
    let sound_muted = None;
    #[cfg(target_os = "macos")]
    let sound_muted;
    #[cfg(target_os = "macos")]
    {
        use opendive_core::platform::{MicAccess, PlatformAudio};
        use opendive_platform_macos::{audio::MacAudio, system};
        let p = system::Permissions::current();
        let audio = MacAudio::new();
        let mic = audio.microphone_access();
        for (name, granted, grant_in) in [
            (
                "Accessibility",
                p.accessibility,
                "Privacy & Security › Accessibility",
            ),
            (
                "Screen Recording",
                p.screen_recording,
                "Privacy & Security › Screen & System Audio Recording",
            ),
            (
                "Input Monitoring",
                p.input_monitoring,
                "Privacy & Security › Input Monitoring",
            ),
            (
                "Synthetic input",
                p.post_events,
                "Privacy & Security › Accessibility",
            ),
            (
                "Microphone",
                mic == MicAccess::Granted,
                if mic == MicAccess::NotDetermined {
                    "asked the first time voice mode starts"
                } else {
                    "Privacy & Security › Microphone"
                },
            ),
        ] {
            permissions.push(PermissionStatus {
                name,
                granted,
                grant_in,
            });
        }
        match system::displays() {
            Ok(d) => displays = d,
            Err(e) => notes.push(format!("could not list displays: {e}")),
        }
        sound_muted = audio.output_muted().ok();
        if sound_muted == Some(true) {
            notes.push("the sound output is muted: spoken replies will not be heard".into());
        }
    }
    #[cfg(not(target_os = "macos"))]
    notes.push("this platform's backend lands in Phase 4; only --sim works here".into());

    if permissions.iter().any(|p| !p.granted) {
        notes.push(
            "permissions are granted to the app that launches opendive (e.g. your terminal)".into(),
        );
    }
    if let Some(max) = displays.iter().map(|d| d.max_fps).max()
        && max < 120
    {
        notes.push(format!(
            "no 120 Hz panel: the overlay renders at this display's maximum of {max} Hz"
        ));
    }
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let browsers: Vec<&'static str> = CHROMIUM_BROWSERS
        .iter()
        .filter(|(_, app)| {
            std::path::Path::new("/Applications").join(app).exists()
                || home
                    .as_ref()
                    .is_some_and(|h| h.join("Applications").join(app).exists())
        })
        .map(|(name, _)| *name)
        .collect();
    if browsers.is_empty() {
        notes.push(
            "no Chromium-family browser found: the browser fast path (Phase 1) needs one".into(),
        );
    }
    let v = opendive_core::protocol::ProtocolVersion::CURRENT;
    Report {
        version: opendive_core::VERSION,
        protocol: format!("{}.{}", v.major, v.minor),
        machine: env.machine,
        os: env.os,
        permissions,
        sound_muted,
        displays,
        browsers,
        notes,
    }
}

pub fn render(r: &Report) -> String {
    let mut out = format!(
        "opendive {} (protocol {})\n{} · {}\n",
        r.version, r.protocol, r.machine, r.os
    );
    if !r.permissions.is_empty() {
        out.push_str("\npermissions\n");
        for p in &r.permissions {
            let mark = if p.granted { "ok     " } else { "MISSING" };
            out.push_str(&format!(
                "  {mark} {:<17}{}\n",
                p.name,
                if p.granted { "" } else { p.grant_in }
            ));
        }
    }
    if !r.displays.is_empty() {
        out.push_str("\ndisplays\n");
        for (i, d) in r.displays.iter().enumerate() {
            let main = if i == 0 { " (main)" } else { "" };
            out.push_str(&format!(
                "  #{} {}×{} pt @{}x, up to {} Hz{main}\n",
                d.id, d.frame.w, d.frame.h, d.scale, d.max_fps
            ));
        }
    }
    out.push_str(&format!(
        "\nbrowsers\n  {}\n",
        if r.browsers.is_empty() {
            "none found".to_string()
        } else {
            r.browsers.join(", ")
        }
    ));
    if !r.notes.is_empty() {
        out.push_str("\nnotes\n");
        for n in &r.notes {
            out.push_str(&format!("  - {n}\n"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_reflects_the_machine() {
        // No child processes here: a fork while another test has a socket
        // open would hold that socket for the fork→exec window. The binary
        // test covers `gather()` itself.
        let env = Environment {
            machine: "Test Mac".into(),
            os: "macOS 26.0".into(),
            rustc: "rustc 1.100.1".into(),
            profile: "debug",
            date: "2026-12-16".into(),
        };
        let r = gather_with(env);
        assert_eq!(
            (r.machine.as_str(), r.os.as_str()),
            ("Test Mac", "macOS 26.0")
        );
        assert_eq!(r.version, opendive_core::VERSION);
        if cfg!(target_os = "macos") {
            assert_eq!(r.permissions.len(), 5);
            assert_eq!(r.permissions[4].name, "Microphone");
            assert!(!r.displays.is_empty());
        }
        let text = render(&r);
        assert!(text.starts_with(&format!("opendive {}", r.version)));
        let json = serde_json::to_value(&r).unwrap();
        assert!(json["permissions"].is_array() && json["notes"].is_array());
    }
}

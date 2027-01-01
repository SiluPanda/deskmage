//! `deskmage doctor`: what this machine can do, and what is missing.

use std::path::PathBuf;

use deskmage_bench::report::Environment;
use deskmage_core::geometry::DisplayInfo;
use deskmage_core::secret::{KEYCHAIN_SERVICE, KeySource, Provider, SecretStore, find_key};
use serde::Serialize;

use crate::models::{self, Installed};

#[derive(Clone, Debug, Serialize)]
pub struct PermissionStatus {
    pub name: &'static str,
    pub granted: bool,
    /// Where the user grants it (what to do when it is missing).
    pub grant_in: &'static str,
    /// What was found, where the backend says.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub found: Option<String>,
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
    /// The models on this computer, and the program that runs them.
    pub local_models: Installed,
    /// Where each model provider's API key is (never the key).
    pub keys: Vec<KeyStatus>,
    pub notes: Vec<String>,
}

/// Where a model provider's API key is. Never the key itself.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct KeyStatus {
    pub provider: Provider,
    /// `None`: no key.
    pub found: Option<KeySource>,
    /// Why a key could not be read, such as a keychain item that needs the
    /// user's approval.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// Where each provider's key is: `env`, then `store`. A key that is read
/// is wiped at once; only where it came from is kept.
pub fn key_statuses(
    env: impl Fn(&str) -> Option<String>,
    store: Option<&dyn SecretStore>,
) -> Vec<KeyStatus> {
    Provider::ALL
        .iter()
        .map(|&provider| match find_key(provider, &env, store) {
            Ok(found) => KeyStatus {
                provider,
                found: found.map(|(_, from)| from),
                problem: None,
            },
            Err(e) => KeyStatus {
                provider,
                found: None,
                problem: Some(e.to_string()),
            },
        })
        .collect()
}

const CHROMIUM_BROWSERS: &[(&str, &str)] = &[
    ("Google Chrome", "Google Chrome.app"),
    ("Chromium", "Chromium.app"),
    ("Arc", "Arc.app"),
    ("Microsoft Edge", "Microsoft Edge.app"),
    ("Brave", "Brave Browser.app"),
    ("Vivaldi", "Vivaldi.app"),
];

/// Chromium-family browsers on this machine: apps on macOS, programs on
/// `PATH` elsewhere, and on Windows where their installers put them.
fn installed_browsers() -> Vec<&'static str> {
    if cfg!(target_os = "macos") {
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        return CHROMIUM_BROWSERS
            .iter()
            .filter(|(_, app)| {
                std::path::Path::new("/Applications").join(app).exists()
                    || home
                        .as_ref()
                        .is_some_and(|h| h.join("Applications").join(app).exists())
            })
            .map(|(name, _)| *name)
            .collect();
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let on_path = |exe: &str| {
        std::env::split_paths(&path)
            .any(|d| d.join(exe).is_file() || d.join(format!("{exe}.exe")).is_file())
    };
    let mut out: Vec<&'static str> = Vec::new();
    for (name, exes) in CHROMIUM_PROGRAMS {
        if exes.iter().any(|e| on_path(e)) && !out.contains(name) {
            out.push(name);
        }
    }
    let folders = ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"];
    let folders = folders.into_iter().filter_map(std::env::var_os);
    for name in browsers_below(folders.map(PathBuf::from)) {
        if !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

/// The browsers that Windows' installers have put below `folders`: they add
/// nothing to `PATH`.
fn browsers_below(folders: impl Iterator<Item = PathBuf>) -> Vec<&'static str> {
    let folders: Vec<PathBuf> = folders.collect();
    CHROMIUM_FOLDERS
        .iter()
        .filter(|(_, exe)| folders.iter().any(|f| f.join(exe).is_file()))
        .map(|(name, _)| *name)
        .collect()
}

/// Chromium-family browsers below `Program Files`, or for one user below
/// `LOCALAPPDATA`.
const CHROMIUM_FOLDERS: &[(&str, &str)] = &[
    ("Google Chrome", "Google/Chrome/Application/chrome.exe"),
    ("Chromium", "Chromium/Application/chrome.exe"),
    ("Microsoft Edge", "Microsoft/Edge/Application/msedge.exe"),
    ("Brave", "BraveSoftware/Brave-Browser/Application/brave.exe"),
    ("Vivaldi", "Vivaldi/Application/vivaldi.exe"),
];

/// Chromium-family browsers by program name, for Linux (and Windows,
/// where one is on `PATH`).
const CHROMIUM_PROGRAMS: &[(&str, &[&str])] = &[
    (
        "Google Chrome",
        &["google-chrome", "google-chrome-stable", "chrome"],
    ),
    ("Chromium", &["chromium", "chromium-browser"]),
    (
        "Microsoft Edge",
        &["microsoft-edge", "microsoft-edge-stable", "msedge"],
    ),
    ("Brave", &["brave-browser", "brave"]),
    ("Vivaldi", &["vivaldi", "vivaldi-stable"]),
];

pub fn gather() -> Report {
    gather_with(
        Environment::detect(),
        key_statuses(deskmage_core::secret::process_env, crate::keychain()),
        models::store()
            .map(|s| models::installed(&s))
            .unwrap_or_default(),
    )
}

/// [`gather`] with the toolchain/OS facts, the keys and the models
/// supplied (`Environment::detect` spawns `sysctl`, `sw_vers` and `rustc`).
pub fn gather_with(env: Environment, keys: Vec<KeyStatus>, local_models: Installed) -> Report {
    let mut notes = Vec::new();
    #[allow(unused_mut)]
    let mut permissions: Vec<PermissionStatus> = Vec::new();
    #[allow(unused_mut)]
    let mut displays: Vec<DisplayInfo> = Vec::new();
    #[cfg(not(any(target_os = "macos", windows)))]
    let sound_muted = None;
    #[cfg(any(target_os = "macos", windows))]
    let sound_muted;
    #[cfg(target_os = "macos")]
    {
        use deskmage_core::platform::{MicAccess, PlatformAudio};
        use deskmage_platform_macos::{audio::MacAudio, system};
        let p = system::Permissions::current();
        let audio = MacAudio::new();
        let mic = audio.microphone_access();
        let speech = audio.speech_access().map(|speech| {
            (
                "Speech Recognition",
                speech == MicAccess::Granted,
                if speech == MicAccess::NotDetermined {
                    "asked the first time you hold ⌃⌥Space to talk to the app"
                } else {
                    "Privacy & Security › Speech Recognition"
                },
            )
        });
        for (name, granted, grant_in) in [
            (
                "Accessibility",
                p.accessibility,
                system::accessibility_pane(),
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
                system::accessibility_pane(),
            ),
            (
                "Microphone",
                mic == MicAccess::Granted,
                if mic == MicAccess::NotDetermined {
                    "asked the first time voice mode or hold-to-talk starts"
                } else {
                    "Privacy & Security › Microphone"
                },
            ),
        ]
        .into_iter()
        .chain(speech)
        {
            permissions.push(PermissionStatus {
                name,
                granted,
                grant_in,
                found: None,
            });
        }
        notes.extend(p.advice().map(str::to_string));
        match system::displays() {
            Ok(d) => displays = d,
            Err(e) => notes.push(format!("could not list displays: {e}")),
        }
        sound_muted = audio.output_muted().ok();
        if sound_muted == Some(true) {
            notes.push("the sound output is muted: spoken replies will not be heard".into());
        }
    }
    #[cfg(target_os = "linux")]
    {
        use deskmage_platform_linux::doctor::{Facts, displays as x11_displays, judge};
        for c in judge(&Facts::gather()) {
            permissions.push(PermissionStatus {
                name: c.name,
                granted: c.ok,
                grant_in: c.fix,
                found: Some(c.found),
            });
        }
        displays.extend(x11_displays());
        if displays.is_empty() {
            notes.push(
                "no X display to list the screens: on Wayland the portal shares them when a \
                 session starts"
                    .into(),
            );
        }
    }
    #[cfg(windows)]
    {
        use deskmage_core::platform::PlatformAudio;
        use deskmage_platform_win::{WasapiAudio, displays as win_displays, doctor::judge, gather};
        for c in judge(&gather()) {
            permissions.push(PermissionStatus {
                name: c.name,
                granted: c.ok,
                grant_in: c.fix,
                found: Some(c.found),
            });
        }
        match win_displays() {
            Ok(d) => displays = d,
            Err(e) => notes.push(format!("could not list displays: {e}")),
        }
        sound_muted = WasapiAudio.output_muted().ok();
        if sound_muted == Some(true) {
            notes.push("the sound output is muted: spoken replies will not be heard".into());
        }
        notes.push(
            "deskmage has run on virtual machines with Windows 11 and Windows Server 2025 so far: \
             please report what goes wrong on yours"
                .into(),
        );
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    notes.push("this platform has no native backend; only --sim works here".into());

    #[cfg(target_os = "macos")]
    if permissions.iter().any(|p| !p.granted) {
        notes.push(
            "permissions are granted to the app that launches deskmage (e.g. your terminal)".into(),
        );
    }
    if let Some(max) = displays.iter().map(|d| d.max_fps).max()
        && max < 120
    {
        notes.push(format!(
            "no 120 Hz panel: the overlay renders at this display's maximum of {max} Hz"
        ));
    }
    let browsers = installed_browsers();
    if browsers.is_empty() {
        notes.push(
            "no Chromium-family browser found: the browser fast path (Phase 1) needs one".into(),
        );
    }
    let live = [Provider::Gemini, Provider::OpenAi];
    if !keys
        .iter()
        .any(|k| live.contains(&k.provider) && k.found.is_some())
    {
        notes.push("no Gemini or OpenAI key: `deskmage voice` needs one (see `model keys`)".into());
    }
    let v = deskmage_core::protocol::ProtocolVersion::CURRENT;
    Report {
        version: deskmage_core::VERSION,
        protocol: format!("{}.{}", v.major, v.minor),
        machine: env.machine,
        os: env.os,
        permissions,
        sound_muted,
        displays,
        browsers,
        local_models,
        keys,
        notes,
    }
}

pub fn render(r: &Report) -> String {
    let mut out = format!(
        "deskmage {} (protocol {})\n{} · {}\n",
        r.version, r.protocol, r.machine, r.os
    );
    if !r.permissions.is_empty() {
        out.push_str("\npermissions\n");
        for p in &r.permissions {
            let mark = if p.granted { "ok     " } else { "MISSING" };
            let mut detail = p.found.clone().unwrap_or_default();
            if !p.granted {
                if !detail.is_empty() {
                    detail.push_str("; ");
                }
                detail.push_str(p.grant_in);
            }
            out.push_str(format!("  {mark} {:<17}{detail}", p.name).trim_end());
            out.push('\n');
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
    let local = &r.local_models;
    let planning = match local.planning {
        Some(id) => match &local.newer {
            Some(newer) => format!("{id}\n            {newer}"),
            None => id.to_string(),
        },
        None => format!(
            "none{}",
            models::get_planner()
                .map(|g| format!(": {g}"))
                .unwrap_or_default()
        ),
    };
    let grounding = if local.grounding.is_empty() {
        "none".into()
    } else {
        local.grounding.join(", ")
    };
    out.push_str(&format!(
        "\nlocal models (`deskmage models`)\n  planning  {planning}\n  grounding {grounding}\n"
    ));
    let any = local.planning.is_some() || !local.grounding.is_empty();
    match &local.llama_server {
        Some(p) => {
            out.push_str(&format!("  run by    {}\n", p.display()));
            if let Some(first) = local.needed_first {
                out.push_str(&format!("            MISSING: {first}\n"));
            }
        }
        None if any => out.push_str("  run by    MISSING: llama-server (`deskmage models`)\n"),
        None => {}
    }
    if !r.keys.is_empty() {
        out.push_str("\nmodel keys (never shown)\n");
        for k in &r.keys {
            let id = k.provider.id();
            let at = match (&k.found, &k.problem) {
                (Some(KeySource::Env(var)), _) => (*var).to_string(),
                (Some(KeySource::Keychain), _) => {
                    format!("keychain ({KEYCHAIN_SERVICE} / {id})")
                }
                (None, Some(p)) => format!("unreadable: {p}"),
                (None, None) => format!(
                    "none: set {}, or add the keychain item {KEYCHAIN_SERVICE} / {id}",
                    k.provider.env_vars().join(" or ")
                ),
            };
            out.push_str(&format!("  {id:<10}{at}\n"));
        }
    }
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
    fn browsers_are_found_where_windows_installs_them() {
        let (all, mine) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let install = |dir: &tempfile::TempDir, exe: &str| {
            let exe = dir.path().join(exe);
            std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
            std::fs::write(exe, "").unwrap();
        };
        let found = || browsers_below([&all, &mine].map(|d| d.path().into()).into_iter());
        assert!(found().is_empty());
        install(&all, "Microsoft/Edge/Application/msedge.exe");
        install(&mine, "Google/Chrome/Application/chrome.exe");
        // A folder left behind by an uninstaller is no browser.
        std::fs::create_dir_all(all.path().join("Vivaldi/Application")).unwrap();
        assert_eq!(found(), ["Google Chrome", "Microsoft Edge"]);
    }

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
        let keys = vec![KeyStatus {
            provider: Provider::Gemini,
            found: Some(KeySource::Env("GEMINI_API_KEY")),
            problem: None,
        }];
        let local = Installed {
            planning: Some("tiny"),
            newer: Some("there is a newer version".into()),
            grounding: Vec::new(),
            llama_server: Some("/opt/llama-server".into()),
            needed_first: Some("it needs the C++ runtime"),
        };
        let r = gather_with(env, keys, local);
        assert_eq!(
            (r.machine.as_str(), r.os.as_str()),
            ("Test Mac", "macOS 26.0")
        );
        assert_eq!(r.version, deskmage_core::VERSION);
        if cfg!(target_os = "macos") {
            let names: Vec<&str> = r.permissions.iter().map(|p| p.name).collect();
            assert_eq!(names[4], "Microphone");
            // Not needed any more from macOS 26 on.
            assert!(names[5..].iter().all(|n| *n == "Speech Recognition"));
            assert!(!r.displays.is_empty());
        }
        let text = render(&r);
        assert!(text.starts_with(&format!("deskmage {}", r.version)));
        let json = serde_json::to_value(&r).unwrap();
        assert!(json["permissions"].is_array() && json["notes"].is_array());
        assert!(text.contains("gemini    GEMINI_API_KEY"), "{text}");
        let planning = "planning  tiny\n            there is a newer version\n  grounding";
        assert!(text.contains(planning), "{text}");
        let run_by = "run by    /opt/llama-server\n            MISSING: it needs the C++ runtime\n";
        assert!(text.contains(run_by), "{text}");
        assert_eq!(json["local_models"]["planning"], "tiny");
    }

    #[test]
    fn keys_are_reported_by_where_they_are_never_by_value() {
        use deskmage_core::platform::{PlatformError, PlatformResult};
        use deskmage_core::secret::Secret;
        struct Store;
        impl SecretStore for Store {
            fn find(&self, _: &str, account: &str) -> PlatformResult<Option<Secret>> {
                match account {
                    "openai" => Ok(Secret::new("sk-from-keychain-9")),
                    "anthropic" => Err(PlatformError::PermissionDenied(
                        "the keychain item needs your approval".into(),
                    )),
                    _ => Ok(None),
                }
            }
        }
        let env = |v: &str| match v {
            "GOOGLE_API_KEY" => Some("g-from-env-7".to_string()),
            "TYPESAFE_API_KEY" => Some("ts-from-env-5".to_string()),
            _ => None,
        };
        let keys = key_statuses(env, Some(&Store));
        let found: Vec<_> = keys.iter().map(|k| k.found.clone()).collect();
        assert_eq!(
            found,
            [
                Some(KeySource::Env("GOOGLE_API_KEY")),
                Some(KeySource::Keychain),
                None,
                Some(KeySource::Env("TYPESAFE_API_KEY")),
            ]
        );
        assert!(keys[2].problem.as_deref().unwrap().contains("approval"));
        let env = Environment {
            machine: "m".into(),
            os: "o".into(),
            rustc: "r".into(),
            profile: "debug",
            date: "d".into(),
        };
        let r = gather_with(env, keys, Installed::default());
        assert!(
            render(&r).contains("planning  none: `deskmage models pull"),
            "{}",
            render(&r)
        );
        let shown = format!("{}{}", render(&r), serde_json::to_string(&r).unwrap());
        for secret in ["g-from-env-7", "sk-from-keychain-9", "ts-from-env-5"] {
            assert!(!shown.contains(secret), "{shown}");
        }
        assert!(shown.contains("GOOGLE_API_KEY") && shown.contains("needs your approval"));
        assert!(
            !r.notes
                .iter()
                .any(|n| n.contains("no Gemini or OpenAI key"))
        );

        let none = key_statuses(|_| None, None);
        assert!(
            none.iter()
                .all(|k| k.found.is_none() && k.problem.is_none())
        );
    }
}

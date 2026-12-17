//! What this Windows machine offers opendive, for `opendive doctor`.
//!
//! [`Facts`] are gathered by looking only: no hook is installed, nothing is
//! captured or recorded, no credential is read. [`judge`] turns them into
//! checks, each with what was found and what to do when it is missing.

use opendive_core::platform::MicAccess;

/// Windows 10 version 2004: windows can be kept out of screen capture.
pub const CAPTURE_EXCLUSION_BUILD: u32 = 19041;

#[derive(Clone, Debug, PartialEq)]
pub struct Facts {
    /// Major, minor, build.
    pub version: Option<(u32, u32, u32)>,
    /// opendive runs as administrator.
    pub elevated: bool,
    /// UI Automation answers (its root element's name).
    pub uia: Result<String, String>,
    /// Desktop Duplication's outputs (their device names).
    pub outputs: Result<Vec<String>, String>,
    /// Languages Windows can recognise text in.
    pub ocr: Result<Vec<String>, String>,
    pub microphone: MicAccess,
    /// The default communications microphone and speaker.
    pub audio: Result<(String, String), String>,
    /// The overlay's font.
    pub font: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub name: &'static str,
    pub ok: bool,
    pub found: String,
    /// What to do when it is not ok.
    pub fix: &'static str,
}

pub fn judge(f: &Facts) -> Vec<Check> {
    let build = f.version.map_or(0, |v| v.2);
    let mut out = vec![Check {
        name: "Windows",
        ok: build >= 17763,
        found: match f.version {
            Some((major, minor, build)) => format!("{major}.{minor} build {build}"),
            None => "unknown version".into(),
        },
        fix: "update to Windows 10 version 1809 or later",
    }];
    out.push(Check {
        name: "Accessibility",
        ok: f.uia.is_ok(),
        found: match &f.uia {
            Ok(root) => format!("UI Automation answers ({root})"),
            Err(e) => format!("UI Automation failed: {e}"),
        },
        fix: "UI Automation is part of Windows: restart, or repair the installation",
    });
    out.push(Check {
        name: "Synthetic input",
        ok: true,
        found: if f.elevated {
            "SendInput, as administrator: it reaches every app".into()
        } else {
            "SendInput: apps running as administrator ignore it (Windows' UIPI)".into()
        },
        fix: "",
    });
    out.push(Check {
        name: "Screen",
        ok: matches!(&f.outputs, Ok(o) if !o.is_empty()),
        found: match &f.outputs {
            Ok(o) if !o.is_empty() => format!("Desktop Duplication: {}", o.join(", ")),
            Ok(_) => "Desktop Duplication found no display".into(),
            Err(e) => format!("Desktop Duplication failed: {e}"),
        },
        fix: "update the display driver; over Remote Desktop, duplication needs a session \
              with a display",
    });
    out.push(Check {
        name: "Text recognition",
        ok: matches!(&f.ocr, Ok(l) if !l.is_empty()),
        found: match &f.ocr {
            Ok(l) if !l.is_empty() => format!("Windows OCR: {}", l.join(", ")),
            Ok(_) => "Windows OCR has no language installed".into(),
            Err(e) => format!("Windows OCR failed: {e}"),
        },
        fix: "add a language with its optical character recognition feature in Settings › \
              Time & language › Language & region",
    });
    out.push(Check {
        name: "Microphone",
        ok: f.microphone == MicAccess::Granted,
        found: match f.microphone {
            MicAccess::Granted => "desktop apps may use the microphone".into(),
            MicAccess::Denied => "turned off for desktop apps".into(),
            MicAccess::Restricted => "turned off for this device by an administrator".into(),
            MicAccess::NotDetermined | MicAccess::Unknown => "access not known".into(),
        },
        fix: "turn on Microphone access and Let desktop apps access your microphone in \
              Settings › Privacy & security › Microphone",
    });
    out.push(Check {
        name: "Voice audio",
        ok: f.audio.is_ok(),
        found: match &f.audio {
            Ok((mic, speaker)) => format!("WASAPI: {mic} → {speaker}"),
            Err(e) => format!("WASAPI: {e}"),
        },
        fix: "connect a microphone and speakers (or a headset) and set them as the default \
              communications devices",
    });
    out.push(Check {
        name: "Overlay",
        ok: f.font.is_some(),
        found: match &f.font {
            Some(font) if build >= CAPTURE_EXCLUSION_BUILD => {
                format!("layered window, kept out of screen capture; font {font}")
            }
            Some(font) => format!("layered window (it shows in screen captures); font {font}"),
            None => "no font found for it".into(),
        },
        fix: "Segoe UI or Arial should be in %WINDIR%\\Fonts: repair the installation",
    });
    out.push(Check {
        name: "Shell sandbox",
        ok: false,
        found: "none on Windows yet".into(),
        fix: "shell commands run unsandboxed in the workspace; each still asks you first",
    });
    out
}

/// The microphone privacy switches (Settings › Privacy & security ›
/// Microphone), from the consent store's `Value` strings: the device's
/// (set by an administrator), the user's, and the user's for desktop apps.
pub fn mic_access(
    device: Option<&str>,
    user: Option<&str>,
    desktop_apps: Option<&str>,
) -> MicAccess {
    let deny = |v: Option<&str>| v.is_some_and(|v| v.eq_ignore_ascii_case("deny"));
    let allow = |v: Option<&str>| v.is_some_and(|v| v.eq_ignore_ascii_case("allow"));
    if deny(device) {
        MicAccess::Restricted
    } else if deny(user) || deny(desktop_apps) {
        MicAccess::Denied
    } else if allow(user) || allow(desktop_apps) {
        MicAccess::Granted
    } else {
        MicAccess::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> Facts {
        Facts {
            version: Some((10, 0, 26100)),
            elevated: false,
            uia: Ok("Desktop 1".into()),
            outputs: Ok(vec!["\\\\.\\DISPLAY1".into()]),
            ocr: Ok(vec!["en-US".into()]),
            microphone: MicAccess::Granted,
            audio: Ok(("Microphone Array".into(), "Speakers".into())),
            font: Some("segoeui.ttf".into()),
        }
    }

    fn check<'a>(checks: &'a [Check], name: &str) -> &'a Check {
        checks.iter().find(|c| c.name == name).unwrap()
    }

    #[test]
    fn a_working_machine_passes_all_but_the_missing_sandbox() {
        let checks = judge(&facts());
        let failing: Vec<_> = checks.iter().filter(|c| !c.ok).map(|c| c.name).collect();
        assert_eq!(failing, ["Shell sandbox"]);
        assert!(
            check(&checks, "Overlay")
                .found
                .contains("kept out of screen capture")
        );
        assert!(check(&checks, "Synthetic input").found.contains("UIPI"));
    }

    #[test]
    fn what_is_missing_says_what_was_found_and_what_to_do() {
        let f = Facts {
            version: Some((10, 0, 18363)),
            uia: Err("CoCreateInstance: class not registered".into()),
            outputs: Ok(vec![]),
            ocr: Ok(vec![]),
            microphone: MicAccess::Denied,
            audio: Err("no default communications microphone".into()),
            font: None,
            ..facts()
        };
        let checks = judge(&f);
        for name in [
            "Accessibility",
            "Screen",
            "Text recognition",
            "Microphone",
            "Voice audio",
            "Overlay",
        ] {
            let c = check(&checks, name);
            assert!(!c.ok && !c.fix.is_empty(), "{c:?}");
        }
        assert!(
            check(&checks, "Accessibility")
                .found
                .contains("class not registered")
        );
        // An older Windows still runs; its overlay shows in captures.
        assert!(check(&checks, "Windows").ok);
        let old = Facts {
            font: Some("arial.ttf".into()),
            ..f
        };
        assert!(
            check(&judge(&old), "Overlay")
                .found
                .contains("shows in screen captures")
        );
        let ancient = Facts {
            version: Some((10, 0, 17134)),
            ..facts()
        };
        assert!(!check(&judge(&ancient), "Windows").ok);
    }

    #[test]
    fn the_microphone_switches_decide_access() {
        use MicAccess::*;
        assert_eq!(mic_access(None, Some("Allow"), Some("Allow")), Granted);
        assert_eq!(mic_access(Some("Allow"), Some("Allow"), None), Granted);
        assert_eq!(mic_access(None, Some("Allow"), Some("Deny")), Denied);
        assert_eq!(mic_access(None, Some("deny"), Some("Allow")), Denied);
        assert_eq!(
            mic_access(Some("Deny"), Some("Allow"), Some("Allow")),
            Restricted
        );
        assert_eq!(mic_access(None, None, None), Unknown);
        assert_eq!(mic_access(None, Some("Prompt"), None), Unknown);
    }
}

//! Where opendive keeps its files, on each operating system.
//!
//! | | home | data (`<sub>` = `playbooks`, `models`) |
//! |---|---|---|
//! | macOS | `$HOME` | `~/Library/Application Support/OpenDive/<sub>` |
//! | Windows | `%USERPROFILE%` | `%LOCALAPPDATA%\OpenDive\<sub>` |
//! | Linux and the rest | `$HOME` | `$XDG_DATA_HOME/opendive/<sub>`, else `~/.local/share/opendive/<sub>` |
//!
//! On Windows the data is local, not roaming: a model is hundreds of
//! megabytes, and a profile that roams would copy it at every sign-in.

use std::ffi::OsString;
use std::path::PathBuf;

/// The operating systems whose conventions differ here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    MacOs,
    Windows,
    /// Linux and the other Unix systems (the XDG conventions).
    Xdg,
}

impl Os {
    /// The system this was built for.
    pub const CURRENT: Os = if cfg!(target_os = "macos") {
        Os::MacOs
    } else if cfg!(windows) {
        Os::Windows
    } else {
        Os::Xdg
    };
}

/// The user's home folder.
pub fn home() -> Option<PathBuf> {
    home_for(Os::CURRENT, |k| std::env::var_os(k))
}

/// opendive's data folder `sub` (e.g. `playbooks`).
pub fn data_dir(sub: &str) -> Option<PathBuf> {
    data_dir_for(Os::CURRENT, sub, |k| std::env::var_os(k))
}

/// [`home`] for `os`, reading the environment through `var`.
pub fn home_for(os: Os, var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let key = if os == Os::Windows {
        "USERPROFILE"
    } else {
        "HOME"
    };
    set(&var, key)
}

/// [`data_dir`] for `os`, reading the environment through `var`.
pub fn data_dir_for(os: Os, sub: &str, var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    match os {
        Os::MacOs => Some(
            home_for(os, &var)?
                .join("Library")
                .join("Application Support")
                .join("OpenDive")
                .join(sub),
        ),
        Os::Windows => {
            let local = set(&var, "LOCALAPPDATA")
                .or_else(|| Some(home_for(os, &var)?.join("AppData").join("Local")))?;
            Some(local.join("OpenDive").join(sub))
        }
        Os::Xdg => {
            let data = set(&var, "XDG_DATA_HOME")
                // The XDG rule: a relative value is ignored. (`has_root`,
                // not `is_absolute`: the same answer on every host.)
                .filter(|d| d.has_root())
                .or_else(|| Some(home_for(os, &var)?.join(".local").join("share")))?;
            Some(data.join("opendive").join(sub))
        }
    }
}

/// A variable's value, unless it is unset or empty.
fn set(var: &impl Fn(&str) -> Option<OsString>, key: &str) -> Option<PathBuf> {
    var(key).filter(|v| !v.is_empty()).map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |k| {
            pairs
                .iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| OsString::from(*v))
        }
    }

    fn shown(p: Option<PathBuf>) -> Option<String> {
        // Joined on this machine, so the separators are this machine's.
        p.map(|p| p.to_string_lossy().replace('\\', "/"))
    }

    #[test]
    fn macos_keeps_data_in_application_support() {
        let e = env(&[("HOME", "/Users/x"), ("XDG_DATA_HOME", "/elsewhere")]);
        assert_eq!(
            shown(data_dir_for(Os::MacOs, "models", &e)).unwrap(),
            "/Users/x/Library/Application Support/OpenDive/models"
        );
        assert_eq!(shown(home_for(Os::MacOs, &e)).unwrap(), "/Users/x");
    }

    #[test]
    fn windows_keeps_data_local_not_roaming_and_finds_home_in_userprofile() {
        let e = env(&[
            ("USERPROFILE", r"C:\Users\x"),
            ("APPDATA", r"C:\Users\x\AppData\Roaming"),
            ("LOCALAPPDATA", r"C:\Users\x\AppData\Local"),
            ("HOME", "/should/not/be/used"),
        ]);
        assert_eq!(
            shown(data_dir_for(Os::Windows, "playbooks", &e)).unwrap(),
            "C:/Users/x/AppData/Local/OpenDive/playbooks"
        );
        assert_eq!(shown(home_for(Os::Windows, &e)).unwrap(), "C:/Users/x");
        // Without LOCALAPPDATA, its usual place in the profile.
        let e = env(&[("USERPROFILE", r"C:\Users\x")]);
        assert_eq!(
            shown(data_dir_for(Os::Windows, "models", &e)).unwrap(),
            "C:/Users/x/AppData/Local/OpenDive/models"
        );
        assert_eq!(data_dir_for(Os::Windows, "models", env(&[])), None);
    }

    #[test]
    fn linux_follows_xdg_and_ignores_an_empty_or_relative_value() {
        let e = env(&[("HOME", "/home/x"), ("XDG_DATA_HOME", "/data")]);
        assert_eq!(
            shown(data_dir_for(Os::Xdg, "models", &e)).unwrap(),
            "/data/opendive/models"
        );
        for xdg in ["", "relative/data"] {
            let vars = [("HOME", "/home/x"), ("XDG_DATA_HOME", xdg)];
            let e = env(&vars);
            assert_eq!(
                shown(data_dir_for(Os::Xdg, "playbooks", &e)).unwrap(),
                "/home/x/.local/share/opendive/playbooks",
                "{xdg:?}"
            );
        }
        assert_eq!(home_for(Os::Xdg, env(&[("HOME", "")])), None);
    }
}

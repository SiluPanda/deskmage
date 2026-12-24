//! Which app a process is, and how to start one by name.
//!
//! An app's identity is what the firewall's app lists name on Linux: the
//! Flatpak application id when it runs in Flatpak (`org.gnome.Nautilus`),
//! otherwise its executable's file name (`gnome-terminal-server`,
//! `keepassxc`).

use std::path::{Path, PathBuf};

/// The identity of process `pid`, read from `/proc`.
pub fn app_identity(pid: u32) -> Option<String> {
    app_identity_in(Path::new("/proc"), pid)
}

pub fn app_identity_in(proc: &Path, pid: u32) -> Option<String> {
    let dir = proc.join(pid.to_string());
    if let Ok(info) = std::fs::read_to_string(dir.join("root/.flatpak-info"))
        && let Some(id) = flatpak_app_id(&info)
    {
        return Some(id);
    }
    if let Ok(exe) = std::fs::read_link(dir.join("exe"))
        && let Some(name) = exe.file_name()
    {
        // A replaced binary reads "name (deleted)".
        let name = name.to_string_lossy();
        let name = name.strip_suffix(" (deleted)").unwrap_or(&name);
        return Some(name.to_string());
    }
    std::fs::read_to_string(dir.join("comm"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// `name` in the `[Application]` group of a `.flatpak-info` file.
pub fn flatpak_app_id(info: &str) -> Option<String> {
    ini_value(info, "Application", "name")
}

/// `key` in `[group]` of a desktop-entry style file (the first one).
pub fn ini_value(text: &str, group: &str, key: &str) -> Option<String> {
    let mut inside = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            inside = line == format!("[{group}]");
            continue;
        }
        if !inside {
            continue;
        }
        if let Some((k, v)) = line.split_once('=')
            && k.trim() == key
        {
            let v = v.trim();
            return (!v.is_empty()).then(|| v.to_string());
        }
    }
    None
}

/// An installed application (a `.desktop` file).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopApp {
    /// The desktop file id (`org.gnome.TextEditor`).
    pub id: String,
    pub name: String,
    pub path: PathBuf,
}

/// The directories applications are installed in, most specific first:
/// `$XDG_DATA_HOME` (or `~/.local/share`), then `$XDG_DATA_DIRS` (or
/// `/usr/local/share:/usr/share`), each with `applications/`.
pub fn application_dirs(env: impl Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    let set = |k: &str| env(k).filter(|v| !v.is_empty());
    let mut dirs = Vec::new();
    match (set("XDG_DATA_HOME"), set("HOME")) {
        (Some(d), _) if Path::new(&d).has_root() => dirs.push(PathBuf::from(d)),
        (_, Some(h)) => dirs.push(Path::new(&h).join(".local/share")),
        _ => {}
    }
    let system = set("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    dirs.extend(
        system
            .split(':')
            .filter(|d| Path::new(d).has_root())
            .map(PathBuf::from),
    );
    // Flatpak's exports, where the session's XDG_DATA_DIRS lacks them.
    if let Some(h) = set("HOME") {
        dirs.push(Path::new(&h).join(".local/share/flatpak/exports/share"));
    }
    dirs.push(PathBuf::from("/var/lib/flatpak/exports/share"));
    let mut seen = std::collections::HashSet::new();
    dirs.into_iter()
        .map(|d| d.join("applications"))
        .filter(|d| seen.insert(d.clone()))
        .collect()
}

/// The visible app named `query` (its desktop id, or its `Name`, any
/// case) among the `.desktop` files in `dirs`. An exact id wins over a
/// name.
pub fn find_desktop_app(dirs: &[PathBuf], query: &str) -> Option<DesktopApp> {
    let q = query.trim().to_lowercase();
    let q = q.strip_suffix(".desktop").unwrap_or(&q).to_string();
    if q.is_empty() {
        return None;
    }
    let mut by_name = None;
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        files.sort();
        for path in files {
            let Some(id) = path
                .file_name()
                .and_then(|f| f.to_str())
                .and_then(|f| f.strip_suffix(".desktop"))
                .map(str::to_string)
            else {
                continue;
            };
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let entry = |k| ini_value(&text, "Desktop Entry", k);
            let hidden = entry("NoDisplay").is_some_and(|v| v == "true")
                || entry("Hidden").is_some_and(|v| v == "true")
                || entry("Type").is_some_and(|t| t != "Application");
            if hidden {
                continue;
            }
            let name = entry("Name").unwrap_or_else(|| id.clone());
            let app = DesktopApp {
                id: id.clone(),
                name: name.clone(),
                path,
            };
            let short = id.rsplit('.').next().unwrap_or(&id).to_lowercase();
            if id.to_lowercase() == q {
                return Some(app);
            }
            if by_name.is_none() && (name.to_lowercase() == q || short == q) {
                by_name = Some(app);
            }
        }
    }
    by_name
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flatpak_app_is_its_application_id() {
        let info = "[Application]\nname=org.gnome.Nautilus\nruntime=runtime/org.gnome.Platform\n\n\
                    [Instance]\ninstance-id=123\nname=not-this\n";
        assert_eq!(flatpak_app_id(info).as_deref(), Some("org.gnome.Nautilus"));
        assert_eq!(flatpak_app_id("[Instance]\nname=x\n"), None);
    }

    #[test]
    fn a_process_is_its_flatpak_id_then_its_executable_then_its_comm() {
        let proc = std::env::temp_dir().join(format!("deskmage-proc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&proc);
        // 10: a Flatpak app; 11: a plain one (exe link); 12: comm only.
        std::fs::create_dir_all(proc.join("10/root")).unwrap();
        std::fs::write(
            proc.join("10/root/.flatpak-info"),
            "[Application]\nname=org.signal.Signal\n",
        )
        .unwrap();
        std::fs::create_dir_all(proc.join("11")).unwrap();
        std::os::unix::fs::symlink("/usr/bin/gnome-terminal-server", proc.join("11/exe")).unwrap();
        std::fs::create_dir_all(proc.join("12")).unwrap();
        std::fs::write(proc.join("12/comm"), "kitty\n").unwrap();
        assert_eq!(
            app_identity_in(&proc, 10).as_deref(),
            Some("org.signal.Signal")
        );
        assert_eq!(
            app_identity_in(&proc, 11).as_deref(),
            Some("gnome-terminal-server")
        );
        assert_eq!(app_identity_in(&proc, 12).as_deref(), Some("kitty"));
        assert_eq!(app_identity_in(&proc, 13), None);
        let _ = std::fs::remove_dir_all(&proc);
    }

    #[test]
    fn applications_are_found_by_id_or_name_and_hidden_ones_are_not() {
        let root = std::env::temp_dir().join(format!("deskmage-apps-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (user, system) = (root.join("user"), root.join("system"));
        std::fs::create_dir_all(&user).unwrap();
        std::fs::create_dir_all(&system).unwrap();
        let entry = |name: &str, extra: &str| {
            format!("[Desktop Entry]\nType=Application\nName={name}\nExec=x\n{extra}")
        };
        std::fs::write(
            system.join("org.gnome.TextEditor.desktop"),
            entry("Text Editor", ""),
        )
        .unwrap();
        std::fs::write(
            system.join("secret-helper.desktop"),
            entry("Helper", "NoDisplay=true\n"),
        )
        .unwrap();
        std::fs::write(user.join("firefox.desktop"), entry("Firefox", "")).unwrap();
        let dirs = [user.clone(), system.clone()];
        let found = |q| find_desktop_app(&dirs, q).map(|a| a.id);
        assert_eq!(
            found("text editor").as_deref(),
            Some("org.gnome.TextEditor")
        );
        assert_eq!(found("TextEditor").as_deref(), Some("org.gnome.TextEditor"));
        assert_eq!(
            found("org.gnome.TextEditor.desktop").as_deref(),
            Some("org.gnome.TextEditor")
        );
        assert_eq!(found("Firefox").as_deref(), Some("firefox"));
        assert_eq!(found("helper"), None);
        assert_eq!(found(""), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn application_dirs_follow_the_xdg_spec() {
        let env = |vars: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                vars.iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| v.to_string())
            }
        };
        let dirs = application_dirs(env(&[("HOME", "/home/u")]));
        assert_eq!(dirs[0], PathBuf::from("/home/u/.local/share/applications"));
        assert!(dirs.contains(&PathBuf::from("/usr/share/applications")));
        let dirs = application_dirs(env(&[
            ("HOME", "/home/u"),
            ("XDG_DATA_HOME", "/data"),
            ("XDG_DATA_DIRS", "/opt/share:relative:/usr/share"),
        ]));
        assert_eq!(dirs[0], PathBuf::from("/data/applications"));
        assert_eq!(dirs[1], PathBuf::from("/opt/share/applications"));
        assert!(!dirs.iter().any(|d| d.starts_with("relative")));
    }
}

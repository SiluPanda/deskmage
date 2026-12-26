//! Which app a process is, and how to start one by name.
//!
//! An app's identity is what the firewall's app lists name on Linux: the
//! Flatpak application id when it runs in Flatpak (`org.gnome.Nautilus`),
//! otherwise its executable's file name (`gnome-terminal-server`,
//! `keepassxc`).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use deskmage_core::apps::is_everywhere;
use deskmage_core::firewall::normalize::label_key;
use deskmage_core::snapshot::label_matches;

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

/// An installed application, as its `.desktop` file describes it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DesktopApp {
    /// The desktop file id (`org.gnome.TextEditor`).
    pub id: String,
    pub name: String,
    /// What it is (`Web Browser`), where it says so.
    pub kind: Option<String>,
    /// What else people look for it by (`notepad`).
    pub keywords: Vec<String>,
    pub path: PathBuf,
    /// The program it runs (`gnome-text-editor`).
    pub program: Option<String>,
    /// The same as its file has it (`/usr/bin/gnome-text-editor`).
    pub command: Option<PathBuf>,
    /// The class of its windows, where it says one.
    pub class: Option<String>,
    /// The name it goes by on the session bus, if it opens when asked there
    /// (`DBusActivatable`).
    pub bus_name: Option<String>,
    /// It opens web pages.
    pub browser: bool,
    /// Not in the desktop's menus.
    pub hidden: bool,
}

impl DesktopApp {
    fn read(id: &str, path: PathBuf, text: &str) -> DesktopApp {
        let entry = |k| ini_value(text, "Desktop Entry", k);
        let says = |k| entry(k).is_some_and(|v| v == "true");
        let lists =
            |k, one: &str| entry(k).is_some_and(|v: String| v.split(';').any(|w| w.trim() == one));
        let command = entry("Exec").as_deref().and_then(command_of);
        DesktopApp {
            id: id.to_string(),
            name: entry("Name").unwrap_or_else(|| id.to_string()),
            kind: entry("GenericName"),
            keywords: entry("Keywords")
                .iter()
                .flat_map(|k| k.split(';'))
                .map(|k| k.trim().to_string())
                .filter(|k| !k.is_empty())
                .collect(),
            path,
            program: command.as_deref().and_then(program_of),
            command,
            class: entry("StartupWMClass"),
            // It is the file's name. One that is no name for the bus cannot
            // be asked, whatever the file says.
            bus_name: says("DBusActivatable")
                .then(|| id.to_string())
                .filter(|n| zbus::names::WellKnownName::try_from(n.as_str()).is_ok()),
            // `xdg-settings` moves the addresses that a file of the user's
            // own takes to its last section, where they mean nothing.
            browser: lists("Categories", "WebBrowser")
                || lists("MimeType", "x-scheme-handler/https")
                || lists("MimeType", "x-scheme-handler/http"),
            hidden: says("NoDisplay")
                || says("Hidden")
                || entry("Type").is_some_and(|t| t != "Application"),
        }
    }

    /// The last part of its id (`TextEditor`).
    fn short_id(&self) -> &str {
        self.id.rsplit('.').next().unwrap_or(&self.id)
    }

    /// All that its file calls it or says it is for.
    fn says(&self) -> impl Iterator<Item = &str> {
        [Some(self.name.as_str()), Some(self.short_id())]
            .into_iter()
            .chain([self.program.as_deref(), self.kind.as_deref()])
            .flatten()
            .chain(self.keywords.iter().map(String::as_str))
    }

    /// Whether what runs under `name` (a program, a Flatpak id, a window's
    /// class, what an app calls itself) is this app.
    pub fn goes_by(&self, name: &str) -> bool {
        let mine = [
            Some(self.id.as_str()),
            Some(self.short_id()),
            Some(self.name.as_str()),
            self.program.as_deref(),
            self.class.as_deref(),
        ];
        !name.is_empty()
            && mine
                .into_iter()
                .flatten()
                .any(|m| m.eq_ignore_ascii_case(name))
    }
}

impl DesktopApp {
    /// Whether one of the user's processes is this app.
    pub fn runs(&self) -> bool {
        let path = std::env::var_os("PATH").unwrap_or_default();
        self.runs_in(Path::new("/proc"), &path)
    }

    fn runs_in(&self, proc: &Path, path: &OsStr) -> bool {
        let home = self.home(path);
        let Ok(processes) = std::fs::read_dir(proc) else {
            return false;
        };
        processes.flatten().any(|p| {
            // Of other users' processes this cannot be read.
            let Ok(exe) = std::fs::read_link(p.path().join("exe")) else {
                return false;
            };
            let pid = p.file_name().to_str().and_then(|n| n.parse().ok());
            let name = pid.and_then(|pid| app_identity_in(proc, pid));
            name.is_some_and(|n| self.goes_by(&n))
                || home.as_ref().is_some_and(|home| home.holds(&exe))
        })
    }

    /// Where its programs are, if that is a place of its own. Chrome's is
    /// `/opt/google/chrome`: `google-chrome-stable` starts what is just
    /// called `chrome` there.
    fn home(&self, path: &OsStr) -> Option<Home> {
        let command = self.command.as_deref()?;
        if let Ok(snap) = command.strip_prefix("/snap/bin") {
            let name = snap.to_str()?.split('.').next()?;
            return Some(Home::Snap(Path::new("/snap").join(name)));
        }
        let shared = || std::env::split_paths(path);
        let command = match command.has_root() {
            true => command.to_path_buf(),
            false => shared().map(|d| d.join(command)).find(|c| c.is_file())?,
        };
        let real = std::fs::canonicalize(command).ok()?;
        let home = real.parent()?;
        // Where the shell looks for programs, there are many apps'.
        let is = |d: PathBuf| std::fs::canonicalize(d).is_ok_and(|d| d == home);
        (!shared().any(is)).then(|| Home::Folder(home.to_path_buf()))
    }
}

/// Where an app has its programs.
enum Home {
    /// In this folder.
    Folder(PathBuf),
    /// Somewhere in this one.
    Snap(PathBuf),
}

impl Home {
    fn holds(&self, exe: &Path) -> bool {
        match self {
            Home::Folder(home) => exe.parent() == Some(home),
            Home::Snap(home) => exe.starts_with(home),
        }
    }
}

/// `name` in small letters, without spaces, hyphens and the like: "to-do",
/// "To Do" and "Todo" are one word.
fn run_together(name: &str) -> String {
    let letters = name.chars().filter(|c| c.is_alphanumeric());
    letters.flat_map(char::to_lowercase).collect()
}

/// The command an `Exec` line begins with, without what `env` sets for it.
fn command_of(exec: &str) -> Option<PathBuf> {
    let mut words = exec.split_whitespace().map(|w| w.trim_matches('"'));
    let first = words.find(|w| *w != "env" && !w.ends_with("/env") && !w.contains('='))?;
    Some(PathBuf::from(first))
}

/// The program that `command` runs. None if that is something that runs
/// other programs, which says nothing about the app.
pub fn program_of(command: &Path) -> Option<String> {
    const RUNNERS: &[&str] = &[
        "bash",
        "electron",
        "flatpak",
        "gjs",
        "gjs-console",
        "java",
        "node",
        "perl",
        "pkexec",
        "python",
        "python3",
        "sh",
        "snap",
        "sudo",
        "wine",
        "xdg-open",
    ];
    let program = command.file_name()?.to_str()?;
    (!RUNNERS.contains(&program)).then(|| program.to_string())
}

/// The applications installed, the user's own first.
#[derive(Clone, Debug, Default)]
pub struct Installed(Vec<DesktopApp>);

impl Installed {
    /// Those of this desktop.
    pub fn here() -> Installed {
        Installed::among(&application_dirs(|k| std::env::var(k).ok()))
    }

    /// Those with a `.desktop` file in `dirs`. The first of several with
    /// one id is the one that counts.
    pub fn among(dirs: &[PathBuf]) -> Installed {
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for dir in dirs {
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
            files.sort();
            for path in files {
                let name = path.file_name().and_then(|f| f.to_str());
                let Some(id) = name.and_then(|f| f.strip_suffix(".desktop")) else {
                    continue;
                };
                let id = id.to_string();
                if let Ok(text) = std::fs::read_to_string(&path)
                    && seen.insert(id.clone())
                {
                    out.push(DesktopApp::read(&id, path, &text));
                }
            }
        }
        Installed(out)
    }

    /// The one with the desktop file `id` (`firefox.desktop`), as the desktop
    /// calls it. It need not be in the menus.
    pub fn called(&self, id: &str) -> Option<&DesktopApp> {
        let id = id.strip_suffix(".desktop").unwrap_or(id);
        self.0.iter().find(|a| a.id == id)
    }

    /// The browser that `is` holds for, one in the menus first.
    pub fn browser(&self, is: impl Fn(&DesktopApp) -> bool) -> Option<&DesktopApp> {
        let mut found: Vec<&DesktopApp> = self.0.iter().filter(|a| a.browser && is(a)).collect();
        found.sort_by_key(|a| a.hidden);
        found.first().copied()
    }

    /// The app the user calls `query`: its id, its name, the last part of
    /// its id or its program, in any case and in that order; else the only
    /// one of that kind ("file manager"), with those words in its name
    /// ("Chrome") or among its keywords ("address book"); else the only one
    /// that is any of this written another way ("To Do" for `Todo`). Hidden
    /// ones are not found.
    pub fn find(&self, query: &str) -> Option<&DesktopApp> {
        let q = query.trim();
        let q = q.strip_suffix(".desktop").unwrap_or(q);
        let by = |name: &dyn Fn(&DesktopApp) -> Option<&str>| {
            self.0.iter().find(|a| {
                !a.hidden && name(a).is_some_and(|n| !n.is_empty() && n.eq_ignore_ascii_case(q))
            })
        };
        by(&|a| Some(&a.id))
            .or_else(|| by(&|a| Some(&a.name)))
            .or_else(|| by(&|a| Some(a.short_id())))
            .or_else(|| by(&|a| a.program.as_deref()))
            .or_else(|| self.only(|a| a.kind.as_deref().is_some_and(|k| k.eq_ignore_ascii_case(q))))
            .or_else(|| self.known_as(q))
    }

    /// The only app with the words `q` in its name or among its keywords,
    /// or that goes by them written another way.
    fn known_as(&self, q: &str) -> Option<&DesktopApp> {
        let (key, one_word) = (label_key(q), run_together(q));
        if key.is_empty() || one_word.is_empty() {
            return None;
        }
        let part = |a: &DesktopApp| label_matches(&label_key(&a.name), &key, false);
        // Of what every system has, "File Manager Settings" is no
        // "Settings".
        let other = |a: &DesktopApp| part(a) && is_everywhere(q);
        let keyword = |a: &DesktopApp| a.keywords.iter().any(|k| k.eq_ignore_ascii_case(q));
        self.only(|a| part(a) && !other(a))
            .or_else(|| self.only(|a| keyword(a) && !other(a)))
            .or_else(|| self.only(|a| a.says().any(|n| run_together(n) == one_word) && !other(a)))
    }

    /// The names of those in the desktop's menus, in alphabetical order.
    pub fn names(&self) -> Vec<String> {
        let shown = self.0.iter().filter(|a| !a.hidden);
        let mut out: Vec<String> = shown.map(|a| a.name.clone()).collect();
        out.sort_by_key(|n| n.to_lowercase());
        out.dedup();
        out
    }

    /// The app that `is` holds for, if it is only one.
    fn only(&self, is: impl Fn(&DesktopApp) -> bool) -> Option<&DesktopApp> {
        let mut found = self.0.iter().filter(|a| !a.hidden && is(a));
        found.next().filter(|_| found.next().is_none())
    }

    /// What the desktop calls the app that goes by one of `names`: the
    /// first of them that says which it is. GNOME's terminal runs as
    /// `gnome-terminal-server`.
    pub fn name_of(&self, names: &[&str]) -> Option<String> {
        let served = names.iter().filter_map(|n| n.strip_suffix("-server"));
        names.iter().copied().chain(served).find_map(|n| {
            let of = |hidden| {
                let goes = move |a: &&DesktopApp| a.hidden == hidden && a.goes_by(n);
                self.0.iter().filter(goes).map(|a| &a.name)
            };
            // What the menus leave out is mostly another door to an app that
            // they show: "Terminal Preferences" runs the terminal.
            let mut found = of(false).chain(of(true).filter(|_| of(false).next().is_none()));
            let first = found.next()?;
            // One program may be several apps (an office suite's).
            found.all(|other| other == first).then(|| first.clone())
        })
    }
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

    /// Installed apps from `.desktop` files written to a folder that is
    /// gone after: (folder, file, text), the folders in order.
    fn installed(test: &str, files: &[(&str, &str, &str)]) -> Installed {
        let root = std::env::temp_dir().join(format!("deskmage-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut dirs: Vec<PathBuf> = Vec::new();
        for (dir, file, text) in files {
            let dir = root.join(dir);
            std::fs::create_dir_all(&dir).unwrap();
            let text = format!("[Desktop Entry]\nType=Application\n{text}");
            std::fs::write(dir.join(file), text).unwrap();
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
        let found = Installed::among(&dirs);
        let _ = std::fs::remove_dir_all(&root);
        found
    }

    #[test]
    fn applications_are_found_by_id_name_or_program_and_hidden_ones_are_not() {
        let apps = installed(
            "apps",
            &[
                ("user", "firefox.desktop", "Name=Firefox\nExec=firefox %u"),
                ("user", "org.gone.App.desktop", "Name=Gone\nHidden=true"),
                (
                    "system",
                    "org.gnome.TextEditor.desktop",
                    "Name=Text Editor\nExec=gnome-text-editor %U",
                ),
                (
                    "system",
                    "secret-helper.desktop",
                    "Name=Helper\nNoDisplay=true",
                ),
                ("system", "org.gone.App.desktop", "Name=Gone\nExec=gone"),
            ],
        );
        let found = |q| apps.find(q).map(|a| a.id.as_str());
        let editor = Some("org.gnome.TextEditor");
        assert_eq!(found("text editor"), editor);
        assert_eq!(found("TextEditor"), editor);
        assert_eq!(found("org.gnome.TextEditor.desktop"), editor);
        assert_eq!(found("gnome-text-editor"), editor);
        assert_eq!(found("Firefox"), Some("firefox"));
        assert_eq!(found("helper"), None);
        assert_eq!(found("gone"), None, "the user's own entry counts");
        assert_eq!(found(""), None);
    }

    #[test]
    fn the_only_app_of_a_kind_or_with_a_word_in_its_name_is_meant() {
        let apps = installed(
            "kinds",
            &[
                (
                    "a",
                    "google-chrome.desktop",
                    "Name=Google Chrome\nGenericName=Web Browser\nExec=/usr/bin/google-chrome-stable",
                ),
                (
                    "a",
                    "thunar.desktop",
                    "Name=Thunar File Manager\nGenericName=File Manager\nExec=thunar %U",
                ),
                (
                    "a",
                    "libreoffice-writer.desktop",
                    "Name=LibreOffice Writer\nGenericName=Word Processor",
                ),
                (
                    "a",
                    "libreoffice-calc.desktop",
                    "Name=LibreOffice Calc\nGenericName=Spreadsheet",
                ),
            ],
        );
        let found = |q| apps.find(q).map(|a| a.id.as_str());
        assert_eq!(found("web browser"), Some("google-chrome"));
        assert_eq!(found("Chrome"), Some("google-chrome"));
        assert_eq!(found("file manager"), Some("thunar"));
        assert_eq!(found("Writer"), Some("libreoffice-writer"));
        assert_eq!(found("LibreOffice"), None, "which of them?");
        assert_eq!(found("Chr"), None);
    }

    #[test]
    fn an_app_is_found_by_what_people_look_for_it_by() {
        let apps = installed(
            "keywords",
            &[
                (
                    "a",
                    "org.gnome.TextEditor.desktop",
                    "Name=Text Editor\nKeywords=write;notepad;",
                ),
                (
                    "a",
                    "org.gnome.Contacts.desktop",
                    "Name=Contacts\nKeywords=friends;address book;",
                ),
                (
                    "a",
                    "vim.desktop",
                    "Name=Vim\nKeywords=Text;editor;write;\nNoDisplay=true",
                ),
                ("a", "gedit.desktop", "Name=gedit\nKeywords=write;edit;"),
            ],
        );
        let found = |q| apps.find(q).map(|a| a.name.as_str());
        assert_eq!(found("Notepad"), Some("Text Editor"));
        assert_eq!(found("address book"), Some("Contacts"));
        assert_eq!(found("write"), None, "which of them?");
        assert_eq!(found("book"), None);
        assert_eq!(apps.names(), ["Contacts", "gedit", "Text Editor"]);
    }

    #[test]
    fn a_name_may_be_written_in_one_word_or_two() {
        let todo = (
            "a",
            "org.gnome.Todo.desktop",
            "Name=Endeavour\nKeywords=Task;Productivity;Todo;",
        );
        let editor = (
            "a",
            "org.gnome.TextEditor.desktop",
            "Name=Text Editor\nExec=gnome-text-editor",
        );
        let apps = installed("one-word", &[todo, editor]);
        let found = |q| apps.find(q).map(|a| a.name.as_str());
        for q in ["To Do", "to-do", "todo"] {
            assert_eq!(found(q), Some("Endeavour"), "{q}");
        }
        assert_eq!(found("TextEditor"), Some("Text Editor"));
        assert_eq!(found("gnome text editor"), Some("Text Editor"));
        assert_eq!(found("Do"), None);
        assert_eq!(found("-"), None);
        // Two that go by it: which of them?
        let tasks = ("b", "tasks.desktop", "Name=Tasks\nKeywords=to-do;");
        assert!(
            installed("one-word-2", &[todo, tasks])
                .find("To Do")
                .is_none()
        );
    }

    #[test]
    fn an_apps_own_settings_are_not_the_settings() {
        let thunar = (
            "a",
            "thunar-settings.desktop",
            "Name=File Manager Settings\nKeywords=settings;thunar;",
        );
        let apps = installed("settings", &[thunar]);
        assert!(apps.find("Settings").is_none());
        assert!(apps.find("File Manager Settings").is_some());
        assert!(apps.find("Manager Settings").is_some());
    }

    #[test]
    fn a_running_app_is_called_what_the_desktop_calls_it() {
        let apps = installed(
            "names",
            &[
                (
                    "d",
                    "org.gnome.Calculator.desktop",
                    "Name=Calculator\nExec=gnome-calculator",
                ),
                (
                    "d",
                    "org.gnome.Terminal.desktop",
                    "Name=Terminal\nExec=gnome-terminal\nStartupWMClass=Gnome-terminal",
                ),
                (
                    "d",
                    "org.gnome.Terminal.Preferences.desktop",
                    "Name=Terminal Preferences\nExec=gnome-terminal --preferences\nNoDisplay=true",
                ),
                (
                    "d",
                    "org.gnome.Shell.PortalHelper.desktop",
                    "Name=Network Login\nExec=gjs /usr/share/gnome-shell/portal\nNoDisplay=true",
                ),
                (
                    "d",
                    "tweaks.desktop",
                    "Name=Tweaks\nExec=env LANG=C /usr/bin/python3 /usr/bin/gnome-tweaks",
                ),
                (
                    "d",
                    "writer.desktop",
                    "Name=Writer\nExec=libreoffice --writer",
                ),
                ("d", "calc.desktop", "Name=Calc\nExec=libreoffice --calc"),
            ],
        );
        let name = |names: &[&str]| apps.name_of(names);
        let calculator = Some("Calculator".to_string());
        assert_eq!(name(&["gnome-calculator"]), calculator);
        assert_eq!(name(&["org.gnome.Calculator"]), calculator);
        assert_eq!(
            name(&["gnome-terminal-server", "Gnome-terminal"]).as_deref(),
            Some("Terminal")
        );
        assert_eq!(
            name(&["gnome-terminal-server"]).as_deref(),
            Some("Terminal")
        );
        // One that no menu shows has a name too.
        let login = name(&["org.gnome.Shell.PortalHelper"]);
        assert_eq!(login.as_deref(), Some("Network Login"));
        // An interpreter is no app, and an office suite is several.
        assert_eq!(name(&["python3"]), None);
        assert_eq!(name(&["libreoffice"]), None);
        assert_eq!(name(&["libreoffice", "calc"]).as_deref(), Some("Calc"));
        assert_eq!(name(&["something-else", ""]), None);
    }

    #[test]
    fn an_app_that_opens_when_asked_over_d_bus_has_its_name_there() {
        let apps = installed(
            "asked",
            &[
                (
                    "a",
                    "org.gnome.TextEditor.desktop",
                    "Name=Text Editor\nDBusActivatable=true",
                ),
                ("a", "org.gnome.Calculator.desktop", "Name=Calculator"),
                (
                    "a",
                    "org.gnome.Maps.desktop",
                    "Name=Maps\nDBusActivatable=false",
                ),
                // Its file's name is no name for the bus.
                ("a", "draw.desktop", "Name=Draw\nDBusActivatable=true"),
            ],
        );
        let bus_name = |q| apps.find(q).unwrap().bus_name.as_deref();
        assert_eq!(bus_name("Text Editor"), Some("org.gnome.TextEditor"));
        assert_eq!(bus_name("Calculator"), None);
        assert_eq!(bus_name("Maps"), None);
        assert_eq!(bus_name("Draw"), None);
    }

    #[test]
    fn an_app_runs_if_one_of_the_users_processes_is_it() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join(format!("deskmage-runs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        // A program has one path here: /tmp is a link on some systems.
        let root = std::fs::canonicalize(&root).unwrap();
        let (bin, proc) = (root.join("bin"), root.join("proc"));
        for dir in ["bin", "opt/chrome", "proc/1", "proc/20", "proc/sys"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        for program in ["bin/vlc", "bin/mpv", "opt/chrome/google-chrome"] {
            std::fs::write(root.join(program), "").unwrap();
        }
        symlink(
            root.join("opt/chrome/google-chrome"),
            bin.join("chrome-stable"),
        )
        .unwrap();
        let app = |id: &str, exec: String| {
            let text = format!("[Desktop Entry]\nName=The {id}\nExec={exec}");
            DesktopApp::read(id, PathBuf::new(), &text)
        };
        // Another user's process: nobody may see what it runs.
        std::fs::write(proc.join("1/comm"), "vlc\n").unwrap();
        let runs = |app: &DesktopApp, exe: PathBuf| {
            let _ = std::fs::remove_file(proc.join("20/exe"));
            symlink(exe, proc.join("20/exe")).unwrap();
            app.runs_in(&proc, bin.as_os_str())
        };
        let vlc = app("vlc", "vlc %U".into());
        assert!(runs(&vlc, bin.join("vlc")));
        assert!(!runs(&vlc, bin.join("mpv")), "all programs are there");
        for exec in [
            "chrome-stable %U",
            &format!("{}/chrome-stable %U", bin.display()),
        ] {
            let chrome = app("google-chrome", exec.into());
            assert!(runs(&chrome, root.join("opt/chrome/chrome")), "{exec}");
            assert!(!runs(&chrome, root.join("opt/other/chrome")), "{exec}");
        }
        let chromium = app(
            "chromium_chromium",
            "env BAMF_DESKTOP_FILE_HINT=/x.desktop /snap/bin/chromium %U".into(),
        );
        let snap =
            |name| PathBuf::from(format!("/snap/{name}/299/usr/lib/chromium-browser/chrome"));
        assert!(runs(&chromium, snap("chromium")));
        assert!(!runs(&chromium, snap("chromium-dev")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_app_that_the_desktop_names_need_not_be_in_the_menus() {
        let chrome = "Name=Google Chrome\nNoDisplay=true";
        let apps = installed("by-id", &[("a", "com.google.Chrome.desktop", chrome)]);
        assert!(apps.find("Google Chrome").is_none());
        for id in ["com.google.Chrome.desktop", "com.google.Chrome"] {
            assert_eq!(apps.called(id).unwrap().name, "Google Chrome");
        }
        assert!(apps.called("Google Chrome").is_none());
    }

    #[test]
    fn a_browser_is_an_app_that_opens_web_pages() {
        let apps = installed(
            "browsers",
            &[
                (
                    "a",
                    "com.google.Chrome.desktop",
                    "Name=Google Chrome\nNoDisplay=true\nMimeType=x-scheme-handler/https;",
                ),
                (
                    "a",
                    "google-chrome.desktop",
                    "Name=Google Chrome\nMimeType=text/html;x-scheme-handler/http;",
                ),
                (
                    "a",
                    "firefox.desktop",
                    "Name=Firefox\nCategories=Network;WebBrowser;\n[Desktop Action new]\n\
                     MimeType=x-scheme-handler/https;",
                ),
                (
                    "a",
                    "mail.desktop",
                    "Name=Mail\nMimeType=x-scheme-handler/mailto;text/calendar;",
                ),
                ("a", "notes.desktop", "Name=Notes"),
            ],
        );
        let id = |name: &str| apps.browser(|a| a.goes_by(name)).map(|a| a.id.as_str());
        // Two files, one browser: the one that the menus show.
        assert_eq!(id("Google Chrome"), Some("google-chrome"));
        assert_eq!(id("com.google.Chrome"), Some("com.google.Chrome"));
        assert_eq!(id("Firefox"), Some("firefox"));
        assert_eq!(id("Mail"), None);
        assert_eq!(id("Notes"), None);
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

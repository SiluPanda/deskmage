//! Opening apps and pages on Windows: which names and URLs deskmage hands
//! to the shell, and which Start menu shortcut a name means.
//!
//! An app is opened by name only: what the Start menu calls it ("Slack",
//! "Word", "Calculator"), or what Windows finds on its own (`notepad`,
//! `calc`). A path, a URL or a command line is refused, so `open_app` never
//! runs a file.

use std::path::{Path, PathBuf};
use std::time::Duration;

/// A name deskmage may hand to the shell as an app's: a name, not a path,
/// URL or command.
pub fn app_name_ok(name: &str) -> bool {
    let n = name.trim();
    !n.is_empty()
        && n.chars().count() <= 128
        && !n.contains([
            '\\', '/', ':', '"', '%', '|', '<', '>', '&', '^', '\n', '\r', '\0',
        ])
        && !n.starts_with('.')
}

/// A URL deskmage may open in the default browser: web pages only.
pub fn url_ok(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    (lower.starts_with("https://") || lower.starts_with("http://"))
        && !url.contains(['"', '\n', '\r', '\0'])
}

/// The Start menu's program folders: the user's, then everyone's.
pub fn start_menu_dirs(appdata: Option<PathBuf>, programdata: Option<PathBuf>) -> Vec<PathBuf> {
    let programs = |p: PathBuf| p.join(r"Microsoft\Windows\Start Menu\Programs");
    appdata
        .into_iter()
        .chain(programdata)
        .map(programs)
        .collect()
}

/// Every shortcut in `dirs` (four folders deep), by name. Uninstallers are
/// left out.
pub fn shortcuts(dirs: &[PathBuf]) -> Vec<(String, PathBuf)> {
    fn walk(dir: &Path, depth: u32, out: &mut Vec<(String, PathBuf)>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let path = e.path();
            if path.is_dir() {
                if depth > 0 {
                    walk(&path, depth - 1, out);
                }
                continue;
            }
            let is_link = path
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("lnk"));
            if let (true, Some(stem)) = (is_link, path.file_stem().and_then(|s| s.to_str()))
                && !is_an_uninstaller(stem)
            {
                out.push((stem.to_string(), path.clone()));
            }
        }
    }
    let mut out = Vec::new();
    for d in dirs {
        walk(d, 4, &mut out);
    }
    out
}

fn is_an_uninstaller(name: &str) -> bool {
    name.to_lowercase().contains("uninstall")
}

/// The shell's folder of all apps. The Start menu's folders have no shortcut
/// for those from the Store, which are Windows' own calculator and settings,
/// too.
const APPS_FOLDER: &str = r"shell:AppsFolder\";

/// An app from the Store, as that folder has it: its name, and what opens it.
/// `id` is its Application User Model ID. What else is in there has none with
/// a "!", but a shortcut.
pub fn store_app(name: &str, id: &str) -> Option<(String, PathBuf)> {
    let is = id.contains('!') && !is_an_uninstaller(name);
    is.then(|| (name.into(), format!("{APPS_FOLDER}{id}").into()))
}

/// The id of the app from the Store that `target` opens, if it does.
pub fn store_id(target: &str) -> Option<&str> {
    target.strip_prefix(APPS_FOLDER)
}

/// The names of the apps in the Start menu, in alphabetical order.
pub fn names(shortcuts: &[(String, PathBuf)]) -> Vec<String> {
    let mut out: Vec<String> = shortcuts.iter().map(|(stem, _)| stem.clone()).collect();
    out.sort_by_key(|n| n.to_lowercase());
    out.dedup();
    out
}

/// The app that is called `name` and nothing more, in any case.
pub fn named<'a>(name: &str, apps: &'a [(String, PathBuf)]) -> Option<&'a Path> {
    let want = name.trim().to_lowercase();
    let its = |(n, _): &&(String, PathBuf)| n.to_lowercase() == want;
    apps.iter().find(its).map(|(_, p)| p.as_path())
}

/// The shortcut `name` means: one named exactly that (any case), else the
/// shortest that starts with it, else the shortest with it as a word.
pub fn best_shortcut<'a>(name: &str, shortcuts: &'a [(String, PathBuf)]) -> Option<&'a Path> {
    let want = name.trim().to_lowercase();
    if want.is_empty() {
        return None;
    }
    let rank = |stem: &str| -> Option<u8> {
        let s = stem.to_lowercase();
        if s == want {
            Some(0)
        } else if s.starts_with(&want) {
            Some(1)
        } else if s.split(|c: char| !c.is_alphanumeric()).any(|w| w == want) {
            Some(2)
        } else {
            None
        }
    };
    shortcuts
        .iter()
        .filter_map(|(stem, p)| rank(stem).map(|r| ((r, stem.chars().count()), p)))
        .min_by_key(|(k, _)| *k)
        .map(|(_, p)| p.as_path())
}

/// A window that Windows keeps behind the others is brought to the front once
/// it has been there for so long.
pub const KEPT_BACK: Duration = Duration::from_secs(1);

/// An app that had the front keeps the window it had, if no other one has come
/// after so long.
pub const STAYS: Duration = Duration::from_millis(1_500);

/// An app that was running already has brought a window to the front after so
/// long, or does not get it there.
pub const FRONT: Duration = Duration::from_secs(3);

/// An app that is starting has a window after so long, or never.
pub const GIVES_UP: Duration = Duration::from_secs(13);

/// An app that was opened by its name.
#[derive(Clone, Debug)]
pub struct Opened {
    /// What it is called: as somebody asked for it, and in the Start menu.
    names: [String; 2],
    /// The program that was started for it. That may be a launcher, which is
    /// called otherwise.
    started: Option<String>,
}

/// A window on the desktop, while an app is being opened.
#[derive(Clone, Debug, Default)]
pub struct Shown {
    /// The program that it is of, and what is written at its top.
    pub exe: String,
    pub title: String,
    /// It is in front, or was that before the app was opened.
    pub front: bool,
    pub had_front: bool,
    /// It was not there before, and its process was not either.
    pub is_new: bool,
    pub young: bool,
    /// It is of the very process that was started.
    pub own: bool,
    /// It cannot be seen now: it is on another of the user's desktops.
    pub away: bool,
    /// So long ago it was seen first.
    pub seen: Duration,
}

/// What to do after a look at the windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    /// The app is in front, with this window.
    There(usize),
    /// This is its window, and it has to be brought to the front.
    Bring(usize),
    Wait,
    /// It opens none.
    GiveUp,
}

impl Opened {
    /// `target` is what the shell opened for the `name`: a shortcut, or that
    /// name.
    pub fn new(name: &str, target: &str, started: Option<String>) -> Self {
        let file = target
            .rsplit_once('\\')
            .and_then(|(_, f)| f.rsplit_once('.'));
        let shortcut = file.filter(|(_, kind)| kind.eq_ignore_ascii_case("lnk"));
        let called = shortcut.map_or(name, |(called, _)| called);
        Opened {
            names: [name.into(), called.into()],
            started: started.filter(|s| !s.is_empty()),
        }
    }

    /// What to do, as these windows are `shown` now, the topmost first, and
    /// the app was opened `since` ago. `runs`: what was started for it still
    /// does. An app that was running already takes over from that, and it ends.
    pub fn next(&self, shown: &[Shown], since: Duration, runs: bool) -> Next {
        let own = |w: &Shown| w.own && (w.front || !w.title.is_empty());
        let has_own = shown.iter().any(own);
        let rank = |w: &Shown| match has_own {
            true => own(w).then_some(0),
            false => self.rank(w),
        };
        if let Some(i) = shown.iter().position(|w| w.front) {
            let (w, its) = (&shown[i], rank(&shown[i]).is_some());
            // One that is not known by anything may be of something else that
            // happens just now.
            let other = !has_own && (w.is_new || since >= FRONT);
            let comes = !w.had_front && (its || other);
            if comes || w.had_front && its && !runs && since >= STAYS {
                return Next::There(i);
            }
        }
        let titled = shown
            .iter()
            .enumerate()
            .filter(|(_, w)| !w.title.is_empty());
        let best = titled
            .clone()
            .filter_map(|(i, w)| Some((rank(w)?, i)))
            .min();
        if let Some((_, i)) = best
            && (since >= FRONT || shown[i].is_new && shown[i].seen >= KEPT_BACK)
        {
            return Next::Bring(i);
        }
        if since < GIVES_UP {
            return Next::Wait;
        }
        let new = titled.clone().find(|(_, w)| w.is_new && !w.away);
        new.map_or(Next::GiveUp, |(i, _)| Next::Bring(i))
    }

    /// How sure it is that a window is the app's: the lower, the surer.
    fn rank(&self, w: &Shown) -> Option<u8> {
        let started = self.started.as_deref();
        let started = started.is_some_and(|s| s.eq_ignore_ascii_case(&w.exe));
        match (w.is_new, w.away) {
            (true, false) if started || self.is_called(w) => Some(1),
            (true, false) if w.young => Some(2),
            (false, _) if started => Some(3),
            (false, false) if self.is_called(w) => Some(4),
            _ => None,
        }
    }

    /// Does the app's name say that `w` is its window? A program is called by
    /// a part of that ("Google Chrome" is chrome.exe), and a title ends with
    /// it ("Document1 - Word").
    fn is_called(&self, w: &Shown) -> bool {
        let program = words(stem(&w.exe));
        let (whole, title) = (program.concat(), words(&w.title));
        // The title of a folder is its own name.
        let folder = whole == "explorer";
        // A web page that is an app of its own has a browser's window, and
        // its title begins with the name. That of a page about an app may, too,
        // but there the browser's name is at the end.
        let page = self.started.as_deref().map(|s| words(stem(s)));
        let page = page.is_some_and(|p| p.last().is_some_and(|w| w == "proxy"))
            && !title.last().is_some_and(|last| whole.ends_with(last));
        let fits = |name: &[String]| {
            let part = |from: usize| (from..name.len()).any(|to| name[from..=to].concat() == whole);
            let titled = title.ends_with(name) || page && title.starts_with(name);
            !name.is_empty() && ((0..name.len()).any(part) || !folder && titled)
        };
        self.names.iter().any(|name| fits(&words(name)))
    }
}

/// A program's name without its ".exe".
fn stem(exe: &str) -> &str {
    exe.rsplit_once('.').map_or(exe, |(stem, _)| stem)
}

/// The words of a name or a title, in small letters. "Notepad++" is another
/// one than "Notepad".
fn words(s: &str) -> Vec<String> {
    let between = |c: char| !c.is_alphanumeric() && !matches!(c, '+' | '#');
    let words = s.split(between).filter(|w| !w.is_empty());
    words.map(str::to_lowercase).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_names_are_opened_as_apps() {
        for ok in [
            "Slack",
            "notepad",
            "Visual Studio Code",
            "Word 2016",
            "calc",
        ] {
            assert!(app_name_ok(ok), "{ok}");
        }
        for bad in [
            "",
            "  ",
            r"C:\Windows\System32\cmd.exe",
            "..\\x",
            "https://example.com",
            "cmd /c del",
            "a & b",
            "%COMSPEC%",
            ".hidden",
            "x\"y",
        ] {
            assert!(!app_name_ok(bad), "{bad:?}");
        }
    }

    #[test]
    fn only_web_pages_are_navigated_to() {
        assert!(url_ok("https://example.com/a?b=c"));
        assert!(url_ok("HTTP://example.com"));
        for bad in [
            "file:///C:/x",
            "javascript:alert(1)",
            "ms-settings:",
            "example.com",
            "https://a\"b",
        ] {
            assert!(!url_ok(bad), "{bad}");
        }
    }

    #[test]
    fn a_name_means_its_shortcut_exactly_then_by_prefix_then_by_word() {
        let s = |names: &[&str]| -> Vec<(String, PathBuf)> {
            names
                .iter()
                .map(|n| (n.to_string(), PathBuf::from(format!("{n}.lnk"))))
                .collect()
        };
        let all = s(&[
            "Microsoft Word",
            "Word Viewer",
            "WordPad",
            "Slack",
            "Slack Beta",
            "Google Chrome",
        ]);
        assert_eq!(best_shortcut("slack", &all), Some(Path::new("Slack.lnk")));
        assert_eq!(best_shortcut("Word", &all), Some(Path::new("WordPad.lnk")));
        assert_eq!(
            best_shortcut("chrome", &all),
            Some(Path::new("Google Chrome.lnk"))
        );
        assert_eq!(best_shortcut("excel", &all), None);
        assert_eq!(best_shortcut(" ", &all), None);
        let exact = s(&["Microsoft Word", "Word"]);
        assert_eq!(best_shortcut("word", &exact), Some(Path::new("Word.lnk")));
    }

    #[test]
    fn apps_from_the_store_are_known_by_their_ids() {
        let calculator = "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App";
        let (name, target) = store_app("Calculator", calculator).unwrap();
        assert_eq!(name, "Calculator");
        let target = target.to_str().unwrap();
        assert_eq!(store_id(target), Some(calculator));
        assert_eq!(store_id(r"C:\Programs\Slack.lnk"), None);
        // The folder has these as well, and they have a shortcut.
        assert_eq!(store_app("Google Chrome", "Chrome"), None);
        assert_eq!(store_app("Uninstall Chess", "Some.Chess_8wek!App"), None);

        let link = |n: &str| (n.to_string(), PathBuf::from(format!("{n}.lnk")));
        let mut all = vec![link("WSL Settings"), link("Notepad++")];
        assert_eq!(named("Settings", &all), None);
        assert_eq!(named("notepad", &all), None);
        let settings = "windows.immersivecontrolpanel_cw5n1h2txyewy!settings";
        all.extend(store_app("Settings", settings));
        let found = named(" settings", &all).unwrap();
        assert_eq!(store_id(found.to_str().unwrap()), Some(settings));
    }

    /// Windows as they lie on the desktop, the topmost first: of which program
    /// each is, and its title.
    fn desk(windows: &[(&str, &str)]) -> Vec<Shown> {
        let shown = |(i, (exe, title)): (usize, &(&str, &str))| Shown {
            exe: exe.to_string(),
            title: title.to_string(),
            front: i == 0,
            had_front: i == 0,
            seen: FRONT,
            ..Shown::default()
        };
        windows.iter().enumerate().map(shown).collect()
    }

    const LINK: &str = r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\";

    fn opened(name: &str, shortcut: &str, started: &str) -> Opened {
        let target = match shortcut {
            "" => name.to_string(),
            _ => format!("{LINK}{shortcut}.lnk"),
        };
        Opened::new(name, &target, Some(started.into()))
    }

    /// An app that runs already, and that Windows leaves behind the others:
    /// its window is brought to the front, and not one above it that looks
    /// like it. With no window of it, none is.
    #[test]
    fn a_window_that_is_brought_to_the_front_is_the_apps() {
        let browser = ("chrome.exe", "Slack | Pricing - Google Chrome");
        let notepad = ("notepad.exe", "Untitled - Notepad");
        let plus = ("notepad++.exe", "new 1 - Notepad++");
        let password = ("1Password.exe", "1Password");
        let insiders = (
            "Code - Insiders.exe",
            "main.rs - Visual Studio Code - Insiders",
        );
        let code = ("Code.exe", "main.rs - Visual Studio Code");
        let folder = ("explorer.exe", "Word");
        let music = ("chrome.exe", "YouTube Music - Home");
        let about = ("chrome.exe", "YouTube Music is new - Google Chrome");
        let discord = ("Discord.exe", "Friends");
        let desktop = ("GitHubDesktop.exe", "GitHub Desktop");
        let writer = ("soffice.bin", "Untitled 1 \u{2014} LibreOffice Writer");
        let word = ("WINWORD.EXE", "Document1 - Word");
        for (app, windows, its) in [
            (
                opened("Notepad++", "Notepad++", "notepad++.exe"),
                vec![notepad, plus],
                Some(1),
            ),
            (
                opened("Notepad", "", "notepad.exe"),
                vec![plus, notepad],
                Some(1),
            ),
            (opened("Notepad", "", "notepad.exe"), vec![plus], None),
            (
                opened("Word", "Word", "WINWORD.EXE"),
                vec![password, folder, word],
                Some(2),
            ),
            (
                opened("Word", "Word", "WINWORD.EXE"),
                vec![password, folder],
                None,
            ),
            // What was started is not known.
            (
                Opened::new("Word", "Word", None),
                vec![password, folder, word],
                Some(2),
            ),
            (
                opened("Visual Studio Code", r"VS\Visual Studio Code", "Code.exe"),
                vec![insiders, code],
                Some(1),
            ),
            (
                opened("Visual Studio Code", "", "Code.exe"),
                vec![insiders],
                None,
            ),
            (opened("Slack", "Slack", "slack.exe"), vec![browser], None),
            // What was started is a launcher.
            (
                opened("Discord", "Discord", "Update.exe"),
                vec![browser, discord],
                Some(1),
            ),
            (
                opened("GitHub Desktop", "GitHub Desktop", "Update.exe"),
                vec![desktop],
                Some(0),
            ),
            (
                opened("LibreOffice Writer", "", "swriter.exe"),
                vec![browser, writer],
                Some(1),
            ),
            (
                opened("YouTube Music", "", "chrome_proxy.exe"),
                vec![about, music],
                Some(1),
            ),
            (
                opened("YouTube Music", "", "chrome_proxy.exe"),
                vec![about],
                None,
            ),
            (
                opened("chrome", "Google Chrome", "chrome.exe"),
                vec![notepad, browser],
                Some(1),
            ),
            (
                Opened::new("File Explorer", "", None),
                vec![notepad, folder],
                Some(1),
            ),
            (opened("!!!", "", ""), vec![notepad, ("", "")], None),
        ] {
            let shown = desk(&windows);
            let next = |since, runs| app.next(&shown, since, runs);
            let there = match its {
                // It is in front already.
                Some(0) => Next::There(0),
                Some(i) => Next::Bring(i),
                None => Next::Wait,
            };
            assert_eq!(next(FRONT, false), there, "{app:?} {windows:?}");
            // A moment before it may still come by itself.
            assert_eq!(next(FRONT / 4, false), Next::Wait, "{app:?}");
            if its.is_none() {
                assert_eq!(next(GIVES_UP, false), Next::GiveUp, "{app:?}");
            }
        }
    }

    #[test]
    fn a_new_window_is_the_apps_before_an_old_one() {
        let ms = Duration::from_millis;
        let bash = opened("Git Bash", "Git Bash", "git-bash.exe");
        let mut shown = desk(&[
            ("chrome.exe", "Inbox - Google Chrome"),
            ("mintty.exe", "MINGW64:/c/old"),
            ("mintty.exe", "MINGW64:/c/new"),
        ]);
        assert_eq!(bash.next(&shown, FRONT, true), Next::Wait);
        // Its process began just now. If Windows leaves the window behind the
        // others, it is not waited for any longer.
        (shown[2].is_new, shown[2].young, shown[2].seen) = (true, true, ms(100));
        assert_eq!(bash.next(&shown, ms(500), true), Next::Wait);
        shown[2].seen = KEPT_BACK;
        assert_eq!(bash.next(&shown, ms(1_400), true), Next::Bring(2));
        (shown[0].front, shown[2].front, shown[2].seen) = (false, true, ms(0));
        assert_eq!(bash.next(&shown, ms(100), true), Next::There(2));

        // One of a process that was there before, and called otherwise.
        let panel = opened("Control Panel", "Control Panel", "control.exe");
        let mut shown = desk(&[
            ("chrome.exe", "Inbox - Google Chrome"),
            ("explorer.exe", "All Control Panel Items"),
        ]);
        shown[1].is_new = true;
        assert_eq!(panel.next(&shown, FRONT, false), Next::Wait);
        assert_eq!(panel.next(&shown, GIVES_UP, false), Next::Bring(1));
        (shown[0].front, shown[1].front) = (false, true);
        assert_eq!(panel.next(&shown, ms(0), false), Next::There(1));

        // What was started has a window: another one that comes just now is of
        // something else.
        let notepad = opened("Notepad", "", "notepad.exe");
        let mut shown = desk(&[
            ("updater.exe", "An update is there"),
            ("notepad.exe", "old.txt - Notepad"),
            ("notepad.exe", "Untitled - Notepad"),
        ]);
        (shown[0].had_front, shown[0].is_new, shown[0].young) = (false, true, true);
        (shown[2].is_new, shown[2].own, shown[2].seen) = (true, true, ms(0));
        assert_eq!(notepad.next(&shown, ms(100), true), Next::Wait);
        shown[2].seen = KEPT_BACK;
        assert_eq!(notepad.next(&shown, ms(1_100), true), Next::Bring(2));
    }

    #[test]
    fn an_app_that_is_in_front_already_may_keep_its_window() {
        let ms = Duration::from_millis;
        for (app, window) in [
            (
                opened("Slack", "Slack", "slack.exe"),
                ("slack.exe", "general - Acme"),
            ),
            (
                opened("YouTube Music", "YouTube Music", "msedge_proxy.exe"),
                ("msedge.exe", "YouTube Music"),
            ),
            (
                opened("anaconda prompt", "Anaconda Prompt (miniconda3)", "cmd.exe"),
                ("WindowsTerminal.exe", "Anaconda Prompt (miniconda3)"),
            ),
        ] {
            let mut shown = desk(&[window, ("notepad.exe", "Untitled - Notepad")]);
            assert_eq!(app.next(&shown, ms(1_000), false), Next::Wait);
            assert_eq!(app.next(&shown, STAYS, false), Next::There(0));
            // What was started may open a window of its own.
            assert_eq!(app.next(&shown, STAYS, true), Next::Wait);
            // It comes to the front.
            shown[0].had_front = false;
            assert_eq!(app.next(&shown, ms(0), true), Next::There(0));
        }
        // Another window comes to the front by itself.
        let slack = opened("Slack", "Slack", "slack.exe");
        let mut shown = desk(&[("notepad.exe", "Untitled - Notepad")]);
        shown[0].had_front = false;
        assert_eq!(slack.next(&shown, ms(500), false), Next::Wait);
        assert_eq!(slack.next(&shown, FRONT, false), Next::There(0));
    }

    /// A window on another of the user's desktops, and an app from the Store
    /// that sleeps, are listed as if they could be seen.
    #[test]
    fn what_cannot_be_seen_is_the_apps_only_if_it_is_of_its_program() {
        let mail = ("chrome.exe", "Inbox - Google Chrome");
        let mut shown = desk(&[
            mail,
            ("ApplicationFrameHost.exe", "Slack"),
            ("slack.exe", "general - Acme"),
        ]);
        (shown[1].away, shown[2].away) = (true, true);
        let slack = opened("Slack", "Slack", "slack.exe");
        assert_eq!(slack.next(&shown, FRONT, false), Next::Bring(2));
        let slack = Opened::new("Slack", "Slack", None);
        assert_eq!(slack.next(&shown, FRONT, false), Next::Wait);
        shown[1].is_new = true;
        assert_eq!(slack.next(&shown, GIVES_UP, false), Next::GiveUp);
    }

    #[test]
    fn shortcuts_are_found_in_start_menu_folders_without_uninstallers() {
        let root = tempfile::tempdir().unwrap();
        let programs = root.path().join(r"Microsoft\Windows\Start Menu\Programs");
        let nested = programs.join("Slack Technologies");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("Slack.lnk"), b"").unwrap();
        std::fs::write(nested.join("Uninstall Slack.lnk"), b"").unwrap();
        std::fs::write(programs.join("readme.txt"), b"").unwrap();
        let dirs = start_menu_dirs(Some(root.path().to_path_buf()), None);
        let found = shortcuts(&dirs);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, "Slack");
        assert_eq!(start_menu_dirs(None, None), Vec::<PathBuf>::new());
    }
}

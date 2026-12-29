//! Opening apps and pages on Windows: which names and URLs deskmage hands
//! to the shell, and which Start menu shortcut a name means.
//!
//! An app is opened by name only: what the Start menu calls it ("Slack",
//! "Word", "Calculator"), or what Windows finds on its own (`notepad`,
//! `calc`). A path, a URL or a command line is refused, so `open_app` never
//! runs a file.

use std::path::{Path, PathBuf};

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

/// May a window be of the app that is opened by `name`? It is one of the
/// program `exe`, and has this `title`; `started` is the program that was
/// started for the name. That may be a launcher, which is called otherwise.
pub fn may_be_of(name: &str, started: Option<&str>, exe: &str, title: &str) -> bool {
    /// A program with a shorter name could be in any other name.
    const TELLS: usize = 3;
    let bare = |s: &str| -> String {
        let letters = s.chars().filter(|c| c.is_alphanumeric());
        letters.flat_map(char::to_lowercase).collect()
    };
    let name = bare(name);
    let program = bare(exe.rsplit_once('.').map_or(exe, |(stem, _)| stem));
    let alike = |a: &str, b: &str| b.len() >= TELLS && a.contains(b);
    let is_that = !exe.is_empty() && started.is_some_and(|s| s.eq_ignore_ascii_case(exe));
    // "Document1 - Word". A page about an app begins with its name.
    let titled = !name.is_empty() && bare(title).ends_with(&name);
    is_that || alike(&name, &program) || alike(&program, &name) || titled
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

    #[test]
    fn a_window_is_of_an_app_by_its_program_or_by_its_title() {
        for (name, started, exe, title) in [
            ("Google Chrome", Some("chrome.exe"), "chrome.exe", "Inbox"),
            ("7-Zip File Manager", Some("7zFM.exe"), "7zfm.exe", r"C:\"),
            // What was started is another program, or is not known.
            ("Discord", Some("Update.exe"), "Discord.exe", "Friends"),
            ("Microsoft Teams", Some("Update.exe"), "Teams.exe", "Chat"),
            ("Word", None, "WINWORD.EXE", "Document1 - Word"),
            (
                "LibreOffice Writer",
                Some("swriter.exe"),
                "soffice.bin",
                "Untitled 1 \u{2014} LibreOffice Writer",
            ),
        ] {
            assert!(may_be_of(name, started, exe, title), "{name}");
        }
        for (name, started, exe, title) in [
            (
                "Slack",
                Some("slack.exe"),
                "chrome.exe",
                "Slack | Pricing - Google Chrome",
            ),
            ("Google Chrome", Some("chrome.exe"), "explorer.exe", ""),
            (
                "Notepad",
                Some("notepad.exe"),
                "WindowsTerminal.exe",
                "deskmage",
            ),
            ("Tidal", None, "id.exe", "Sign in"),
            ("Tidal", None, "", ""),
        ] {
            assert!(!may_be_of(name, started, exe, title), "{name}");
        }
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

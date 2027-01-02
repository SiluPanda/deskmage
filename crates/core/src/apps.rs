//! What an app may be called: a part of its name, or the name that another
//! system has for it.
//!
//! [`crate::runner`] asks here when no app goes by the name in a step. A
//! planner cannot know what is installed, least of all a small one that has
//! mostly seen another system.

use crate::firewall::normalize::label_key;
use crate::snapshot::label_matches;

/// How many installed apps an error names. A new Mac has some 60, and the
/// one a planner needs may be the last of them.
pub const MAX_NAMED: usize = 100;

/// What comes with every system, by the names that systems give it.
const SAME: &[&[&str]] = &[
    &[
        "Files",
        "File Explorer",
        "Finder",
        "File Manager",
        "Windows Explorer",
        "Explorer",
    ],
    &["Text Editor", "Notepad", "TextEdit"],
    &[
        "Settings",
        "System Settings",
        "System Preferences",
        "Control Panel",
    ],
    &["System Monitor", "Task Manager", "Activity Monitor"],
];

/// All the names of what comes with every system and is called `name` on
/// one of them.
fn all_names(name: &str) -> Option<&'static [&'static str]> {
    let key = label_key(name);
    let row = SAME
        .iter()
        .find(|names| names.iter().any(|n| label_key(n) == key));
    row.copied()
}

/// Whether `name` is what some system calls an app that every system has.
/// Another app with that word in its name is not the one: "Settings" is
/// not "File Manager Settings".
pub fn is_everywhere(name: &str) -> bool {
    all_names(name).is_some()
}

/// The names that `name` may stand for, likeliest first: what other systems
/// call it ("Finder"), or else the only app of `installed` that is called so
/// but for the spaces ("Voice Memos" is VoiceMemos), or that has those words in
/// its name ("Chrome"). Of Google Chrome, Google Chrome Beta and Google
/// Chrome Canary it is the first, as the others are kinds of it.
pub fn other_names(name: &str, installed: &[String]) -> Vec<String> {
    let key = label_key(name);
    if key.is_empty() {
        return Vec::new();
    }
    if let Some(names) = all_names(name) {
        let others = names.iter().filter(|n| label_key(n) != key);
        return others.map(|n| n.to_string()).collect();
    }
    let in_one = |s: &str| s.replace(' ', "");
    let is_it = |a: &String| in_one(&label_key(a)) == in_one(&key);
    let it = only(installed.iter().filter(|a| is_it(a)));
    let it = it.or_else(|| plainest(installed.iter().filter(|a| in_name(a, &key)).collect()));
    it.cloned().into_iter().collect()
}

/// The only one of `all`, or the one whose name all the others begin with.
fn plainest(all: Vec<&String>) -> Option<&String> {
    let it = all.iter().min_by_key(|a| a.len())?;
    let begins = format!("{} ", label_key(it));
    let is_kind = |a: &&String| a == it || label_key(a).starts_with(&begins);
    all.iter().all(is_kind).then_some(*it)
}

fn only<T>(mut all: impl Iterator<Item = T>) -> Option<T> {
    all.next().filter(|_| all.next().is_none())
}

/// At most [`MAX_NAMED`] of `installed`: those that share a word with
/// `name` first, then the others in their order.
pub fn nearest(name: &str, installed: Vec<String>) -> Vec<String> {
    let key = label_key(name);
    let shares = |a: &String| key.split(' ').any(|w| !w.is_empty() && in_name(a, w));
    let (mut out, rest): (Vec<String>, Vec<String>) = installed.into_iter().partition(shares);
    out.extend(rest);
    out.truncate(MAX_NAMED);
    out
}

fn in_name(app: &str, words: &str) -> bool {
    label_matches(&label_key(app), words, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apps(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    #[test]
    fn a_part_of_a_name_means_the_only_app_with_it() {
        let mac = apps(&[
            "Google Chrome",
            "Microsoft Excel",
            "Microsoft Word",
            "Visual Studio Code",
        ]);
        assert_eq!(other_names("Chrome", &mac), ["Google Chrome"]);
        assert_eq!(other_names("word", &mac), ["Microsoft Word"]);
        assert_eq!(other_names("Microsoft", &mac), [""; 0], "which of them?");
        assert_eq!(other_names("Chr", &mac), [""; 0]);
        assert_eq!(other_names("Photoshop", &mac), [""; 0]);
        assert_eq!(other_names(" ", &mac), [""; 0]);
    }

    /// GitHub's Macs have Chrome twice, and so has who tries its next version.
    #[test]
    fn of_several_kinds_the_plain_one_is_meant() {
        let two = ["Google Chrome for Testing", "Google Chrome", "Notes"];
        assert_eq!(other_names("Chrome", &apps(&two)), ["Google Chrome"]);
        let beta = ["Firefox Nightly", "Google Chrome Beta"];
        assert_eq!(other_names("Chrome", &apps(&beta)), ["Google Chrome Beta"]);
        let kinds = apps(&["Google Chrome Beta", "Google Chrome Canary"]);
        assert_eq!(other_names("Chrome", &kinds), [""; 0], "which of them?");
        let more = apps(&["Microsoft Word", "Word Counter", "Microsoft Word Beta"]);
        assert_eq!(other_names("Word", &more), [""; 0], "one is no kind of it");
    }

    /// The Mac shows "Voice Memos", "Find My" and "Zoom" below the icons.
    #[test]
    fn a_name_is_known_without_its_spaces() {
        let mac = apps(&[
            "FindMy",
            "Photo Booth",
            "TextEdit",
            "VoiceMemos",
            "Voice Memos Helper",
            "zoom.us",
        ]);
        assert_eq!(other_names("Voice Memos", &mac), ["VoiceMemos"]);
        assert_eq!(other_names("find my", &mac), ["FindMy"]);
        assert_eq!(other_names("Photobooth", &mac), ["Photo Booth"]);
        assert_eq!(other_names("Text Edit", &mac), ["TextEdit"]);
        assert_eq!(other_names("Zoom", &mac), ["zoom.us"]);
    }

    #[test]
    fn what_every_system_has_is_known_by_all_its_names() {
        let gnome = apps(&["Calendar", "Files", "Text Editor"]);
        assert_eq!(other_names("Finder", &gnome)[0], "Files");
        assert_eq!(other_names("notepad", &gnome)[0], "Text Editor");
        assert_eq!(other_names("TextEdit", &gnome)[0], "Text Editor");
        assert!(!other_names("Finder", &gnome).contains(&"Finder".to_string()));
        let kde = apps(&["Dolphin", "System Settings"]);
        assert_eq!(other_names("Settings", &kde)[0], "System Settings");
        // An app that only has the word in its name is something else.
        let xfce = apps(&["File Manager Settings", "Text Editor"]);
        let names = other_names("Settings", &xfce);
        assert!(!names.iter().any(|n| xfce.contains(n)), "{names:?}");
        assert!(is_everywhere("settings") && !is_everywhere("File Manager Settings"));
        assert_eq!(other_names("Notes", &gnome), [""; 0], "no two names");
    }

    #[test]
    fn an_error_names_the_nearest_apps_first() {
        let names = apps(&["Calculator", "Google Chrome", "Google Maps", "Notes"]);
        assert_eq!(
            nearest("google sheets", names.clone()),
            ["Google Chrome", "Google Maps", "Calculator", "Notes"]
        );
        assert_eq!(nearest("Photoshop", names.clone()), names);
        let many: Vec<String> = (0..300).map(|i| format!("App {i}")).collect();
        assert_eq!(nearest("x", many).len(), MAX_NAMED);
    }
}

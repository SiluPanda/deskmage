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

/// The names that `name` may stand for, likeliest first: the only app of
/// `installed` with those words in its name ("Chrome"), then what other
/// systems call it ("Finder").
pub fn other_names(name: &str, installed: &[String]) -> Vec<String> {
    let key = label_key(name);
    if key.is_empty() {
        return Vec::new();
    }
    let mut with_it = installed.iter().filter(|a| in_name(a, &key));
    let only = with_it.next().filter(|_| with_it.next().is_none()).cloned();
    let same = SAME
        .iter()
        .find(|names| names.iter().any(|n| label_key(n) == key))
        .into_iter()
        .flat_map(|names| names.iter())
        .filter(|n| label_key(n) != key)
        .map(|n| n.to_string());
    let mut out: Vec<String> = Vec::new();
    for n in only.into_iter().chain(same) {
        if !out.contains(&n) {
            out.push(n);
        }
    }
    out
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

    #[test]
    fn what_every_system_has_is_known_by_all_its_names() {
        let gnome = apps(&["Calendar", "Files", "Text Editor"]);
        assert_eq!(other_names("Finder", &gnome)[0], "Files");
        assert_eq!(other_names("notepad", &gnome)[0], "Text Editor");
        assert_eq!(other_names("TextEdit", &gnome)[0], "Text Editor");
        assert!(!other_names("Finder", &gnome).contains(&"Finder".to_string()));
        // An app with the word in its name comes before.
        let kde = apps(&["Dolphin", "System Settings"]);
        assert_eq!(other_names("Settings", &kde)[0], "System Settings");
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

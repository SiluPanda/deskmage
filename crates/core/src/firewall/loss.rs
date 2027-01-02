//! What a step takes away of a text of several lines: a note, a letter, a
//! list. A planner changes a word in one by writing all of it anew. What it
//! leaves out is gone, and the app saves that like any other change.

use std::collections::HashMap;
use std::fmt;
use std::sync::LazyLock;

use super::normalize::label_key;
use crate::keys::{Key, KeyCombo, Modifier, NamedKey};
use crate::snapshot::{is_shortened, unshown};

/// Fewer words than this on one line are a draft, and soon typed again.
const A_FEW: usize = 12;

/// The same for words on several lines. A list may be as short as this.
const A_LIST: usize = 3;

/// Much of a text goes, or a part of it that its planner has not read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loss {
    /// So many of the words that are there.
    Words { gone: usize, of: usize },
    /// Most of a text so long that nobody counted its words.
    Most,
    /// What its planner was not shown.
    Unread,
    /// A document, of which only the paragraph with the cursor is known.
    All,
}

impl fmt::Display for Loss {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Loss::Words { gone, of } if gone == of => write!(f, "all {of} words of this text"),
            Loss::Words { gone, of } => write!(f, "{gone} of the {of} words of this text"),
            Loss::Most => f.write_str("most of this text"),
            Loss::Unread => f.write_str("a part of this text that was not read"),
            Loss::All => f.write_str("all of the text here"),
        }
    }
}

impl Loss {
    /// What is lost where `new` takes the place of `old`, if that is much.
    pub fn between(old: &str, new: &str) -> Option<Loss> {
        let lines = old.lines().filter(|l| !l.trim().is_empty()).count();
        let of = words(old).len();
        if of < if lines < 2 { A_FEW } else { A_LIST } {
            return None;
        }
        let mut left: HashMap<&str, usize> = HashMap::new();
        for w in words(new) {
            *left.entry(w).or_default() += 1;
        }
        let mut gone_of = |part: &str| {
            let gone = |w: &&str| match left.get_mut(*w) {
                Some(n) if *n > 0 => {
                    *n -= 1;
                    false
                }
                _ => true,
            };
            words(part).into_iter().filter(gone).count()
        };
        // Nobody means to change what they have not seen. (To put a word in
        // the place of another in all of a text is no cut, though.)
        let middle = unshown(old).unwrap_or(0..0);
        let read = gone_of(&old[..middle.start]) + gone_of(&old[middle.end..]);
        let middle = &old[middle];
        let unread = gone_of(middle);
        // A word that is half in the middle was counted twice.
        let gone = (read + unread).min(of);
        if gone > 0 && gone * 2 >= of {
            Some(match is_shortened(old) {
                true => Loss::Most,
                false => Loss::Words { gone, of },
            })
        } else if is_shortened(old) || unread * 4 > words(middle).len() {
            Some(Loss::Unread)
        } else {
            None
        }
    }
}

/// The words of `s`. Where none are marked, as in Chinese, each character
/// counts as one.
fn words(s: &str) -> Vec<&str> {
    let unmarked = |c: char| {
        matches!(c, '\u{0E00}'..='\u{0EFF}' | '\u{2E80}'..='\u{9FFF}'
            | '\u{F900}'..='\u{FAFF}' | '\u{20000}'..='\u{3FFFF}')
    };
    let mut out = Vec::new();
    for run in s.split_whitespace() {
        let mut from = 0;
        for (i, c) in run.char_indices().filter(|(_, c)| unmarked(*c)) {
            let next = i + c.len_utf8();
            out.extend(
                [&run[from..i], &run[i..next]]
                    .into_iter()
                    .filter(|w| !w.is_empty()),
            );
            from = next;
        }
        out.extend(Some(&run[from..]).filter(|w| !w.is_empty()));
    }
    out
}

/// Is this a shortcut, with Command or Control?
fn is_command(combo: &KeyCombo) -> bool {
    combo.mods.contains(Modifier::Command) || combo.mods.contains(Modifier::Control)
}

/// Does this key choose a text from the cursor to its beginning, or to its
/// end? Where the cursor is, nobody tells: that may be all of it.
pub fn chooses_on(combo: &KeyCombo) -> bool {
    use NamedKey::{Down, End, Home, Up};
    let far = matches!(combo.key, Key::Named(Home | End | Up | Down));
    far && is_command(combo) && combo.mods.contains(Modifier::Shift)
}

/// Is this a command after which what was chosen in a text still is, as when
/// it is copied, made bold, or saved?
pub fn leaves_chosen(combo: &KeyCombo) -> bool {
    let command = matches!(combo.key, Key::Char(_)) && is_command(combo);
    // Undo and redo may put back what was there.
    combo.key == Key::Named(NamedKey::Escape)
        || command && !overwrites(combo) && !matches!(combo.key, Key::Char('z' | 'y'))
}

/// Does this key put something in the place of what is chosen, or take that
/// away?
pub fn overwrites(combo: &KeyCombo) -> bool {
    use NamedKey::{Delete, ForwardDelete, Return, Space, Tab};
    match combo.key {
        Key::Named(Delete | ForwardDelete) => true,
        Key::Named(Return | Space | Tab) => !is_command(combo),
        // Cut, and paste.
        Key::Char('x' | 'v') if is_command(combo) => true,
        Key::Char(_) => !is_command(combo),
        _ => false,
    }
}

/// How an app says that a file is there already.
const IS_THERE: &str = "\
    already exists|already exist|already has a file|already contains|already an item|\
    bereits vorhanden|existiert bereits|schon vorhanden|existiert schon|\
    ya existe|ya existen|existe déjà|existent déjà|esiste già|já existe|bestaat al|\
    już istnieje|уже существует|已存在|已经存在|既に存在|すでに存在|이미 있|이미 존재";

/// Buttons that put another in its place. In some apps they only say "Yes".
const REPLACES: &str = "\
    replace|overwrite|ersetzen|überschreiben|reemplazar|sobrescribir|remplacer|écraser|\
    sostituisci|sovrascrivi|substituir|sobrescrever|vervangen|overschrijven|zastąp|nadpisz|\
    заменить|перезаписать|替换|覆盖|置き換え|上書き|대치|바꾸|덮어쓰";
const YES: &str = "yes|ja|sí|oui|sì|sim|tak|да|是|はい|예";

fn keys(words: &str) -> Vec<String> {
    words.split('|').map(label_key).collect()
}

/// Whether a button of this name may put something in the place of a file. What
/// is around it has to tell ([`asks_to_replace`]): a search replaces words.
pub fn may_replace(button: &str) -> bool {
    static KEYS: LazyLock<Vec<String>> = LazyLock::new(|| [keys(REPLACES), keys(YES)].concat());
    let button = label_key(button);
    KEYS.iter().any(|k| match button.strip_prefix(&**k) {
        // "Yes, replace it", but not "Yesterday".
        Some(rest) => !k.is_ascii() || rest.is_empty() || rest.starts_with(' '),
        None => false,
    })
}

/// Whether the texts around such a button ask what is to become of a file that
/// is there: "“ideas.txt” already exists. Do you want to replace it?"
pub fn asks_to_replace<'a>(texts: impl Iterator<Item = &'a str>) -> bool {
    static THERE: LazyLock<Vec<String>> = LazyLock::new(|| keys(IS_THERE));
    static REPLACED: LazyLock<Vec<String>> = LazyLock::new(|| keys(REPLACES));
    let all: Vec<String> = texts.map(label_key).collect();
    let says = |words: &[String]| all.iter().any(|t| words.iter().any(|w| t.contains(&**w)));
    says(&THERE) && says(&REPLACED)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::{MAX_VALUE, SHOWN_TEXT, shorten_value};

    #[test]
    fn most_of_a_text_that_goes_is_a_loss() {
        let list = "passport\ncharger\nsocks";
        for (new, gone) in [("\nsocks", 2), ("", 3), ("hat and gloves", 3)] {
            let all = Some(Loss::Words { gone, of: 3 });
            assert_eq!(Loss::between(list, new), all, "{new:?}");
        }
        // A line that goes, a word that is another one, and more text.
        for new in [
            "passport\ncharger",
            "passport\ncharger\nsandals",
            "passport\ncharger\nsocks\nhat",
            list,
        ] {
            assert_eq!(Loss::between(list, new), None, "{new:?}");
        }
        let letter = "Dear Ana, thank you for the book. I will read it on the train.";
        assert!(Loss::between(letter, "Dear Ana,").is_some());
        assert_eq!(Loss::between(letter, &letter.replace("train", "bus")), None);
    }

    #[test]
    fn a_draft_of_a_few_words_is_none() {
        for old in [
            "",
            "\n\n",
            "see you soon",
            "Type a message",
            "1764",
            "ab\ncd",
        ] {
            assert_eq!(Loss::between(old, "ok"), None, "{old:?}");
        }
    }

    #[test]
    fn a_text_without_spaces_has_words_too() {
        let old = "明天下午三点在图书馆见面,请带上笔记本。";
        assert_eq!(Loss::between(old, &old.replace("三", "四")), None);
        assert!(Loss::between(old, "好的").is_some());
        assert_eq!(words("um 14時 da"), ["um", "14", "時", "da"]);
    }

    /// A planner that was shown the beginning and the end of a text, and
    /// writes those, loses the rest.
    #[test]
    fn what_was_not_read_may_not_go() {
        let line = |i: usize| format!("Day {i}: we walked to stop{i} and had soup{i}.\n");
        let long: String = (0..60).map(line).collect();
        let part = unshown(&long).unwrap();
        assert!(part.len() > 400 && long.chars().count() > SHOWN_TEXT);
        let cut = format!("{}{}", &long[..part.start], &long[part.end..]);
        assert_eq!(Loss::between(&long, &cut), Some(Loss::Unread));
        // Changed all over, and not cut.
        assert_eq!(Loss::between(&long, &long.replace("soup3", "rice3")), None);
        let more = format!("{long}The end.");
        assert_eq!(Loss::between(&long, &more), None);
        // Wherever it is cut, no word counts twice.
        let of = words(&long).len();
        let all = Loss::between(&long, "").unwrap();
        assert_eq!(all, Loss::Words { gone: of, of });
        assert_eq!(all.to_string(), format!("all {of} words of this text"));
        // Of a very long one not even the snapshot has all.
        let longer = shorten_value("word ".repeat(MAX_VALUE));
        assert_eq!(Loss::between(&longer, &longer), Some(Loss::Unread));
        assert_eq!(Loss::between(&longer, "word"), Some(Loss::Most));
    }

    #[test]
    fn keys_that_choose_a_text() {
        for combo in ["ctrl+shift+Home", "ctrl+shift+End", "cmd+shift+Up"] {
            let combo = combo.parse().unwrap();
            assert!(chooses_on(&combo) && !overwrites(&combo), "{combo}");
        }
        for combo in ["ctrl+Home", "shift+Home", "shift+Right", "ctrl+shift+Right"] {
            assert!(!chooses_on(&combo.parse().unwrap()), "{combo}");
        }
        for combo in ["ctrl+c", "cmd+b", "ctrl+shift+s"] {
            assert!(leaves_chosen(&combo.parse().unwrap()), "{combo}");
        }
        for combo in ["shift+c", "ctrl+x", "cmd+v", "ctrl+z", "Right", "ctrl+End"] {
            assert!(!leaves_chosen(&combo.parse().unwrap()), "{combo}");
        }
    }

    #[test]
    fn keys_that_take_the_place_of_what_is_chosen() {
        for (combo, yes) in [
            ("Delete", true),
            ("ForwardDelete", true),
            ("ctrl+Delete", true),
            ("Return", true),
            ("Space", true),
            ("x", true),
            ("shift+x", true),
            ("ctrl+x", true),
            ("cmd+v", true),
            ("ctrl+shift+v", true),
            ("ctrl+c", false),
            ("ctrl+s", false),
            ("cmd+b", false),
            ("Right", false),
            ("End", false),
            ("Escape", false),
        ] {
            let combo: KeyCombo = combo.parse().unwrap();
            assert_eq!(overwrites(&combo), yes, "{combo}");
        }
    }

    #[test]
    fn a_file_that_is_there_is_known_in_many_languages() {
        for (button, texts) in [
            (
                "Replace",
                &["A file named “ideas.txt” already exists. Do you want to replace it?"][..],
            ),
            (
                "Yes",
                &["ideas.txt already exists.\nDo you want to replace it?"],
            ),
            (
                "Replace the file in the destination",
                &["The destination already has a file named “ideas.txt”"],
            ),
            (
                "Ersetzen",
                &["„Ideen.txt“ ist bereits vorhanden. Möchtest du es ersetzen?"],
            ),
            (
                "Ja",
                &[
                    "Ideen.txt ist bereits vorhanden.",
                    "Möchten Sie sie ersetzen?",
                ],
            ),
            (
                "Remplacer",
                &["« idées.txt » existe déjà. Voulez-vous le remplacer ?"],
            ),
            ("Sí", &["ideas.txt ya existe. ¿Desea reemplazarlo?"]),
            ("替换", &["“ideas.txt”已存在。您要替换它吗？"]),
            (
                "置き換える",
                &["“ideas.txt”はすでに存在します。置き換えますか？"],
            ),
        ] {
            assert!(may_replace(button), "{button}");
            let texts = texts.iter().copied().chain([button]);
            assert!(asks_to_replace(texts), "{button}");
        }
        for button in [
            "Cancel",
            "Keep Both",
            "Yesterday",
            "Save",
            "Replacement parts",
            "",
        ] {
            assert!(!may_replace(button), "{button}");
        }
        // Words of a text, and a question about something else.
        for texts in [
            &["Find", "Replace", "Replace All"][..],
            &["An account with this address already exists."],
            &["Do you want to replace the battery?"],
        ] {
            assert!(!asks_to_replace(texts.iter().copied()), "{texts:?}");
        }
    }
}

//! Takes something out of a plain text: "remove socks from Packing list.txt".
//! A small model would have to write all the rest anew for that, and writes
//! what is to go instead. Where that is a line of the text in front, nobody
//! has to be asked.

use deskmage_core::action::Action;
use deskmage_core::firewall::is_terminal;
use deskmage_core::snapshot::{AppContext, Element, holds_a_text, is_shortened};

use super::{named, typed_into, value_of};
use crate::planner::{Did, TaskView};
use crate::task::{order_to_save, saves};

/// Editors for plain text, whose field has all of it. To write that anew takes
/// nothing away but what is to go: there are no bold words, and no boxes to
/// tick. (An editor for programs may show a part of the text there.)
const EDITORS: &[&str] = &[
    "coteditor",
    "featherpad",
    "gedit",
    "leafpad",
    "mousepad",
    "notepad",
    "pluma",
    "text editor",
    "xed",
];

/// Apple's editor has rich texts too. With these files it has a plain one.
const RICH: &str = "textedit";
const FILES: &[&str] = &[
    ".cfg",
    ".conf",
    ".csv",
    ".ini",
    ".log",
    ".markdown",
    ".md",
    ".text",
    ".txt",
];

/// What is asked before the order itself.
const POLITE: &[&str] = &["can", "could", "just", "now", "please", "would", "you"];

/// All of a text.
const ALL: &[&str] = &[
    "all",
    "all its text",
    "all lines",
    "all of it",
    "all of the text",
    "all text",
    "all the lines",
    "all the text",
    "all the words",
    "everything",
    "the content",
    "the contents",
    "the entire text",
    "the text",
    "the whole text",
];

/// Words for any text, or for its kind of file.
const ANY_TEXT: &[&str] = &[
    "a", "called", "document", "file", "here", "it", "list", "md", "my", "named", "note", "notes",
    "our", "text", "that", "the", "this", "txt", "your",
];

/// What stands before an entry of a list.
const MARKS: &[&str] = &[
    "- [ ]", "- [x]", "- [X]", "* [ ]", "* [x]", "* [X]", "[ ]", "[x]", "[X]", "☐", "☑", "☒", "-",
    "*", "•", "–", "—", "+", "·",
];

/// A line that has what is to go among other words is meant if it has no more
/// words than this: "wool socks", but no sentence.
const FEW: usize = 6;

/// A step that takes something out of a text.
pub struct Gone {
    pub step: Action,
    /// The text without it.
    left: String,
    said: String,
    /// How often that was said: before the file was saved, and then.
    told: u32,
}

impl Gone {
    /// The step that does what the request wants, if that is all it wants,
    /// and what is to go is in the text in front.
    pub fn of(view: &TaskView) -> Option<Gone> {
        let screen = view.screen.as_deref()?;
        let (_, front) = screen.apps.first()?;
        if !is_plain(front) || is_terminal(front) {
            return None;
        }
        let mut fields = screen.elements.iter().filter(|e| has_a_text(e));
        let field = fields.next().filter(|_| fields.next().is_none())?;
        let text = field.value.as_deref().filter(|t| !is_shortened(t))?;
        let title = front.window_title.as_deref().unwrap_or_default();
        let (left, said) = ways(&view.request).into_iter().find_map(|way| {
            let place = way.place.as_deref().unwrap_or_default();
            let (left, what) = is_here(place, title, text)
                .then(|| without(&way.what, text))
                .flatten()?;
            Some((left, told(&what, place)))
        })?;
        let step = Action::SetValue {
            target: named(field),
            value: left.clone(),
        };
        step.validate().ok()?;
        Some(Gone {
            step,
            left,
            said,
            told: 0,
        })
    }

    /// What to say, once it is gone.
    pub fn done(&mut self, view: &TaskView) -> Option<String> {
        let same = |a: &str, b: &str| a.trim_end().lines().eq(b.trim_end().lines());
        let mut fields = view.screen.as_deref()?.elements.iter();
        fields
            .find(|e| typed_into(e) && same(e.value.as_deref().unwrap_or_default(), &self.left))?;
        self.told += 1;
        if self.told > 2 {
            return None;
        }
        let saved = view
            .did
            .iter()
            .any(|d| matches!(d, Did::Step { action, failed: None, .. } if saves(action)));
        let saved = if saved { ", and the file is saved" } else { "" };
        Some(format!("Done: {}{saved}.\n", self.said))
    }
}

/// Is the text in this window plain?
fn is_plain(app: &AppContext) -> bool {
    let name = app.name.to_lowercase();
    let title = app.window_title.as_deref().unwrap_or_default();
    let mut words = title.split_whitespace();
    let file = |w: &str| {
        let w = w.trim_matches(|c: char| !c.is_alphanumeric());
        FILES.iter().any(|f| w.to_lowercase().ends_with(f))
    };
    EDITORS.contains(&name.trim_end_matches(".exe")) || name == RICH && words.any(file)
}

fn has_a_text(e: &Element) -> bool {
    typed_into(e) && e.enabled && !e.is_secure() && holds_a_text(&e.role, value_of(e))
}

/// A way to read a request: what is to go, and from where.
struct Way {
    what: Vec<String>,
    place: Option<Vec<String>>,
}

fn ways(request: &str) -> Vec<Way> {
    let mut words: Vec<&str> = request.split_whitespace().collect();
    if let Some(i) = order_to_save(request) {
        words.truncate(i);
        while words
            .last()
            .is_some_and(|w| ["and", "then", ""].contains(&bare(w).as_str()))
        {
            words.pop();
        }
    }
    let own = |w: &[&str]| -> Vec<String> { w.iter().map(ToString::to_string).collect() };
    let polite = |w: &mut Vec<&str>| {
        let n = w.iter().take_while(|w| POLITE.contains(&bare(w).as_str()));
        let n = n.count();
        w.drain(..n);
    };
    polite(&mut words);
    // "in Shopping.txt, remove candles"
    let mut first = None;
    if words
        .first()
        .is_some_and(|w| ["from", "in", "on"].contains(&bare(w).as_str()))
        && let Some(comma) = words.iter().position(|w| w.ends_with(','))
    {
        first = Some(own(&words[1..=comma]));
        words.drain(..=comma);
        polite(&mut words);
    }
    let said: Vec<String> = words.iter().map(|w| bare(w)).collect();
    let at = |i: usize| said.get(i).map_or("", String::as_str);
    let (verb, takes) = match (at(0), at(1), at(2)) {
        ("remove" | "delete" | "erase" | "strike" | "clear", ..) => (1, false),
        ("get", "rid", "of") => (3, false),
        ("take", "out" | "off", _) => (2, true),
        ("take", ..) => (1, true),
        _ => return Vec::new(),
    };
    let mut out = Vec::new();
    for i in verb + 1..words.len() {
        let after = match at(i) {
            "out" if at(i + 1) == "of" => i + 2,
            "from" | "off" => i + 1,
            "in" | "on" if !takes => i + 1,
            _ => continue,
        };
        out.push(Way {
            what: own(&words[verb..i]),
            place: Some(own(&words[after.min(words.len())..])),
        });
    }
    let rest = own(&words[verb.min(words.len())..]);
    if !takes || first.is_some() {
        out.push(Way {
            what: rest.clone(),
            place: first,
        });
    }
    // "clear Shopping.txt"
    if at(0) == "clear" && !rest.is_empty() {
        out.push(Way {
            what: vec!["everything".into()],
            place: Some(rest),
        });
    }
    out
}

fn bare(word: &str) -> String {
    let w = word.trim_matches(|c: char| !c.is_alphanumeric());
    w.to_lowercase()
}

/// The name of a place, without the folder: "Packing list.txt" of "Packing
/// list.txt in Documents".
fn name_of(place: &[String]) -> &[String] {
    let folder = |w: &String| ["in", "inside", "on", "under"].contains(&bare(w).as_str());
    let n = place.iter().skip(1).position(folder);
    &place[..n.map_or(place.len(), |n| n + 1)]
}

/// Is `place` the text in front, by its title or its first line?
fn is_here(place: &[String], title: &str, text: &str) -> bool {
    let place = name_of(place);
    let any = |w: &&String| ANY_TEXT.contains(&bare(w).as_str());
    let any = place.iter().take_while(any).count();
    // A file goes by all of its name. Windows may hide what it ends with.
    let file = |name: &[String]| {
        let name = name.join(" ").to_lowercase();
        let name = name.trim_matches(|c: char| !c.is_alphanumeric());
        let (stem, end) = name.rsplit_once('.')?;
        (!end.is_empty() && !end.contains(char::is_whitespace)).then(|| stem.to_string())
    };
    if let Some(whole) = file(place) {
        let title = title.to_lowercase();
        let title = title.trim_start_matches(|c: char| !c.is_alphanumeric());
        let is = |stem: &String| {
            let rest = title.strip_prefix(stem.as_str());
            rest.is_some_and(|r| !r.starts_with(char::is_alphanumeric))
        };
        // "the file Shopping.txt", but also "My list.txt".
        return is(&whole) || file(&place[any..]).is_some_and(|stem| is(&stem));
    }
    let head = text.lines().find(|l| !l.trim().is_empty());
    let known = [title, head.unwrap_or_default()].map(split).concat();
    let mut own = split(&place.join(" ")).into_iter();
    own.all(|w| ANY_TEXT.contains(&w.as_str()) || known.contains(&w))
}

/// The words of `s`, in lower case.
fn split(s: &str) -> Vec<String> {
    let all = s.split(|c: char| !c.is_alphanumeric());
    all.filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// `text` without `what`, and the lines that went (none: all of it).
fn without(what: &[String], text: &str) -> Option<(String, Vec<String>)> {
    let said = what.join(" ");
    let plain = said.trim_matches(|c: char| !c.is_alphanumeric());
    if ALL.contains(&plain.to_lowercase().as_str()) {
        return (!text.trim().is_empty()).then(|| (String::new(), Vec::new()));
    }
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let whole = find(&said, &lines);
    let gone = whole.or_else(|| {
        let parts = said.replace(" and ", ",").replace(" & ", ",");
        let parts = parts.split(',').filter(|p| !p.trim().is_empty());
        let found: Option<Vec<_>> = parts.map(|p| find(p, &lines)).collect();
        found.map(|f| f.concat()).filter(|f| !f.is_empty())
    })?;
    // The numbers after it would no longer be right.
    let numbered = |i: usize| lines.get(i).is_some_and(|l| number(l) > 0);
    let last = |i: usize| (i + 1..lines.len()).all(|n| gone.contains(&n) || !numbered(n));
    if gone.iter().any(|&i| numbered(i) && !last(i)) {
        return None;
    }
    let left = (0..lines.len()).filter(|i| !gone.contains(i));
    let mut left: String = left.map(|i| lines[i]).collect();
    if !text.ends_with('\n') && left.ends_with('\n') {
        left.pop();
        left.truncate(left.strip_suffix('\r').map_or(left.len(), str::len));
    }
    let mut gone: Vec<String> = gone.iter().map(|&i| item(lines[i]).to_string()).collect();
    gone.dedup();
    Some((left, gone))
}

/// The lines that `what` means.
fn find(what: &str, lines: &[&str]) -> Option<Vec<usize>> {
    let mut words: Vec<String> = what.split_whitespace().map(bare).collect();
    let first = |w: &[String], any: &[&str]| w.first().is_some_and(|w| any.contains(&w.as_str()));
    while words.len() > 1 && first(&words, &["a", "all", "an", "any", "my", "some", "the"]) {
        words.remove(0);
    }
    let blank = |i: &usize| lines[*i].trim().is_empty();
    if let [a, b] = &words[..] {
        // "line 3", and "the last line"
        let at = match (a.as_str(), b.as_str()) {
            ("line", n) if n.parse::<usize>().is_ok() => n.parse::<usize>().ok()?.checked_sub(1),
            ("first", "entry" | "item" | "line") => (0..lines.len()).find(|i| !blank(i)),
            ("last", "entry" | "item" | "line") => (0..lines.len()).rfind(|i| !blank(i)),
            _ => Some(usize::MAX),
        }?;
        if at != usize::MAX {
            return (at < lines.len() && !blank(&at)).then(|| vec![at]);
        }
    }
    // "the line about Rome"
    let line = words.len() > 1 && first(&words, &["entry", "item", "line"]);
    if line {
        words.remove(0);
        let leads = ["about", "for", "of", "says", "saying", "that", "with"];
        while words.len() > 1 && first(&words, &leads) {
            words.remove(0);
        }
    }
    let what = split(&words.join(" "));
    if what.is_empty() {
        return None;
    }
    let all: Vec<Vec<String>> = lines.iter().map(|l| split(item(l))).collect();
    let these = |fits: &dyn Fn(&Vec<String>) -> bool| -> Vec<usize> {
        (0..all.len()).filter(|&i| fits(&all[i])).collect()
    };
    let same = these(&|l| *l == what);
    if !same.is_empty() {
        return Some(same);
    }
    let has = these(&|l| l.windows(what.len()).any(|w| w == what));
    // In a letter, a word is to go, and not its line.
    let sentence = |l: &&str| l.trim_end().ends_with(['.', ',', '!', '?']);
    let list = !lines.iter().any(sentence);
    let one = has.len() == 1 && (line || list && all[has[0]].len() <= FEW);
    one.then_some(has)
}

/// What an entry of a list says.
fn item(line: &str) -> &str {
    let line = line.trim();
    let line = &line[number(line)..];
    let rest = MARKS.iter().find_map(|m| line.strip_prefix(m));
    let rest = rest.filter(|r| r.starts_with(char::is_whitespace));
    rest.unwrap_or(line).trim()
}

/// How much of a line is its number: "3. ", or "3) ".
fn number(line: &str) -> usize {
    let line = line.trim_start();
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    let mark = line[digits..].starts_with(". ") || line[digits..].starts_with(") ");
    if digits > 0 && mark { digits + 2 } else { 0 }
}

/// What to say when `gone` (or all) is out of `place`.
fn told(gone: &[String], place: &[String]) -> String {
    let quotes = ['"', '\'', '“', '”', '‘', '’', ',', '!', '?'];
    let words = name_of(place).iter().map(|w| w.trim_matches(quotes));
    let words: Vec<&str> = words.map(|w| w.trim_end_matches('.')).collect();
    // "Shopping.txt" of "the file Shopping.txt"
    let more = ["the", "file", "document", "called", "named"];
    let more = words.iter().take_while(|w| more.contains(w)).count();
    let file = words[more..].last().is_some_and(|w| w.contains('.'));
    let mut name = words[if file { more } else { 0 }..].join(" ");
    for own in ["my ", "this ", "that ", "our ", "your "] {
        if let Some(rest) = name.strip_prefix(own) {
            name = format!("the {rest}");
        }
    }
    if name.is_empty() || ["here", "it"].contains(&name.as_str()) {
        name = "the text".into();
    }
    let quoted: Vec<String> = gone.iter().map(|g| format!("“{g}”")).collect();
    match &quoted[..] {
        [] => {
            let mut c = name.chars();
            let first = c.next().map(|c| c.to_uppercase().to_string());
            format!("{}{} is empty now", first.unwrap_or_default(), c.as_str())
        }
        [one] => format!("{one} is no longer in {name}"),
        [all @ .., last] => format!("{} and {last} are no longer in {name}", all.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = "passport\ncharger\nsocks\nwool hat\nsalt and pepper\n";

    fn takes(request: &str, title: &str, text: &str) -> Option<(String, String)> {
        ways(request).into_iter().find_map(|w| {
            let place = w.place.as_deref().unwrap_or_default();
            let (left, gone) = is_here(place, title, text)
                .then(|| without(&w.what, text))
                .flatten()?;
            Some((left, told(&gone, place)))
        })
    }

    #[test]
    fn a_line_is_taken_out_of_a_list() {
        let title = "Packing list.txt (~/Documents) - Text Editor";
        let without = |l: &str| LIST.replace(&format!("{l}\n"), "");
        for (request, gone, said) in [
            (
                "remove socks from Packing list.txt in Documents and save it",
                "socks",
                "“socks” is no longer in Packing list.txt",
            ),
            (
                "Please take the charger off my packing list",
                "charger",
                "“charger” is no longer in the packing list",
            ),
            (
                "in Packing list.txt in Documents, delete the hat, then save the file",
                "wool hat",
                "“wool hat” is no longer in Packing list.txt",
            ),
            (
                "remove \"Socks\".",
                "socks",
                "“socks” is no longer in the text",
            ),
            (
                "get rid of the line about salt in this list",
                "salt and pepper",
                "“salt and pepper” is no longer in the list",
            ),
            (
                "delete salt and pepper from the list",
                "salt and pepper",
                "“salt and pepper” is no longer in the list",
            ),
            (
                "take the passport out of the list",
                "passport",
                "“passport” is no longer in the list",
            ),
            (
                "delete line 3 in the file \"Packing list.txt\"",
                "socks",
                "“socks” is no longer in Packing list.txt",
            ),
            (
                "remove the last item from the list",
                "salt and pepper",
                "“salt and pepper” is no longer in the list",
            ),
            ("clear socks", "socks", "“socks” is no longer in the text"),
        ] {
            let all = Some((without(gone), said.to_string()));
            assert_eq!(takes(request, title, LIST), all, "{request}");
        }
        let two = takes("remove socks and the passport from my list", title, LIST);
        let (left, said) = two.unwrap();
        assert_eq!(left, "charger\nwool hat\nsalt and pepper\n");
        assert_eq!(said, "“socks” and “passport” are no longer in the list");
    }

    #[test]
    fn what_is_not_clear_is_left_to_the_model() {
        let title = "Packing list.txt (~/Documents) - Text Editor";
        for request in [
            "remove gloves from Packing list.txt",
            "remove socks and gloves from Packing list.txt",
            "remove socks from Shopping.txt",
            "remove socks from the shopping list",
            "remove socks from Packing list.txt and add sandals",
            "take socks to Ana",
            "add socks to Packing list.txt",
            "change socks to sandals in Packing list.txt",
            "delete Packing list.txt",
            "delete line 9",
            "clear socks from the drawer",
            "remove",
            "clear",
            "",
        ] {
            assert_eq!(takes(request, title, LIST), None, "{request}");
        }
        for (request, title) in [
            (
                "remove socks from list.txt",
                "Packing list.txt - Text Editor",
            ),
            ("remove socks from Pack.txt", "Packing.txt - Text Editor"),
        ] {
            assert_eq!(takes(request, title, LIST), None, "{request}");
        }
        // More than one line may be meant, or a word in a sentence.
        let hats = "wool hat\nsun hat\n";
        assert_eq!(takes("remove hat from the list", title, hats), None);
        let letter = "Dear Ana,\nI have packed my hat and all of my socks for the trip.\n";
        assert_eq!(takes("remove socks from this text", title, letter), None);
        let letter = "Dear Ana,\nthank you for the book.\nLove, Ben\n";
        assert_eq!(
            takes("remove Ana from this letter.txt", "this letter.txt", letter),
            None
        );
        assert_eq!(takes("remove Ben from the text", title, letter), None);
        // The numbers after it would be wrong.
        let numbers = "1. passport\n2. charger\n3. socks\n";
        assert_eq!(takes("remove charger from the list", title, numbers), None);
        let last = takes("remove socks from the list", title, numbers);
        assert_eq!(last.unwrap().0, "1. passport\n2. charger\n");
    }

    #[test]
    fn the_rest_stays_as_it_is() {
        let title = "todo.md - Notepad";
        for (text, left) in [
            (
                "- [ ] milk\n- [x] socks\n- [ ] tea",
                "- [ ] milk\n- [ ] tea",
            ),
            ("milk\nsocks", "milk"),
            ("milk\r\nsocks\r\ntea\r\n", "milk\r\ntea\r\n"),
            ("milk\r\nsocks", "milk"),
            ("socks\n\n  tea  \nsocks\n", "\n  tea  \n"),
            ("• socks\n• tea\n", "• tea\n"),
        ] {
            let done = takes("remove socks from todo", title, text);
            assert_eq!(done.map(|d| d.0).as_deref(), Some(left), "{text:?}");
        }
    }

    #[test]
    fn all_of_a_text_can_go() {
        let title = "Letter to Ana.txt - Text Editor";
        let letter = "Dear Ana,\nthank you.\n";
        for request in [
            "delete all the text in Letter to Ana.txt in Documents and save it",
            "clear Letter to Ana.txt",
            "in Letter to Ana.txt, remove everything",
        ] {
            let (left, said) = takes(request, title, letter).unwrap();
            assert_eq!(
                (left.as_str(), said.as_str()),
                ("", "Letter to Ana.txt is empty now")
            );
            assert_eq!(takes(request, "Notes.txt - Text Editor", letter), None);
            assert_eq!(takes(request, title, "\n"), None);
        }
    }

    #[test]
    fn only_plain_texts_are_written_anew() {
        let app = |name: &str, title: &str| AppContext {
            name: name.into(),
            window_title: Some(title.into()),
            ..AppContext::default()
        };
        for (name, title) in [
            ("Text Editor", "Untitled Document 1"),
            ("Notepad", "Packing list - Notepad"),
            ("notepad.exe", "Packing list - Notepad"),
            ("TextEdit", "Packing list.txt — Edited"),
        ] {
            assert!(is_plain(&app(name, title)), "{name} {title}");
        }
        for (name, title) in [
            ("Notes", "Shopping"),
            ("TextEdit", "Letter.rtf"),
            ("LibreOffice Writer", "Packing list.odt"),
            // These show a part of the text.
            ("Code", "● notes.md — trip"),
            ("Notepad++", "notes.txt - Notepad++"),
            ("Google Chrome", "notes.txt"),
        ] {
            assert!(!is_plain(&app(name, title)), "{name} {title}");
        }
    }
}

//! Takes something out of a text: "remove socks from Packing list.txt". Where
//! that is a line of the text, nobody has to be asked which.

use super::plain::{Edited, Here, Order, bare, called, split};

const VERBS: &[&str] = &[
    "clear", "delete", "erase", "get", "remove", "strike", "take",
];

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

/// What stands before an entry of a list.
const MARKS: &[&str] = &[
    "- [ ]", "- [x]", "- [X]", "* [ ]", "* [x]", "* [X]", "[ ]", "[x]", "[X]", "☐", "☑", "☒", "-",
    "*", "•", "–", "—", "+", "·",
];

/// A line that has what is to go among other words is meant if it has no more
/// words than this: "wool socks", but no sentence.
const FEW: usize = 6;

/// `here` without what the request wants to be gone.
pub fn taken_out(request: &str, here: &Here) -> Option<Edited> {
    ways(request).into_iter().find_map(|way| {
        let place = way.place.as_deref().unwrap_or_default();
        let (text, gone) = here
            .is(place)
            .then(|| without(&way.what, here.text))
            .flatten()?;
        let mut new = told(text, &gone, &called(place));
        // There is a last line, whichever is gone.
        let counted = |w: &String| {
            let w = bare(w);
            ["first", "last"].contains(&w.as_str()) || w.parse::<usize>().is_ok()
        };
        new.still.take_if(|_| way.what.iter().any(counted));
        Some(new)
    })
}

/// A way to read a request: what is to go, and from where.
struct Way {
    what: Vec<String>,
    place: Option<Vec<String>>,
}

fn ways(request: &str) -> Vec<Way> {
    let Order {
        words,
        place: first,
    } = Order::of(request, VERBS);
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
            what: words[verb..i].to_vec(),
            place: Some(words[after.min(words.len())..].to_vec()),
        });
    }
    let rest = words[verb.min(words.len())..].to_vec();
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

/// `text`, and what to say of it when `gone` (or all) is out of `place`.
fn told(text: String, gone: &[String], place: &str) -> Edited {
    let quoted: Vec<String> = gone.iter().map(|g| format!("“{g}”")).collect();
    let (done, still) = match &quoted[..] {
        [] => {
            let mut c = place.chars();
            let first = c.next().map(|c| c.to_uppercase().to_string());
            let place = first.unwrap_or_default() + c.as_str();
            let still = format!("{place} is not empty. Please clear it there.");
            (format!("{place} is empty now"), still)
        }
        [one] => (
            format!("{one} is no longer in {place}"),
            format!("{one} is still in {place}. Please take it out there."),
        ),
        [all @ .., last] => {
            let all = format!("{} and {last}", all.join(", "));
            (
                format!("{all} are no longer in {place}"),
                format!("{all} are still in {place}. Please take them out there."),
            )
        }
    };
    let still = Some(still);
    Edited { text, done, still }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = "passport\ncharger\nsocks\nwool hat\nsalt and pepper\n";

    fn takes(request: &str, title: &str, text: &str) -> Option<(String, String)> {
        let app = "Text Editor";
        let left = taken_out(request, &Here { app, title, text })?;
        Some((left.text, left.done))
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
}

//! Changes to a text that need no model: "remove socks from Packing list.txt"
//! ([`gone`]), and "change Basel to Bern in Trip report.txt" ([`swap`]). A
//! small model would have to write all the rest anew for that. It writes what
//! is to go instead, or says that it is done when the text is as it was.

use deskmage_core::action::Action;
use deskmage_core::firewall::is_terminal;
use deskmage_core::snapshot::{AppContext, Element, holds_a_text, is_shortened};
use deskmage_core::token::ElementToken;

use super::{gone, named, open_dialog, outermost, swap, typed_into, value_of, windows};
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

/// Words for any text, or for its kind of file.
const ANY_TEXT: &[&str] = &[
    "a", "all", "called", "document", "entire", "file", "here", "it", "list", "md", "my", "named",
    "note", "notes", "of", "our", "text", "that", "the", "this", "txt", "whole", "your",
];

/// A text with what a request wants done to it.
#[derive(Debug, PartialEq)]
pub struct Edited {
    pub text: String,
    /// What to say once it is so, without the full stop.
    pub done: String,
    /// What to say if it is not, where the text can tell.
    pub still: Option<String>,
}

/// What the request makes of the text in front, if it wants nothing else.
fn edited(request: &str, here: &Here) -> Option<Edited> {
    gone::taken_out(request, here).or_else(|| swap::swapped(request, here))
}

/// A step that changes a text.
pub struct Change {
    pub step: Action,
    to: Edited,
    /// How often that was said: before the file was saved, and then.
    told: u32,
}

impl Change {
    /// The step that does what the request wants, if that is all it wants,
    /// and what is to change is in the text in front.
    pub fn of(view: &TaskView) -> Option<Change> {
        let (_, front) = view.screen.as_deref()?.apps.first()?;
        if !is_plain(front, &view.request) {
            return None;
        }
        let (field, to) = in_front(view)?;
        let step = Action::SetValue {
            target: named(field),
            value: to.text.clone(),
        };
        step.validate().ok()?;
        Some(Change { step, to, told: 0 })
    }

    /// What to say, once the text is so.
    pub fn done(&mut self, view: &TaskView) -> Option<String> {
        let same = |a: &str, b: &str| a.trim_end().lines().eq(b.trim_end().lines());
        let is = |e: &Element| same(e.value.as_deref().unwrap_or_default(), &self.to.text);
        fields_in_front(view).find(|e| is(e))?;
        self.told += 1;
        if self.told > 2 {
            return None;
        }
        let saved = view
            .did
            .iter()
            .any(|d| matches!(d, Did::Step { action, failed: None, .. } if saves(action)));
        let saved = if saved { ", and the file is saved" } else { "" };
        Some(format!("Done: {}{saved}.\n", self.to.done))
    }
}

/// The field in front that the request is about, and what it wants of that.
fn in_front(view: &TaskView) -> Option<(&Element, Edited)> {
    let screen = view.screen.as_deref()?;
    let (_, front) = screen.apps.first().filter(|(_, a)| !is_terminal(a))?;
    let mut fields = fields_in_front(view).filter(|e| has_a_text(e));
    let field = fields.next().filter(|_| fields.next().is_none())?;
    let text = field.value.as_deref().filter(|t| !is_shortened(t))?;
    Some((field, edited(&view.request, &Here::of(front, text))?))
}

/// The field in front, and its text as the request wants it. Where a text is
/// not plain, the model decides what to do; what it writes is this. (Not for
/// "the last line": there is another one once that is gone.)
pub fn wanted(view: &TaskView) -> Option<(ElementToken, String)> {
    let (field, to) = in_front(view)?;
    to.still.is_some().then_some((field.token, to.text))
}

/// What to say instead of "done" if the text in front, plain or not, is still
/// as it was.
pub fn undone(view: &TaskView) -> Option<String> {
    let screen = view.screen.as_deref()?;
    let (_, front) = screen.apps.first().filter(|(_, a)| !is_terminal(a))?;
    let mut texts = fields_in_front(view).filter(|e| has_a_text(e));
    texts.find_map(|e| {
        let here = Here::of(front, e.value.as_deref()?);
        edited(&view.request, &here)?.still
    })
}

/// Is the text in this window plain?
fn is_plain(app: &AppContext, request: &str) -> bool {
    let name = app.name.to_lowercase();
    let title = app.window_title.as_deref().unwrap_or_default();
    // A Mac may hide what the name of a file ends with.
    let mut words = title.split_whitespace().chain(request.split_whitespace());
    EDITORS.contains(&name.trim_end_matches(".exe")) || name == RICH && words.any(is_a_file)
}

/// What can be typed into, in the window in front. Nothing, if a dialog lies
/// before that.
fn fields_in_front(view: &TaskView) -> impl Iterator<Item = &Element> {
    let screen = view.screen.as_deref();
    let elements = screen.map_or(&[][..], |s| &s.elements);
    let app = screen.and_then(|s| s.apps.first());
    let title = app.and_then(|(_, a)| a.window_title.as_deref());
    let (all, front) = windows(elements, title.unwrap_or_default());
    let free = open_dialog(elements, front).is_none();
    let fields = elements.iter().enumerate().filter(move |(i, e)| {
        let window = outermost(elements, *i);
        free && typed_into(e) && (Some(window) == front || !all.contains(&window))
    });
    fields.map(|(_, e)| e)
}

fn has_a_text(e: &Element) -> bool {
    e.enabled && !e.is_secure() && holds_a_text(&e.role, value_of(e))
}

/// The order of a request, without what stands around it.
pub struct Order {
    pub words: Vec<String>,
    /// Where it is to be done, if that is said first.
    pub place: Option<Vec<String>>,
}

impl Order {
    /// `verbs`: what the order may begin with.
    pub fn of(request: &str, verbs: &[&str]) -> Order {
        let mut words: Vec<&str> = request.split_whitespace().collect();
        let is = |w: &str, any: &[&str]| any.contains(&bare(w).as_str());
        if let Some(i) = order_to_save(request) {
            words.truncate(i);
            while words.last().is_some_and(|w| is(w, &["and", "then", ""])) {
                words.pop();
            }
        }
        let polite = |w: &[&str]| w.iter().take_while(|w| is(w, POLITE)).count();
        words.drain(..polite(&words));
        let begins = |i: usize| {
            let rest = &words[i..];
            rest.get(polite(rest)).is_some_and(|w| is(w, verbs))
        };
        let mut at = 2..words.len();
        let first = words.first().map(|w| bare(w)).unwrap_or_default();
        let (from, to) = match first.as_str() {
            // "in Shopping.txt, remove candles"
            "from" | "in" | "inside" | "on" => {
                let comma = |i: &usize| words[i - 1].ends_with(',') && begins(*i);
                let verb = |i: &usize| is(words[*i], verbs);
                let at = at.clone().find(comma).or_else(|| at.find(verb));
                (at.unwrap_or(0), at.unwrap_or(0))
            }
            // "open Shopping.txt and remove candles"
            "open" => {
                let and = |w: &str| is(w, &["and", "then"]);
                let at = at.find(|&i| and(words[i - 1]) && begins(i)).unwrap_or(0);
                let ands = words[..at].iter().rev().take_while(|w| and(w)).count();
                (at, at - ands)
            }
            _ => (0, 0),
        };
        let own = |w: &[&str]| -> Vec<String> { w.iter().map(ToString::to_string).collect() };
        let place = (to > 1).then(|| own(&words[1..to]));
        words.drain(..from);
        words.drain(..polite(&words));
        let words = own(&words);
        Order { words, place }
    }
}

/// The text in front, and what its window says of it.
pub struct Here<'a> {
    pub app: &'a str,
    pub title: &'a str,
    pub text: &'a str,
}

impl<'a> Here<'a> {
    fn of(app: &'a AppContext, text: &'a str) -> Here<'a> {
        Here {
            app: &app.name,
            title: app.window_title.as_deref().unwrap_or_default(),
            text,
        }
    }

    /// Is `place` this text, by its title, its first line or its app?
    pub fn is(&self, place: &[String]) -> bool {
        let place = name_of(place);
        let any = |w: &&String| ANY_TEXT.contains(&bare(w).as_str());
        let any = place.iter().take_while(any).count();
        // A file goes by all of its name.
        if let Some(whole) = file(place) {
            return self.is_file(&whole) || file(&place[any..]).is_some_and(|f| self.is_file(&f));
        }
        let head = self.text.lines().find(|l| !l.trim().is_empty());
        let known = [self.title, head.unwrap_or_default(), self.app].map(split);
        let known = known.concat();
        let mut own = split(&place.join(" ")).into_iter();
        own.all(|w| ANY_TEXT.contains(&w.as_str()) || known.contains(&w))
    }

    fn is_file(&self, (stem, end): &(String, String)) -> bool {
        let title = self.title.to_lowercase();
        let title = title.trim_start_matches(|c: char| !c.is_alphanumeric());
        let is = |name: &str| {
            let Some(rest) = name.strip_prefix(stem.as_str()) else {
                return false;
            };
            if let Some(own) = rest.strip_prefix('.') {
                let more = own.strip_prefix(end.as_str());
                let more = more.map(|r| r.strip_prefix('.').unwrap_or(r));
                return more.is_some_and(|r| !r.starts_with(char::is_alphanumeric));
            }
            // Windows and a Mac may hide what it ends with. "Letter to
            // Ana.txt" and "Letter - Ana.txt" are other letters.
            let more = rest.trim_start();
            let app = more.is_empty() || more.starts_with(['-', '–', '—', '(', '•', '*', '[']);
            app && !rest.split_whitespace().any(is_a_file)
        };
        // Some editors show the folders before it.
        let mut parts = title
            .match_indices(['/', '\\'])
            .map(|(i, _)| &title[i + 1..]);
        is(title) || parts.any(is)
    }
}

/// Does a word of a title end as the name of a plain text does?
fn is_a_file(word: &str) -> bool {
    let word = word.trim_matches(|c: char| !c.is_alphanumeric());
    FILES.iter().any(|f| word.to_lowercase().ends_with(f))
}

/// The name of a file, and what it ends with, in lower case.
fn file(name: &[String]) -> Option<(String, String)> {
    let name = name.join(" ").to_lowercase();
    let name = name.trim_matches(|c: char| !c.is_alphanumeric());
    let (stem, end) = name.rsplit_once('.')?;
    let is = !end.is_empty() && !end.contains(char::is_whitespace);
    is.then(|| (stem.to_string(), end.to_string()))
}

/// The name of a place, without the folder: "Packing list.txt" of "Packing
/// list.txt in Documents".
fn name_of(place: &[String]) -> &[String] {
    let folder = |w: &String| ["in", "inside", "on", "under"].contains(&bare(w).as_str());
    let n = place.iter().skip(1).position(folder);
    &place[..n.map_or(place.len(), |n| n + 1)]
}

/// What to call `place` when it is told what was done there.
pub fn called(place: &[String]) -> String {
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
    name
}

pub fn bare(word: &str) -> String {
    let w = word.trim_matches(|c: char| !c.is_alphanumeric());
    w.to_lowercase()
}

/// The words of `s`, in lower case.
pub fn split(s: &str) -> Vec<String> {
    let all = s.split(|c: char| !c.is_alphanumeric());
    all.filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_texts_are_written_anew() {
        let app = |name: &str, title: &str| AppContext {
            name: name.into(),
            window_title: Some(title.into()),
            ..AppContext::default()
        };
        let plain = |name, title| is_plain(&app(name, title), "remove socks");
        for (name, title) in [
            ("Text Editor", "Untitled Document 1"),
            ("Notepad", "Packing list - Notepad"),
            ("notepad.exe", "Packing list - Notepad"),
            ("TextEdit", "Packing list.txt — Edited"),
        ] {
            assert!(plain(name, title), "{name} {title}");
        }
        for (name, title) in [
            ("Notes", "Shopping"),
            ("TextEdit", "Letter.rtf"),
            ("TextEdit", "Packing list"),
            ("LibreOffice Writer", "Packing list.odt"),
            // These show a part of the text.
            ("Code", "● notes.md — trip"),
            ("Notepad++", "notes.txt - Notepad++"),
            ("Google Chrome", "notes.txt"),
        ] {
            assert!(!plain(name, title), "{name} {title}");
        }
        let hidden = app("TextEdit", "Packing list");
        assert!(is_plain(&hidden, "remove socks from Packing list.txt"));
    }

    #[test]
    fn a_place_is_told_by_its_window() {
        let is = |place: &str, title: &str| {
            let words: Vec<String> = place.split_whitespace().map(Into::into).collect();
            let here = Here {
                app: "TextEdit",
                title,
                text: "Dear Ana,\nthank you.\n",
            };
            here.is(&words)
        };
        let title = "Letter to Ana.txt — Edited";
        for place in [
            "Letter to Ana.txt in Documents",
            "the file \"Letter to Ana.txt\".",
            "my letter",
            "the letter to Ana",
            "TextEdit",
            "the whole text",
            "here",
            "",
        ] {
            assert!(is(place, title), "{place}");
        }
        for place in [
            "Ana.txt",
            "Letter.txt",
            "Letter to Ana.md",
            "the second line",
        ] {
            assert!(!is(place, title), "{place}");
        }
        for (title, same) in [
            ("Letter to Ana", true),
            ("*Letter to Ana.txt - Notepad", true),
            ("Letter to Ana - Notepad", true),
            ("Letter to Ana.txt (~/Documents) - Text Editor", true),
            ("~/Documents/Letter to Ana.txt - Mousepad", true),
            ("C:\\Letters\\Letter to Ana.txt", true),
            ("Letter to Ana.rtf", false),
            ("Letter to Ana.txt.bak", false),
            ("Letter to Ana.txtx", false),
            ("Letter to Ana - May.txt - Notepad", false),
            ("Letter to Anabel.txt", false),
            ("~/Letter to Ana/May.txt - Mousepad", false),
        ] {
            assert_eq!(is("Letter to Ana.txt", title), same, "{title}");
        }
    }

    #[test]
    fn an_order_stands_alone() {
        let order = |request: &str| {
            let o = Order::of(request, &["remove", "change"]);
            (o.words.join(" "), o.place.map(|p| p.join(" ")))
        };
        let at = |words: &str, place: &str| {
            let place = (!place.is_empty()).then(|| place.to_string());
            (words.to_string(), place)
        };
        for (request, words, place) in [
            ("remove socks", "remove socks", ""),
            ("Could you please remove socks", "remove socks", ""),
            ("remove socks, and then save the file", "remove socks,", ""),
            (
                "in a.txt in Documents, please remove socks",
                "remove socks",
                "a.txt in Documents,",
            ),
            ("in a.txt remove socks and save it", "remove socks", "a.txt"),
            (
                "in Change log.txt, remove socks",
                "remove socks",
                "Change log.txt,",
            ),
            (
                "open a.txt in Documents and then remove socks",
                "remove socks",
                "a.txt in Documents",
            ),
            ("open a.txt and read it", "open a.txt and read it", ""),
            ("in the morning, call Ana", "in the morning, call Ana", ""),
            ("open", "open", ""),
            ("in", "in", ""),
            ("", "", ""),
        ] {
            assert_eq!(order(request), at(words, place), "{request}");
        }
    }
}

//! A text that is longer than what a small model is shown of it: the part
//! that goes into the prompt, and how a change of that part gets into the
//! whole. A model changes a text by writing it anew, and it writes no more
//! than it has seen.

use std::ops::Range;

use deskmage_core::firewall::loss::Loss;
use deskmage_core::snapshot::is_shortened;

use super::{MAX_READ, hidden};

/// Where the text goes on, and how a model may write that.
const MARK: char = '…';
const DOTS: [char; 3] = ['.'; 3];

/// So many characters in a row are the same place in two texts.
const ANCHOR: usize = 12;

/// About so much of the text is shown before what the request names.
const BEFORE: usize = 80;

/// Words of a request that do not tell where in a text something is: they say
/// what to do, or are in every text.
const NO_PLACE: &[&str] = &[
    "about",
    "add",
    "after",
    "all",
    "also",
    "and",
    "any",
    "are",
    "been",
    "before",
    "but",
    "can",
    "change",
    "changed",
    "check",
    "contain",
    "contains",
    "correct",
    "could",
    "delete",
    "document",
    "documents",
    "does",
    "done",
    "down",
    "each",
    "edit",
    "entire",
    "every",
    "everywhere",
    "file",
    "files",
    "find",
    "fix",
    "folder",
    "for",
    "from",
    "get",
    "give",
    "got",
    "had",
    "has",
    "have",
    "her",
    "him",
    "his",
    "how",
    "insert",
    "instead",
    "into",
    "its",
    "keep",
    "line",
    "lines",
    "list",
    "make",
    "many",
    "may",
    "mention",
    "mentions",
    "more",
    "move",
    "much",
    "must",
    "need",
    "new",
    "next",
    "not",
    "note",
    "notes",
    "now",
    "off",
    "old",
    "one",
    "open",
    "our",
    "out",
    "over",
    "please",
    "put",
    "read",
    "remove",
    "rename",
    "replace",
    "save",
    "saved",
    "say",
    "says",
    "sentence",
    "set",
    "she",
    "should",
    "show",
    "some",
    "take",
    "tell",
    "text",
    "than",
    "that",
    "the",
    "their",
    "them",
    "then",
    "there",
    "they",
    "this",
    "too",
    "txt",
    "update",
    "use",
    "was",
    "were",
    "what",
    "when",
    "where",
    "which",
    "who",
    "whole",
    "why",
    "will",
    "with",
    "word",
    "words",
    "would",
    "write",
    "you",
    "your",
];

/// A request with one of these is about one place, though the word that it
/// changes may be in others too.
const ONE_PLACE: &[&str] = &[
    "beginning",
    "bottom",
    "end",
    "first",
    "header",
    "heading",
    "last",
    "line",
    "once",
    "only",
    "paragraph",
    "second",
    "sentence",
    "start",
    "third",
    "title",
    "top",
];

/// With one of these, a request takes something away from a text.
const TAKES: &[&str] = &[
    "clear", "cut", "delete", "drop", "erase", "except", "keep", "only", "remove", "rid",
    "shorten", "strike", "take", "trim", "without",
];

/// What texts are read for.
#[derive(Clone, Debug, Default)]
pub(super) struct Reading {
    pub task: String,
    /// The window's title: a file's name is no place in it.
    pub title: String,
    /// The end of a text says more than its beginning, as in a terminal.
    pub ends: bool,
}

impl Reading {
    /// `text` as it goes into the prompt.
    pub fn shown(&self, text: &str) -> String {
        let text = Chars::of(text).all;
        let part = self.part(&text);
        let mut out: String = text[part.clone()].iter().collect();
        if part.end < text.len() {
            out.truncate(out.trim_end().len());
            out.push(MARK);
        }
        if part.start > 0 {
            out.insert(0, MARK);
        }
        out
    }

    /// `text` with the change that the model has made: it was shown a part
    /// ([`Self::shown`]), and has written `new` for that. `None` if it was
    /// shown all, or has written something else: `new` is the whole text then.
    pub fn change(&self, text: &str, new: &str) -> Option<String> {
        let t = Chars::of(text);
        self.changed(text, &t, self.part(&t.all), new)
    }

    /// [`Self::change`] of a line, of which it was shown the first `n`
    /// characters.
    pub fn change_line(&self, text: &str, n: usize, new: &str) -> Option<String> {
        let t = Chars::of(text);
        self.changed(text, &t, 0..n.min(t.all.len()), new)
    }

    fn changed(&self, text: &str, t: &Chars, part: Range<usize>, new: &str) -> Option<String> {
        if part.len() == t.all.len() || is_shortened(text) {
            return None;
        }
        let takes = words(&self.task)
            .iter()
            .any(|w| TAKES.contains(&w.as_str()));
        let edit = Edit::of(t, part, new, takes)?;
        let other = edit.substitution(&self.named());
        let other = other.filter(|s| self.is_everywhere(s));
        Some(match other {
            Some((old, new)) => put_for(text, &old, &new),
            None => edit.put_into(text),
        })
    }

    /// The part of a long text that the request is about.
    fn part(&self, text: &[char]) -> Range<usize> {
        let n = text.len();
        if n <= MAX_READ {
            return 0..n;
        }
        let asked = words(&self.task);
        let has = |any: &[&str]| any.iter().any(|w| asked.iter().any(|a| a == w));
        let one = ["line", "sentence", "paragraph", "item", "entry", "row"];
        if self.ends || has(&["end", "bottom"]) || has(&["last"]) && has(&one) {
            return from_a_word(text, n - MAX_READ)..n;
        }
        around(text, &self.named())
    }

    /// The words of the request that may be in a text.
    fn named(&self) -> Vec<String> {
        let title = words(&self.title);
        let names = |w: &String| !NO_PLACE.contains(&w.as_str()) && !title.contains(w);
        words(&self.task).into_iter().filter(names).collect()
    }

    /// Are these words to be others in all of the text, also where the model
    /// did not see them? If the request says so, or is about nothing else.
    fn is_everywhere(&self, (old, new): &(String, String)) -> bool {
        let asked = words(&self.task);
        let has = |w: &&str| asked.iter().any(|a| a == w);
        if ["all", "each", "every", "everywhere"].iter().any(has) {
            return true;
        }
        let these: Vec<String> = [words(old), words(new)].concat();
        // A number is one of something.
        old.chars().any(char::is_alphabetic)
            && these.iter().all(|w| asked.contains(w))
            && self.named().iter().all(|w| these.contains(w))
            && !ONE_PLACE.iter().any(has)
    }
}

/// The characters of a text that show, and where each is.
struct Chars {
    all: Vec<char>,
    at: Vec<usize>,
}

impl Chars {
    fn of(text: &str) -> Self {
        let seen = text.char_indices().filter(|(_, c)| !hidden(*c));
        let (at, all) = seen.unzip();
        Chars { all, at }
    }
}

/// The part of a long text where most of the words `named` are, or else its
/// beginning.
fn around(text: &[char], named: &[String]) -> Range<usize> {
    let n = text.len();
    let mut found: Vec<(Range<usize>, f64)> = Vec::new();
    let mut times = vec![0.0; named.len()];
    let mut which = Vec::new();
    for w in words_in(text) {
        let word = lower(&text[w.clone()]);
        // One in the plural that is not so in the request is half as good.
        let same = named.iter().position(|n| *n == word).map(|i| (i, 1.0));
        let like = || named.iter().position(|n| alike(n, &word));
        if let Some((i, worth)) = same.or_else(|| Some((like()?, 0.5))) {
            found.push((w, worth));
            which.push(i);
            times[i] += 1.0;
        }
    }
    // A word that is all over the text tells little about where to look.
    for ((_, worth), i) in found.iter_mut().zip(which) {
        *worth /= times[i];
    }
    let score = |r: &Range<usize>| -> f64 {
        // At the edge, there is nothing around it to go by.
        let edge = if r.end < n { ANCHOR } else { 0 };
        let first = found.partition_point(|(w, _)| w.start < r.start);
        let inside = found[first..].iter();
        let inside = inside.take_while(|(w, _)| w.end + edge <= r.end);
        inside.map(|(_, worth)| worth).sum()
    };
    let last = from_a_word(text, n - MAX_READ);
    let mut best = 0..MAX_READ;
    let mut most = score(&best);
    for (w, _) in &found {
        let start = start_before(text, w.start).min(last);
        let r = start..n.min(start + MAX_READ);
        let much = score(&r);
        if much > most + 1e-9 {
            (best, most) = (r, much);
        }
    }
    best
}

/// Where to begin to read, so that something is there before `at`: at the
/// start of a line, or else of a word.
fn start_before(text: &[char], at: usize) -> usize {
    if at <= BEFORE {
        return 0;
    }
    let from = at - BEFORE;
    let line = (from..=at - ANCHOR).find(|&i| text[i - 1] == '\n');
    line.unwrap_or_else(|| from_a_word(text, from))
}

/// `at`, or the start of the next word if it is inside of one.
fn from_a_word(text: &[char], at: usize) -> usize {
    if at == 0 || text[at - 1].is_whitespace() {
        return at;
    }
    let rest = &text[at..];
    let word = rest.iter().take_while(|c| !c.is_whitespace()).count();
    let space = rest[word..].iter().take_while(|c| c.is_whitespace());
    // Where words are not marked, one place is as good as another.
    if word > BEFORE {
        at
    } else {
        at + word + space.count()
    }
}

/// What a model did to the part that it was shown.
struct Edit {
    /// Where in the whole text it has written, in bytes.
    place: Range<usize>,
    was: String,
    is: String,
    /// What it has put before the part, or after it, where the text goes on:
    /// that is for the text's beginning, or its end.
    head: String,
    tail: String,
}

impl Edit {
    /// `None` if `new` is no edit of the `part`, or it cannot be told which.
    /// `takes`: something is to be taken away.
    fn of(t: &Chars, part: Range<usize>, new: &str, takes: bool) -> Option<Edit> {
        let (before, after) = (part.start > 0, part.end < t.all.len());
        // Spaces where the text goes on are no part of what it is about.
        let trim = |s: Range<usize>, text: &[char]| {
            let space = |c: &&char| c.is_whitespace();
            let ahead = text[s.clone()].iter().take_while(space).count();
            let start = s.start + if before { ahead } else { 0 };
            let behind = text[start..s.end].iter().rev().take_while(space).count();
            start..s.end - if after { behind } else { 0 }
        };
        let part = trim(part, &t.all);
        let old = &t.all[part.clone()];
        if old.len() < 2 * ANCHOR {
            return None;
        }
        let new = Chars::of(new).all;
        let mut new = &new[trim(0..new.len(), &new)];
        if before && !old.starts_with(&DOTS) {
            new = &new[marked(new)..];
        }
        if after && !old.ends_with(&DOTS) {
            new = &new[..new.len() - marked_at_end(new)];
        }
        new = &new[trim(0..new.len(), new)];
        let (mut head, mut tail) = (&new[..0], &new[..0]);
        if after && let Some(i) = find_last(new, &old[old.len() - ANCHOR..]) {
            let end = i + ANCHOR;
            let mark = marked(&new[end..]);
            if mark > 0 {
                (new, tail) = (&new[..end], &new[end + mark..]);
            } else if new.starts_with(old) {
                (new, tail) = new.split_at(old.len());
            }
        }
        if before && let Some(i) = find(new, &old[..ANCHOR]) {
            let mark = marked_at_end(&new[..i]);
            if mark > 0 {
                (head, new) = (&new[..i - mark], &new[i..]);
            } else if new.ends_with(old) {
                (head, new) = new.split_at(new.len() - old.len());
            }
        }
        // It may have written no more than the line that it changes, or have
        // stopped too early. What is missing at an end was left out then, and
        // not taken away; so it was where the text goes on. Of two places that
        // are the same, neither is one to go by.
        let one = |text: &[char], what: &[char]| {
            let at = find(text, what)?;
            (find_last(text, what) == Some(at)).then_some(at)
        };
        let same = |(a, b): &(&char, &char)| a == b;
        let first = old.iter().zip(new).take_while(same).count();
        let ends = old[first..].iter().rev().zip(new[first..].iter().rev());
        let last = ends.take_while(same).count();
        let taken = takes && first + last >= old.len() / 2;
        let from = if first >= ANCHOR || taken && !before {
            0
        } else {
            let start = new.get(..ANCHOR).and_then(|s| one(old, s));
            start.or((!before).then_some(0))?
        };
        let to = if last >= ANCHOR || taken && !after {
            old.len()
        } else {
            let end = new.len().checked_sub(ANCHOR).map(|i| &new[i..]);
            let end = end.and_then(|e| one(&old[from..], e));
            let end = end.map(|i| from + i + ANCHOR);
            end.or((!after).then_some(old.len()))?
        };
        let string = |c: &[char]| c.iter().collect::<String>();
        let (was, is) = (string(&old[from..to]), string(new));
        let (head, tail) = (string(head), string(tail));
        // A few words of it, as they are, may be all that is to stay.
        let idle = was == is && format!("{head}{tail}").trim().is_empty();
        if idle && to - from < old.len() / 2 || Loss::between(&was, &is).is_some() {
            return None;
        }
        let at = |i: usize| t.at.get(part.start + i).copied();
        let place = at(from)?..at(to - 1)? + old[to - 1].len_utf8();
        Some(Edit {
            place,
            was,
            is,
            head,
            tail,
        })
    }

    fn put_into(&self, text: &str) -> String {
        let (start, end) = (&text[..self.place.start], &text[self.place.end..]);
        let mut all = format!("{start}{}{end}", self.is);
        let gap = |has: bool| match (has, text.trim().contains('\n')) {
            (true, _) => "",
            (false, true) => "\n",
            (false, false) => " ",
        };
        let (head, tail) = (self.head.trim_start(), self.tail.trim_end());
        if !head.trim().is_empty() {
            let gap = gap(head.ends_with(char::is_whitespace));
            all = format!("{head}{gap}{all}");
        }
        if !tail.trim().is_empty() {
            let gap = gap(tail.starts_with(char::is_whitespace));
            all.insert_str(all.trim_end().len(), &format!("{gap}{tail}"));
        }
        all
    }

    /// The words that others were put for, if nothing else is different, and
    /// with them those around that the request `named`, too.
    fn substitution(&self, named: &[String]) -> Option<(String, String)> {
        const MOST: usize = 4;
        if !(self.head.trim().is_empty() && self.tail.trim().is_empty()) {
            return None;
        }
        let old: Vec<char> = self.was.chars().collect();
        let new: Vec<char> = self.is.chars().collect();
        let (a, b) = (words_in(&old), words_in(&new));
        let same = |i: usize, j: usize| match (a.get(i), b.get(j)) {
            (Some(x), Some(y)) => old[x.clone()] == new[y.clone()],
            _ => false,
        };
        let is_named = |i: usize| named.contains(&lower(&old[a[i].clone()]));
        // The words from `i` on, `p` of them for `q` others.
        let put = |i: usize, p: usize, q: usize| {
            let some = |text: &[char], words: &[Range<usize>], n: usize| {
                let (first, last) = (words.get(i)?, words.get(i + n - 1)?);
                Some(text[first.start..last.end].iter().collect::<String>())
            };
            let (was, is) = (some(&old, &a, p)?, some(&new, &b, q)?);
            (put_for(&self.was, &was, &is) == self.is).then_some((was, is))
        };
        let i = (0..a.len()).find(|&i| !same(i, i))?;
        let sizes = (1..=MOST).flat_map(|p| (1..=MOST).map(move |q| (p, q)));
        let (p, q, found) = sizes
            .into_iter()
            .find_map(|(p, q)| Some((p, q, put(i, p, q)?)))?;
        let before = (0..i).rev().take_while(|&j| is_named(j)).count();
        let after = (i + p..a.len()).take_while(|&j| same(j, j - p + q) && is_named(j));
        let more = before + after.count();
        put(i - before, p + more, q + more).or(Some(found))
    }
}

/// How long the mark is with which `text` begins.
fn marked(text: &[char]) -> usize {
    match text {
        [MARK, ..] => 1,
        t if t.starts_with(&DOTS) => DOTS.len(),
        _ => 0,
    }
}

/// The same for its end.
fn marked_at_end(text: &[char]) -> usize {
    match text {
        [.., MARK] => 1,
        t if t.ends_with(&DOTS) => DOTS.len(),
        _ => 0,
    }
}

fn find(text: &[char], what: &[char]) -> Option<usize> {
    text.windows(what.len()).position(|w| w == what)
}

fn find_last(text: &[char], what: &[char]) -> Option<usize> {
    text.windows(what.len()).rposition(|w| w == what)
}

/// `text` with `new` wherever the words `old` are.
fn put_for(text: &str, old: &str, new: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    for (i, _) in text.match_indices(old) {
        let end = i + old.len();
        let of_a_word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
        let before = text[..i].chars().next_back();
        if !of_a_word(before) && !of_a_word(text[end..].chars().next()) {
            out.push_str(&text[from..i]);
            out.push_str(new);
            from = end;
        }
    }
    out.push_str(&text[from..]);
    out
}

/// Where the words of `text` are.
fn words_in(text: &[char]) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut from = None;
    for (i, c) in text.iter().chain([&' ']).enumerate() {
        match (c.is_alphanumeric(), from) {
            (true, None) => from = Some(i),
            (false, Some(f)) => {
                out.push(f..i);
                from = None;
            }
            _ => {}
        }
    }
    out
}

fn lower(word: &[char]) -> String {
    word.iter().flat_map(|c| c.to_lowercase()).collect()
}

/// The words of a request, in lower case. Short ones say nothing, but numbers
/// do.
fn words(s: &str) -> Vec<String> {
    let s: Vec<char> = s.chars().collect();
    let tells = |w: &String| match w.chars().all(|c| c.is_ascii_digit()) {
        true => w.len() >= 2,
        false => w.chars().count() >= 3,
    };
    let all = words_in(&s).into_iter().map(|w| lower(&s[w]));
    all.filter(tells).collect()
}

/// The same word, one of them maybe in the plural.
fn alike(a: &str, b: &str) -> bool {
    a.strip_suffix('s').unwrap_or(a) == b.strip_suffix('s').unwrap_or(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(task: &str) -> Reading {
        Reading {
            task: task.into(),
            title: "Trip report.txt (~/Documents) - Text Editor".into(),
            ends: false,
        }
    }

    /// About 1,500 characters in three paragraphs.
    fn report() -> String {
        [
            "Trip report\n\nWe left on Monday morning and took the train to Basel. The weather was \
             fine, and we had a picnic by the river. In the afternoon we walked up to the old town, \
             where the streets are narrow and steep. The museum was closed, so we had coffee and \
             cake on the square. Later it rained a little, but nobody minded.",
            "On the second day we went on to Lucerne. We stayed at the Hotel Sonne for three \
             nights. The room was small but clean, and breakfast was good. Every evening there was \
             music in the garden. The owner told us a lot about the lake and lent us two bicycles. \
             We rode all the way around the bay, which took four hours and was worth it.",
            "The last days were quiet. We read, swam and wrote postcards. Ana found a shop with \
             old maps and bought one of the Alps. On the way home the train was late, and we \
             missed the bus. In all we paid 640 francs each, and the rail pass was the best part of \
             that. Next year we want to see the Hotel Sonne again.",
        ]
        .join("\n\n")
    }

    #[test]
    fn a_short_text_is_shown_and_written_as_a_whole() {
        let r = reading("change socks to sandals");
        assert_eq!(r.shown("hat\nsocks"), "hat\nsocks");
        assert_eq!(r.change("hat\nsocks", "hat\nsandals"), None);
    }

    /// What the model sees of a long one is where the request points.
    #[test]
    fn a_long_text_is_shown_where_the_request_points() {
        let text = report();
        for (task, has) in [
            ("open Trip report.txt", "Trip report\n\nWe left"),
            (
                "what does it say about the hotel",
                "stayed at the Hotel Sonne",
            ),
            (
                "how much did we pay? it is in francs",
                "we paid 640 francs each",
            ),
            ("change Lucerne to Zug", "we went on to Lucerne."),
            ("change 640 to 660", "640"),
            ("did Ana buy maps?", "old maps and bought one"),
            ("make the last days hours", "The last days were quiet."),
            ("add a line at the end", "see the Hotel Sonne again."),
            // It is all over the text, and the beginning is as good.
            ("what did we do?", "Trip report\n\nWe left"),
        ] {
            let shown = reading(task).shown(&text);
            assert!(shown.contains(has), "{task}: {shown}");
            let n = shown.chars().count();
            assert!((MAX_READ - BEFORE..=MAX_READ + 2).contains(&n), "{n}");
            let inner = shown.trim_matches(MARK);
            assert!(text.contains(inner), "{shown}");
            assert_eq!(shown.starts_with(MARK), !text.starts_with(inner));
            assert_eq!(shown.ends_with(MARK), !text.ends_with(inner));
        }
        // In a terminal, what came last is at the end.
        let r = Reading {
            ends: true,
            ..reading("run ls and tell me about the hotel")
        };
        assert!(r.shown(&text).ends_with("Hotel Sonne again."));
    }

    #[test]
    fn a_change_of_the_part_is_one_of_the_whole() {
        let text = report();
        // What the model writes for what it was shown.
        let change = |task: &str, by: &dyn Fn(&str) -> String| {
            let r = reading(task);
            let shown = r.shown(&text);
            let new = by(&shown);
            assert_ne!(new, shown, "{task}: {shown}");
            r.change(&text, &new)
        };
        let task = "change the 640 francs to 660";
        let all = Some(text.replace("640", "660"));
        assert_eq!(change(task, &|s| s.replace("640", "660")), all);
        // Without the marks, or with others.
        let bare = |s: &str| s.replace("640", "660").replace(MARK, "");
        assert_eq!(change(task, &bare), all);
        let dots = |s: &str| s.replace("640", "660").replace(MARK, "...");
        assert_eq!(change(task, &dots), all);
        // Only the sentence.
        let one = |_: &str| "In all we paid 660 francs each, and the rail pass was the best".into();
        assert_eq!(change(task, &one), all);
        // It stopped before the end of what it was shown.
        let early = |s: &str| {
            let end = s.find("rail pass").unwrap();
            s[..end].replace("640", "660")
        };
        assert_eq!(change(task, &early), all);
        // A sentence that goes, and one that comes.
        let gone = "Every evening there was music in the garden. ";
        let task = "remove the sentence about the music from the hotel part";
        let without = change(task, &|s| s.replace(gone, ""));
        assert_eq!(without, Some(text.replace(gone, "")));
        let came = "The hotel had a cat. Every evening";
        let with = change("write that the hotel had a cat", &|s| {
            s.replace("Every evening", came)
        });
        assert_eq!(with, Some(text.replace("Every evening", came)));
    }

    #[test]
    fn what_is_added_at_an_end_goes_to_the_end_of_the_text() {
        let list: Vec<String> = (1..=60).map(|i| format!("{i}. thing{i}")).collect();
        let list = list.join("\n");
        for (text, end) in [(list.clone(), ""), (format!("{list}\n"), "\n")] {
            let r = reading("add sun cream to my list");
            let shown = r.shown(&text);
            let all = Some(format!("{list}\nsun cream{end}"));
            for new in [
                format!("{shown}\nsun cream"),
                format!("{}\nsun cream", shown.trim_matches(MARK)),
                format!("{}\nsun cream…", shown.trim_matches(MARK)),
            ] {
                assert_eq!(r.change(&text, &new), all, "{new}");
            }
            // The end was in view.
            let r = reading("add sun cream at the end");
            let new = format!("{}\nsun cream", r.shown(&text).trim_end());
            assert_eq!(
                r.change(&text, &new).as_deref().map(str::trim_end),
                all.as_deref().map(str::trim_end)
            );
        }
        let r = reading("write Lists above thing50");
        let new = format!("Lists\n{}", r.shown(&list));
        assert_eq!(r.change(&list, &new), Some(format!("Lists\n{list}")));
        // In one line, too.
        let title = "Notes from the meeting with the people of the pool about the opening hours";
        let r = reading("add the year 2026");
        let new = format!("{} 2026", &title[..40]);
        let all = Some(format!("{title} 2026"));
        assert_eq!(r.change_line(title, 40, &new), all);
        let new = title[..40].replace("Notes", "News");
        let all = Some(title.replace("Notes", "News"));
        assert_eq!(r.change_line(title, 40, &new), all);
    }

    /// Lines so short that a change leaves nothing long as it is.
    #[test]
    fn a_line_is_taken_out_of_a_list() {
        let things = ["hat", "socks", "map", "pen", "soap", "book", "cap", "tea"];
        let list: Vec<String> = (0..80)
            .map(|i| format!("{}{}", things[i % 8], 10 + i))
            .collect();
        let without = |out: &str| {
            let rest = list.iter().filter(|l| *l != out);
            rest.map(String::as_str).collect::<Vec<_>>().join("\n")
        };
        let text = list.join("\n");
        for (task, line) in [
            ("remove socks35 from my list", "socks35"),
            ("remove socks11", "socks11"),
            ("remove the first line", "hat10"),
            ("remove the last line", "tea89"),
            ("take tea89 off the list", "tea89"),
        ] {
            let r = reading(task);
            let shown = r.shown(&text);
            let lines: Vec<&str> = shown.split('\n').collect();
            let left = lines.iter().filter(|l| **l != line).copied();
            let new = left.collect::<Vec<_>>().join("\n");
            assert_ne!(new, shown, "{task}: {shown}");
            assert_eq!(r.change(&text, &new), Some(without(line)), "{task}");
        }
    }

    #[test]
    fn a_name_that_changes_does_so_everywhere() {
        let text = report();
        let made = |task: &str, from: &str, to: &str| {
            let r = reading(task);
            r.change(&text, &r.shown(&text).replace(from, to)).unwrap()
        };
        let all = text.replace("Sonne", "Mond");
        assert_eq!(made("change Sonne to Mond", "Sonne", "Mond"), all);
        assert_eq!(
            made(
                "in Trip report.txt, change Hotel Sonne to Hotel Mond",
                "Sonne",
                "Mond"
            ),
            all
        );
        let inn = text.replace("Hotel Sonne", "Gasthaus zur Post");
        assert_eq!(
            made(
                "replace Hotel Sonne with Gasthaus zur Post",
                "Hotel Sonne",
                "Gasthaus zur Post"
            ),
            inn
        );
        let buses = text.replace("train", "bus");
        assert_eq!(made("make a bus of every train", "train", "bus"), buses);
        // One of them, or something else.
        let one = text.replacen("Sonne", "Mond", 1);
        for task in [
            "change the first Sonne to Mond",
            "we stayed in the Sonne for three nights, make it Mond",
        ] {
            assert_eq!(made(task, "Sonne", "Mond"), one, "{task}");
        }
        assert_eq!(
            put_for("Oslo, Oslos, oslo (Oslo)", "Oslo", "Rom"),
            "Rom, Oslos, oslo (Rom)"
        );
    }

    /// The firewall asks about those: they would take the place of all.
    #[test]
    fn another_text_is_for_the_whole() {
        let text = report();
        let r = reading("what is new about the hotel");
        for new in [
            "",
            "Hello",
            "We went to Rome and it was hot. We came back by plane.",
        ] {
            assert_eq!(r.change(&text, new), None, "{new}");
        }
        // A line of it: is that all that is to stay?
        let line = "We stayed at the Hotel Sonne for three nights.";
        assert_eq!(r.change(&text, line), None);
        // Not all of this one is known.
        let long = deskmage_core::snapshot::shorten_value(text.repeat(30));
        assert_eq!(
            r.change(&long, &r.shown(&long).replace("clean", "dirty")),
            None
        );
        // Nothing to go by, and nothing to stumble over.
        let blank = format!("a{}hotel{}", " \n".repeat(300), "\n".repeat(400));
        assert_eq!(r.change(&blank, "a hotel"), None);
        let unmarked = "漢字".repeat(300);
        assert_eq!(
            reading("漢字 end").shown(&unmarked).chars().count(),
            MAX_READ + 1
        );
    }
}

//! Makes words of a text others: "change Basel to Bern in Trip report.txt".
//! Only where the request says both, word for word: "change the price to 40"
//! is for a model.

use super::plain::{Edited, Here, Order, bare, called};

const VERBS: &[&str] = &["change", "correct", "replace"];

/// What stands before the place.
const IN: &[&str] = &["in", "inside", "on"];

/// More words than this are a description.
const MAX_WORDS: usize = 8;

/// "the word Basel"
const KINDS: &[&str] = &[
    "expression",
    "name",
    "names",
    "number",
    "phrase",
    "term",
    "text",
    "word",
    "words",
];
/// "every mention of Basel"
const TIMES: &[&str] = &[
    "instance",
    "instances",
    "mention",
    "mentions",
    "occurrence",
    "occurrences",
];

/// Words that begin a description, and not what is in the text.
const DESCRIBES: &[&str] = &[
    "a",
    "an",
    "another",
    "any",
    "anything",
    "both",
    "everything",
    "first",
    "her",
    "here",
    "his",
    "how",
    "it",
    "its",
    "last",
    "my",
    "next",
    "nothing",
    "other",
    "our",
    "previous",
    "some",
    "something",
    "that",
    "the",
    "their",
    "them",
    "these",
    "this",
    "those",
    "what",
    "whatever",
    "which",
    "who",
    "whose",
    "your",
];

/// What a text or its window has, and not what it says.
const SETTINGS: &[&str] = &[
    "background",
    "color",
    "colour",
    "date",
    "font",
    "language",
    "layout",
    "margin",
    "margins",
    "mode",
    "name",
    "password",
    "size",
    "spacing",
    "style",
    "theme",
    "time",
    "title",
    "view",
    "zoom",
];

/// How new words may look, and not what they are.
const LOOKS: &[&str] = &[
    "bold",
    "capital",
    "capitals",
    "caps",
    "case",
    "italic",
    "italics",
    "letters",
    "lower",
    "lowercase",
    "plural",
    "singular",
    "small",
    "strikethrough",
    "underlined",
    "upper",
    "uppercase",
];

/// With one of these, the new words are over, and more is asked for.
const GOES_ON: &[&str] = &[
    "after", "also", "and", "as", "at", "because", "before", "but", "except", "for", "from", "if",
    "instead", "only", "or", "so", "then", "unless", "until", "when", "where", "while",
];

/// `here` with the words that the request wants.
pub fn swapped(request: &str, here: &Here) -> Option<Edited> {
    let swap = Swap::of(request)?;
    let place = swap.place.as_deref().unwrap_or_default();
    let (text, times) = here.is(place).then(|| swap.put_into(here.text)).flatten()?;
    let (old, new, place) = (&swap.old.text, &swap.new.text, called(place));
    let at = match times {
        1 => place.clone(),
        n => format!("{n} places in {place}"),
    };
    Some(Edited {
        text,
        done: format!("“{old}” is “{new}” now in {at}"),
        still: Some(format!(
            "“{old}” is still in {place}. Please change it there."
        )),
    })
}

struct Swap {
    old: Phrase,
    new: Phrase,
    /// All of them, also if it is a number.
    all: bool,
    place: Option<Vec<String>>,
}

/// Words as they are to be found in a text.
struct Phrase {
    text: String,
    quoted: bool,
}

/// A word of a request, or all that is in quotes.
struct Said {
    text: String,
    quoted: bool,
}

impl Said {
    fn is(&self, any: &[&str]) -> bool {
        !self.quoted && any.contains(&bare(&self.text).as_str())
    }
}

impl Swap {
    fn of(request: &str) -> Option<Swap> {
        let order = Order::of(request, VERBS);
        let said = read(&order.words.join(" "));
        let (verb, said) = said.split_first()?;
        let between: &[&str] = match bare(&verb.text).as_str() {
            _ if !verb.is(VERBS) => return None,
            "replace" => &["by", "with"],
            _ => &["into", "to"],
        };
        let at = said.iter().position(|w| w.is(between))?;
        let (old, within) = with_place(&said[..at]);
        let (new, after) = with_place(&said[at + 1..]);
        if new.iter().any(|w| w.is(between)) {
            return None;
        }
        let mut places = [order.place, within, after].into_iter().flatten();
        let (place, None) = (places.next(), places.next()) else {
            return None;
        };
        let (mut new, mut everywhere) = (new, false);
        while let [rest @ .., last] = new
            && last.is(&["everywhere", "here", "please", "throughout"])
        {
            everywhere |= !last.is(&["here", "please"]);
            new = rest;
        }
        let (old, all) = Phrase::of(old)?;
        let (new, _) = Phrase::of(new)?;
        let alone = |any: &[&str]| any.contains(&bare(&old.text).as_str());
        let mut words = new.text.split_whitespace().map(bare);
        if !old.quoted && alone(SETTINGS)
            || !new.quoted
                && (words.clone().any(|w| GOES_ON.contains(&w.as_str()))
                    || words.all(|w| LOOKS.contains(&w.as_str())))
        {
            return None;
        }
        Some(Swap {
            old,
            new,
            all: all || everywhere,
            place,
        })
    }

    /// `text` with the new words, and in how many places.
    fn put_into(&self, text: &str) -> Option<(String, usize)> {
        let all: Vec<char> = text.chars().collect();
        let [old, new] = [&self.old, &self.new].map(|p| p.text.chars().collect::<Vec<char>>());
        // Whoever writes "basel" may mean "Basel", but "US" is not "us".
        let small = !old.iter().any(|c| c.is_uppercase());
        let same = self.old.text.to_lowercase() == self.new.text.to_lowercase();
        let mut any_case = small && !same && !self.old.quoted;
        let mut at = places(&all, &old, any_case);
        if at.is_empty() && small && !same {
            any_case = true;
            at = places(&all, &old, any_case);
        }
        // "milk" is in "oat milk", which it is to become.
        let there = places(&all, &new, any_case);
        let is_new = |i: usize| {
            let mut around = there.iter().filter(|&&n| n <= i);
            around.any(|n| i + old.len() <= n + new.len())
        };
        at.retain(|&i| !is_new(i));
        // A number is one of something.
        let number = !old.iter().any(|c| c.is_alphabetic());
        if at.is_empty() || number && !self.all && at.len() > 1 {
            return None;
        }
        let quoted = self.old.quoted && self.new.quoted;
        let small = small && !new.iter().any(|c| c.is_uppercase());
        let mut out = String::with_capacity(text.len());
        let mut from = 0;
        for &i in &at {
            let was = &all[i..i + old.len()];
            // "price" is no "40", and "color: red" is not to be "blue: red".
            let fits = same || small && !starts_with_a_digit(&new) || kind(was) == kind(&new);
            if !quoted && (!fits || is_a_name(&all[i + old.len()..])) {
                return None;
            }
            out.extend(&all[from..i]);
            out.push_str(&as_written(&self.new.text, was, &old));
            from = i + old.len();
        }
        out.extend(&all[from..]);
        (out != text).then_some((out, at.len()))
    }
}

/// `said` up to where it names a place, and that.
fn with_place(said: &[Said]) -> (&[Said], Option<Vec<String>>) {
    let at = said.iter().skip(1).position(|w| w.is(IN));
    match at.map(|i| i + 1) {
        Some(i) => {
            let place = said[i + 1..].iter().map(|w| w.text.clone()).collect();
            (&said[..i], Some(place))
        }
        None => (said, None),
    }
}

impl Phrase {
    /// The words themselves, and whether all of them are meant.
    fn of(said: &[Said]) -> Option<(Phrase, bool)> {
        let is = |i: usize, any: &[&str]| said.get(i).is_some_and(|w| w.is(any));
        let mut i = 0;
        let all = is(0, &["all", "each", "every"]);
        i += usize::from(all);
        let the = |i: usize| i + usize::from(is(i, &["the"]));
        if is(the(i), TIMES) && is(the(i) + 1, &["of"]) {
            i = the(i) + 2;
        }
        if is(the(i), KINDS) && the(i) + 1 < said.len() {
            i = the(i) + 1;
        }
        let said = &said[i..];
        if let [one] = said
            && one.quoted
        {
            let text = one.text.clone();
            return Some((Phrase { text, quoted: true }, all));
        }
        let (last, others) = said.split_last()?;
        let ends = |w: &Said| {
            let sentence = w.text.len() > 4 && w.text.ends_with('.');
            sentence || w.text.ends_with([',', ';', ':', '!', '?'])
        };
        if said.len() > MAX_WORDS
            || said[0].is(DESCRIBES)
            || said.iter().any(|w| w.quoted)
            || others.iter().any(ends)
        {
            return None;
        }
        let last = last.text.trim_end_matches([',', '.', ';', ':', '!', '?']);
        let mut words: Vec<&str> = others.iter().map(|w| w.text.as_str()).collect();
        words.push(last);
        let text = words.join(" ").trim().to_string();
        let quoted = false;
        (!text.is_empty()).then_some((Phrase { text, quoted }, all))
    }
}

/// The words of `s`. What is in quotes is one.
fn read(s: &str) -> Vec<Said> {
    let mut out = Vec::new();
    let mut rest = s.trim_start();
    while let Some(first) = rest.chars().next() {
        let ends: &[char] = match first {
            '"' | '“' | '„' => &['"', '”', '“'],
            '\'' | '‘' | '‚' => &['\'', '’', '‘'],
            '«' => &['»'],
            '`' => &['`'],
            _ => &[],
        };
        let inside = &rest[first.len_utf8()..];
        // The one in "don't" ends nothing.
        let mut ends = inside.match_indices(ends).filter(|(i, end)| {
            let after = &inside[i + end.len()..];
            *i > 0 && !after.starts_with(char::is_alphanumeric)
        });
        let end = ends.next();
        let (text, after) = match end {
            Some((i, end)) => (&inside[..i], &inside[i + end.len()..]),
            None => rest.split_at(rest.find(char::is_whitespace).unwrap_or(rest.len())),
        };
        let quoted = end.is_some();
        let text = text.to_string();
        out.push(Said { text, quoted });
        // A mark after the quotes is none of the words.
        let mark = |c: char| [',', '.', ';', ':', '!', '?'].contains(&c);
        let after = if quoted {
            after.trim_start_matches(mark)
        } else {
            after
        };
        rest = after.trim_start();
    }
    out
}

/// Where `what` is in `text`, as words of their own.
fn places(text: &[char], what: &[char], any_case: bool) -> Vec<usize> {
    let fold = |c: char| match c {
        '‘' | '’' => '\'',
        '“' | '”' | '„' => '"',
        '\u{a0}' => ' ',
        c if any_case => c.to_lowercase().next().unwrap_or(c),
        c => c,
    };
    let what: Vec<char> = what.iter().map(|c| fold(*c)).collect();
    let (Some(first), Some(last)) = (what.first(), what.last()) else {
        return Vec::new();
    };
    let in_word = |c: Option<&char>| c.is_some_and(|c| c.is_alphanumeric() || *c == '_');
    let digit = |c: Option<&char>| c.is_some_and(char::is_ascii_digit);
    // The point in 640.50, and what is in 6,400 or 7:30.
    let mark = |c: Option<&char>| c.is_some_and(|c| ['.', ',', ':'].contains(c));
    let before = |i: usize, n: usize| i.checked_sub(n).and_then(|i| text.get(i));
    let mut out = Vec::new();
    let mut i = 0;
    while i + what.len() <= text.len() {
        let end = i + what.len();
        let same = text[i..end].iter().zip(&what).all(|(a, b)| fold(*a) == *b);
        let inside = in_word(Some(first)) && in_word(before(i, 1))
            || in_word(Some(last)) && in_word(text.get(end))
            || digit(Some(first)) && mark(before(i, 1)) && digit(before(i, 2))
            || digit(Some(last)) && mark(text.get(end)) && digit(text.get(end + 1));
        if same && !inside {
            out.push(i);
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

/// Is what stands before `rest` the name of a value? ("color: red")
fn is_a_name(rest: &[char]) -> bool {
    let quote = |c: &&char| ['"', '\''].contains(c);
    let rest = rest.iter().skip(rest.iter().take(1).filter(quote).count());
    let mut rest = rest.skip_while(|c| [' ', '\t'].contains(c));
    rest.next().is_some_and(|c| [':', '='].contains(c))
}

fn starts_with_a_digit(s: &[char]) -> bool {
    s.first().is_some_and(char::is_ascii_digit)
}

#[derive(PartialEq)]
enum Kind {
    Number,
    Name,
    Other,
}

fn kind(s: &[char]) -> Kind {
    match s.first() {
        Some(c) if c.is_ascii_digit() => Kind::Number,
        Some(c) if c.is_uppercase() => Kind::Name,
        _ => Kind::Other,
    }
}

/// `new` for `was`, which was asked for as `old`: with a capital where that
/// has one.
fn as_written(new: &str, was: &[char], old: &[char]) -> String {
    let differs = was.iter().zip(old).any(|(w, o)| w.is_uppercase() && w != o);
    if !differs {
        return new.to_string();
    }
    let letters = was.iter().filter(|c| c.is_alphabetic());
    if letters.clone().count() > 1 && letters.clone().all(|c| c.is_uppercase()) {
        return new.to_uppercase();
    }
    let mut c = new.chars();
    let first = c.next().filter(|_| was[0].is_uppercase());
    match first {
        Some(first) => first.to_uppercase().chain(c).collect(),
        None => new.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPORT: &str = "Trip report\n\nWe took the train to Basel. Ana paid 640 francs, \
                          and Ana's sister 35.\nBasel-born people like milk, and 35 cats do.\n";

    fn swap(request: &str, text: &str) -> Option<(String, String)> {
        let (app, title) = ("TextEdit", "Trip report.txt");
        let new = swapped(request, &Here { app, title, text })?;
        Some((new.text, new.done))
    }

    #[test]
    fn words_become_others() {
        let new = |old: &str, new: &str| REPORT.replace(old, new);
        for (request, text, said) in [
            (
                "in Trip report.txt in Documents, change Basel to Bern and save it",
                new("Basel", "Bern"),
                "“Basel” is “Bern” now in 2 places in Trip report.txt",
            ),
            (
                "Please replace every Ana with Maria in Trip report.txt.",
                new("Ana", "Maria"),
                "“Ana” is “Maria” now in 2 places in Trip report.txt",
            ),
            (
                "open Trip report.txt in Documents and change 640 francs to 660 francs",
                new("640", "660"),
                "“640 francs” is “660 francs” now in Trip report.txt",
            ),
            (
                "change 640 to 1,200 in my trip report",
                new("640", "1,200"),
                "“640” is “1,200” now in the trip report",
            ),
            (
                "replace \"sister 35\" by \"sister 40.\", then save the file",
                new("sister 35", "sister 40."),
                "“sister 35” is “sister 40.” now in the text",
            ),
            (
                "correct the word milk to oat milk here, please",
                new("milk", "oat milk"),
                "“milk” is “oat milk” now in the text",
            ),
            (
                "change the word milk to oat milk please",
                new("milk", "oat milk"),
                "“milk” is “oat milk” now in the text",
            ),
            (
                "change 35 to 40 everywhere",
                new("35", "40"),
                "“35” is “40” now in 2 places in the text",
            ),
            (
                "replace Basel in Trip report.txt with St. Gallen",
                new("Basel", "St. Gallen"),
                "“Basel” is “St. Gallen” now in 2 places in Trip report.txt",
            ),
            (
                "change all occurrences of ‘Basel’ to ‘the old town’",
                new("Basel", "the old town"),
                "“Basel” is “the old town” now in 2 places in the text",
            ),
        ] {
            let all = Some((text, said.to_string()));
            assert_eq!(swap(request, REPORT), all, "{request}");
        }
    }

    #[test]
    fn capitals_stay_where_they_were() {
        for (request, text, new) in [
            (
                "change basel to bern",
                "Basel, BASEL, basel",
                Some("Bern, BERN, bern"),
            ),
            (
                "change basel to Bern",
                "We like Basel.",
                Some("We like Bern."),
            ),
            ("change city to Bern", "The city is old.", None),
            (
                "change US to UK",
                "The US like us.",
                Some("The UK like us."),
            ),
            ("change Basel to Bern", "basel", None),
            ("replace \"apples\" with \"pears\"", "Apples", Some("Pears")),
            (
                "replace \"apples\" with \"pears\"",
                "Apples, apples",
                Some("Apples, pears"),
            ),
            ("change ana to Ana", "ana and Ana", Some("Ana and Ana")),
        ] {
            let done = swap(request, text).map(|d| d.0);
            assert_eq!(done.as_deref(), new, "{request}: {text}");
        }
    }

    #[test]
    fn only_words_of_their_own_are_meant() {
        for (request, text, new) in [
            (
                "change Ana to Eva",
                "Anand, Ana_2, Ana",
                Some("Anand, Ana_2, Eva"),
            ),
            ("change 64 to 65", "640, 6.64, 64,5 and 1:64", None),
            ("change 64 to 65", "It costs 64.", Some("It costs 65.")),
            (
                "change don't to can't",
                "I don’t know",
                Some("I can't know"),
            ),
            (
                "change milk to oat milk",
                "oat milk, milk",
                Some("oat milk, oat milk"),
            ),
            ("change milk to oat milk", "oat milk", None),
            ("change oat milk to milk", "oat milk", Some("milk")),
            ("change C++ to Rust", "C++ or C", Some("Rust or C")),
            (
                "change C++ to Rust",
                "I like C++, too",
                Some("I like Rust, too"),
            ),
        ] {
            let done = swap(request, text).map(|d| d.0);
            assert_eq!(done.as_deref(), new, "{request}: {text}");
        }
    }

    #[test]
    fn what_is_not_said_word_for_word_is_left_to_the_model() {
        let text = "title: Trip\ncolor: red\nprice 30, the price is 30, a hotel in Basel, 5 km.\n";
        for request in [
            "change the hotel to Hilton",
            "change hotel to Hilton",
            "change title to Holiday",
            "change color to blue",
            "change price to 40",
            "change 30 to 40",
            "change Basel to something else",
            "change Basel to the capital",
            "change Basel to uppercase",
            "change Basel to bold letters",
            "change Basel to Bern and red to blue",
            "change Basel to Bern and add a line about cheese",
            "change Basel to Bern, remove the price",
            "change Basel to Bern for Ana",
            "change Basel to Bern in Notes.txt",
            "change Basel to Bern in the first line",
            "in Trip report.txt, change Basel to Bern in the last line",
            "change Basel",
            "change to Bern",
            "change Basel to",
            "change it to Bern",
            "replace Basel",
            "replace Basel to Bern",
            "rename Basel to Bern",
            "change Zurich to Bern",
            "what did Basel change to?",
            "",
        ] {
            assert_eq!(swap(request, text), None, "{request}");
        }
    }
}

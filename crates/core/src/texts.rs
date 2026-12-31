//! What the elements of a screen say, without saying it twice.
//!
//! A paragraph often holds a text of the same words, a caption one of some of
//! its words, and a group is named by what is in it. [`Texts::own`] is what an
//! element says besides all that.

use std::cmp::Reverse;
use std::ops::Range;

use crate::firewall::normalize::is_invisible;
use crate::snapshot::{Element, RawElement, RawSnapshot, Role};

/// An element as far as its words go.
#[derive(Clone, Copy, Debug)]
pub struct Said<'a> {
    pub role: &'a Role,
    pub label: &'a str,
    pub parent: Option<u32>,
}

impl<'a> From<&'a Element> for Said<'a> {
    fn from(e: &'a Element) -> Self {
        Said {
            role: &e.role,
            label: &e.label,
            parent: e.parent,
        }
    }
}

impl<'a> From<&'a RawElement> for Said<'a> {
    fn from(e: &'a RawElement) -> Self {
        Said {
            role: &e.role,
            label: &e.label,
            parent: e.parent,
        }
    }
}

/// The elements in the order of reading: each before all that is in it.
pub struct Texts<'a> {
    said: Vec<Said<'a>>,
    /// For each the first after it that is not in it.
    end: Vec<usize>,
}

impl<'a> Texts<'a> {
    pub fn new<E: Into<Said<'a>>>(elements: impl IntoIterator<Item = E>) -> Self {
        let said: Vec<Said<'a>> = elements.into_iter().map(Into::into).collect();
        let mut end: Vec<usize> = (1..=said.len()).collect();
        for i in (0..said.len()).rev() {
            if let Some(p) = said[i].parent.map(|p| p as usize).filter(|p| *p < i) {
                end[p] = end[p].max(end[i]);
            }
        }
        Texts { said, end }
    }

    /// All that is in `i`.
    pub fn inside(&self, i: usize) -> Range<usize> {
        i + 1..self.end[i]
    }

    fn is_text(&self, i: usize) -> bool {
        matches!(
            self.said[i].role,
            Role::StaticText | Role::Heading | Role::Group | Role::Cell | Role::Link
        )
    }

    /// What `i` says besides the texts in it. `None`: nothing, or it is no
    /// text.
    pub fn own(&self, i: usize) -> Option<String> {
        if !self.is_text(i) {
            return None;
        }
        let name = plain(self.said[i].label);
        let texts = self.inside(i).filter(|t| self.is_text(*t));
        let texts = texts.map(|t| (t, plain(self.said[t].label)));
        let mut texts: Vec<(usize, String)> = texts.filter(|(_, t)| !t.is_empty()).collect();
        // The longest first. A short one can be a part of others, as "Work" is
        // of "Social Work".
        texts.sort_by_key(|(_, t)| Reverse(t.len()));
        let mut found = Found::new(&name, &texts);
        let mut missing = Vec::new();
        for (n, (t, text)) in texts.iter().enumerate() {
            // A heading has a text of the same words in it: one text, not two.
            let is_in = |f: usize| self.inside(texts[f].0).contains(t) && texts[f].1.contains(text);
            if !found.at.iter().any(|(_, f)| is_in(*f)) && !found.find(n) {
                missing.push(text);
            }
        }
        let mut own = found.rest();
        if let Some(last) = own.last_mut().filter(|_| !found.at.is_empty()) {
            let cut = missing.iter().filter_map(|t| cut_off(last, t)).min();
            *last = &last[..cut.unwrap_or(last.len())];
        }
        let own = plain(&own.join(" "));
        own.contains(char::is_alphanumeric).then_some(own)
    }
}

/// Where the texts in an element are in its name.
struct Found<'a> {
    name: &'a str,
    texts: &'a [(usize, String)],
    /// Each place, and which text is there.
    at: Vec<(Range<usize>, usize)>,
    /// A long name that is made of what is in it ends in the middle of a text,
    /// as in "Eastvale Univers". This is where that one begins.
    cut: usize,
}

impl<'a> Found<'a> {
    fn new(name: &'a str, texts: &'a [(usize, String)]) -> Self {
        let mut found = Found {
            name,
            texts,
            at: Vec::new(),
            cut: name.len(),
        };
        let mut places = name.char_indices().map(|(at, _)| at);
        let is_cut = |at: &usize| {
            let end = end_of(&name[*at..]);
            let begins_so = |t: &str| t.starts_with(end) && !name.contains(t);
            texts.iter().any(|(_, t)| begins_so(t)) && found.begins(*at)
        };
        found.cut = places.find(is_cut).unwrap_or(name.len());
        found
    }

    /// Looks for text `n` where no other is, nor a longer one that was cut off.
    /// Half a word is not it: "Work" is not in "Works".
    fn find(&mut self, n: usize) -> bool {
        let text = &*self.texts[n].1;
        let is_free = |at: &usize| {
            let (at, end) = (*at, at + text.len());
            let mut others = self.at.iter();
            others.all(|(o, _)| end <= o.start || o.end <= at)
                && (end <= self.cut || self.name.len() - self.cut <= text.len())
                && self.begins(at)
                && self.ends(end)
        };
        let mut places = self.name.match_indices(text).map(|(at, _)| at);
        let Some(at) = places.find(is_free) else {
            return false;
        };
        self.at.push((at..at + text.len(), n));
        true
    }

    /// Whether a text can begin at `at`. It can be right beside another one.
    fn begins(&self, at: usize) -> bool {
        let before = &self.name[..at];
        !self.is_in_a_word(at) || self.texts.iter().any(|(_, t)| before.ends_with(&**t))
    }

    fn ends(&self, at: usize) -> bool {
        let after = end_of(&self.name[at..]);
        let begins = |t: &str| after.starts_with(t) || t.starts_with(after);
        !self.is_in_a_word(at) || self.texts.iter().any(|(_, t)| begins(t))
    }

    /// Whether a word goes on at `at`. After a small letter, a capital or a digit
    /// mostly begins another text, as in "College2013" and "CollegeWork".
    fn is_in_a_word(&self, at: usize) -> bool {
        let (before, after) = self.name.split_at(at);
        let (Some(a), Some(b)) = (before.chars().next_back(), after.chars().next()) else {
            return false;
        };
        let is_another = a.is_lowercase() && b.is_uppercase();
        a.is_alphabetic() && b.is_alphabetic() && !is_another || a.is_numeric() && b.is_numeric()
    }

    /// The name without them. The last is what comes after all of them.
    fn rest(&mut self) -> Vec<&'a str> {
        self.at.sort_by_key(|(f, _)| f.start);
        let ends = self.at.iter().map(|(f, _)| f.end);
        let starts = self.at.iter().map(|(f, _)| f.start);
        let starts = starts.chain([self.name.len()]);
        let between = std::iter::once(0).chain(ends).zip(starts);
        between.map(|(a, b)| &self.name[a..b]).collect()
    }
}

/// `name` without the mark of one that was cut off.
fn end_of(name: &str) -> &str {
    name.trim_end_matches(['…', ' '])
}

/// Where the beginning of `text`, and no more of it, is the end of `name`.
fn cut_off(name: &str, text: &str) -> Option<usize> {
    let name = end_of(name);
    let words = name.match_indices(' ').map(|(at, _)| at + 1);
    std::iter::once(0)
        .chain(words)
        .find(|at| *at < name.len() && text.starts_with(&name[*at..]))
}

/// The most that is read of a page, in characters.
const MAX_PAGE: usize = 20_000;

/// All that a page says, or the first app where none of them shows one: each
/// text on a line of its own, in the order of reading. Of a field it is what is
/// in it, and of one for a password nothing. `None`: it says nothing.
pub fn all(parts: &[RawSnapshot]) -> Option<String> {
    let mut pages: Vec<(&RawSnapshot, Texts<'_>, Range<usize>)> = Vec::new();
    for part in parts {
        let texts = Texts::new(&part.elements);
        let pages_in = (0..part.elements.len())
            .filter(|i| part.elements[*i].role == Role::WebArea)
            .map(|i| texts.inside(i));
        // Others in it are what a page shows of another one.
        let page = pages_in.max_by_key(ExactSizeIterator::len);
        pages.push((part, texts, page.unwrap_or(0..0)));
    }
    let largest = pages.iter().max_by_key(|p| p.2.len());
    let (part, texts, page) = match largest {
        Some(p) if !p.2.is_empty() => (p.0, &p.1, p.2.clone()),
        _ => pages.first().map(|p| (p.0, &p.1, 0..p.0.elements.len()))?,
    };
    let mut lines: Vec<String> = Vec::new();
    let mut left = MAX_PAGE;
    for i in page {
        let e = &part.elements[i];
        let value = e.value.as_deref().map(str::trim).filter(|v| !v.is_empty());
        let said = match (&e.role, value) {
            _ if e.secure || e.role == Role::SecureTextField => None,
            (Role::TextArea, v) => v.map(str::to_string),
            (r, v) if r.is_text_input() => v.map(|v| match plain(&e.label) {
                name if name.is_empty() => v.into(),
                name => format!("{name}: {v}"),
            }),
            _ => texts.own(i),
        };
        let Some(said) = said.filter(|s| lines.last() != Some(s)) else {
            continue;
        };
        let long = said.chars().count() + 1;
        if long > left {
            lines.push(said.chars().take(left).collect());
            break;
        }
        left -= long;
        lines.push(said);
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// `s` on one line, without what shows nothing.
fn plain(s: &str) -> String {
    let hidden = |c: char| is_invisible(c) || c == '\u{fffc}';
    let shown: String = s.chars().filter(|c| !hidden(*c)).collect();
    shown.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::Rect;
    use crate::snapshot::{AppContext, ElementSource, NativeHandle};

    fn own(elements: &[(&str, &str, Option<u32>)]) -> Vec<String> {
        let roles: Vec<Role> = elements.iter().map(|e| Role::from_name(e.0)).collect();
        let said = elements.iter().zip(&roles).map(|(e, role)| Said {
            role,
            label: e.1,
            parent: e.2,
        });
        let texts = Texts::new(said);
        (0..elements.len()).filter_map(|i| texts.own(i)).collect()
    }

    #[test]
    fn nothing_is_said_twice() {
        // A caption in Chrome, and the same one in Firefox.
        let chrome = [
            ("group", "Languages Tick all that you speak.", None),
            ("static_text", "Languages\u{fffc}", Some(0)),
            ("static_text", "Languages", Some(1)),
            ("group", "Tick all that you speak.", Some(1)),
            ("static_text", "Tick all that you speak.", Some(3)),
            ("check_box", "English", Some(0)),
        ];
        let firefox = [
            ("group", "Languages Tick all that you speak.", None),
            ("static_text", "Languages Tick all that you speak.", Some(0)),
            ("static_text", "Tick all that you speak.", Some(1)),
        ];
        let want = ["Languages", "Tick all that you speak."];
        assert_eq!(own(&chrome), want);
        assert_eq!(own(&firefox), want);
        // A name that nothing in it says.
        let named = [
            ("group", "Home address", None),
            ("static_text", "Street", Some(0)),
            ("static_text", "/", Some(0)),
        ];
        assert_eq!(own(&named), ["Home address", "Street"]);
        let one = [
            ("group", "Option A", None),
            ("static_text", "Apple", Some(0)),
        ];
        assert_eq!(own(&one), ["Option A", "Apple"]);
    }

    /// A browser names a group by all that is in it, up to some length.
    #[test]
    fn a_name_that_was_cut_off_is_no_text() {
        let page = |name: &str| {
            let elements = [
                ("group", name, None),
                ("heading", "Maya Novak", Some(0)),
                ("static_text", "Maya Novak", Some(1)),
                ("static_text", "Larkspur College", Some(0)),
                ("static_text", "2013", Some(0)),
                ("static_text", "Eastvale University", Some(0)),
                ("static_text", "Skills", Some(0)),
            ];
            own(&elements)
        };
        let want = page("");
        assert_eq!(want.len(), 5);
        for name in [
            "Maya NovakLarkspur College2013Eastvale Univers",
            "Maya Novak Larkspur College 2013 Eastvale Univers…",
            "Maya NovakLarkspur College2013E",
            "Maya NovakLarkspur Col",
            "Maya NovakLarkspur College2013Eastvale University",
        ] {
            assert_eq!(page(name), want, "{name}");
        }
        // What nothing in it says stays.
        let more = page("CV of Maya NovakLarkspur College2013Eastvale Un");
        assert_eq!(more[0], "CV of");
    }

    /// A heading has a text of the same words in it: one text, and not two.
    #[test]
    fn no_text_is_taken_out_of_another() {
        let page = |name: &str| {
            own(&[
                ("group", name, None),
                ("heading", "Dana Whitfield", Some(0)),
                ("static_text", "Dana Whitfield", Some(1)),
                ("heading", "Work", Some(0)),
                ("static_text", "Work", Some(3)),
                ("static_text", "Larkspur Works", Some(0)),
                ("static_text", "2013 to 2016", Some(0)),
                ("static_text", "full-time", Some(0)),
                ("heading", "Education", Some(0)),
                ("static_text", "Education", Some(8)),
                ("static_text", "2013", Some(0)),
                ("static_text", "Social Work and Care", Some(0)),
                ("static_text", "Physical Education", Some(0)),
            ])
        };
        let want = page("");
        assert_eq!(want.len(), 9);
        for name in [
            "Dana Whitfield Work Larkspur Works 2013 to 2016 full-time Education 2013 \
             Social Work and Care Physical Education",
            "Dana WhitfieldWorkLarkspur Works2013 to 2016full-timeEducation2013\
             Social Work and CarePhysical Education",
            // Cut off, also where another text could be.
            "Dana WhitfieldWorkLarkspur Works2013 to 2016full-timeEducation2013Social Work and",
            "Dana WhitfieldWorkLarkspur Works2013 to 2016full-timeEducation2013Social Work",
            "Dana WhitfieldWorkLarkspur Works2013 to 2016full-ti",
            "Dana WhitfieldWorkLarkspur Works2013",
            "Dana WhitfieldWorkLarkspur Work…",
        ] {
            assert_eq!(page(name), want, "{name}");
        }
        // Half a word is not what the text says.
        let named = |name| own(&[("group", name, None), ("static_text", "Work", Some(0))]);
        for name in ["Larkspur Works", "Ironwork", "Homeworker"] {
            assert_eq!(named(name), [name, "Work"]);
        }
        let kanji = [
            ("group", "大阪市の仕事", None),
            ("static_text", "市", Some(0)),
        ];
        assert_eq!(own(&kanji), ["大阪市の仕事", "市"]);
        assert_eq!(named("Work at Larkspur"), ["at Larkspur", "Work"]);
        // A name may have its parts in another order.
        let turned = [
            ("group", "Tick all that you speak. Languages", None),
            ("static_text", "Languages", Some(0)),
            ("static_text", "Tick all that you speak.", Some(0)),
        ];
        assert_eq!(own(&turned), ["Languages", "Tick all that you speak."]);
    }

    /// A paragraph is named by its own words, up to a length. What a link in it
    /// says is not in the name: "and" is found there, but in another place.
    #[test]
    fn a_short_text_is_not_taken_out_of_a_long_one() {
        let page = |name: &str| {
            own(&[
                ("group", name, None),
                ("link", "bread and rolls", Some(0)),
                ("static_text", "bread", Some(1)),
                ("static_text", "and", Some(1)),
                ("static_text", "rolls", Some(1)),
                ("static_text", "The shop sells", Some(0)),
                ("static_text", ", cakes and coffee, and is open", Some(0)),
                ("link", "all year", Some(0)),
                (
                    "static_text",
                    "except on Mondays and holidays in May.",
                    Some(0),
                ),
            ])
        };
        let want = page("");
        // The link has three of them.
        assert_eq!(want.len(), 7);
        for name in [
            "The shop sells , cakes and coffee, and is open except on Mondays and holidays in May.",
            // Cut off after a word, and in one.
            "The shop sells , cakes and coffee, and is open except on Mondays and holidays",
            "The shop sells , cakes and coffee, and is open except on Mondays and holi",
            "The shop sells , cakes and cof",
        ] {
            assert_eq!(page(name), want, "{name}");
        }
        // In capitals, a word is a word as well.
        let shops = [
            ("group", "WORKSHOPS IN MAY", None),
            ("static_text", "WORK", Some(0)),
            ("static_text", "IN MAY", Some(0)),
        ];
        assert_eq!(own(&shops), ["WORKSHOPS", "WORK", "IN MAY"]);
    }

    /// A role, a label, a value, and what it is in.
    type Line<'a> = (&'a str, &'a str, Option<&'a str>, Option<u32>);

    fn app(name: &str, elements: &[Line<'_>]) -> RawSnapshot {
        let element = |(i, e): (usize, &Line<'_>)| RawElement {
            handle: NativeHandle(i as u64),
            identity: i as u64,
            role: Role::from_name(e.0),
            label: e.1.into(),
            value: e.2.map(str::to_string),
            frame: Rect::default(),
            enabled: true,
            focused: false,
            selected: false,
            secure: false,
            parent: e.3,
        };
        RawSnapshot {
            source: ElementSource::Ax,
            app: AppContext {
                name: name.into(),
                ..AppContext::default()
            },
            elements: elements.iter().enumerate().map(element).collect(),
        }
    }

    #[test]
    fn a_page_is_read_from_top_to_bottom() {
        let browser = app(
            "Firefox",
            &[
                ("window", "CV - Firefox", None, None),
                ("text_field", "Address", Some("127.0.0.1/cv"), Some(0)),
                ("web_area", "CV", None, Some(0)),
                ("heading", "Dana Whitfield", None, Some(2)),
                ("static_text", "Dana Whitfield", None, Some(3)),
                ("static_text", "Portland · ", None, Some(2)),
                ("link", "dana@example.com", None, Some(5)),
                ("text_field", "Phone", Some("555 0100"), Some(2)),
                (
                    "text_area",
                    "Notes",
                    Some("First line\nSecond line"),
                    Some(2),
                ),
                ("secure_text_field", "Password", Some("hunter2"), Some(2)),
                ("web_area", "An advert", None, Some(2)),
                ("static_text", "Buy now", None, Some(10)),
                ("button", "Print", None, Some(2)),
                ("static_text", "Print", None, Some(0)),
            ],
        );
        let want = "Dana Whitfield\nPortland ·\ndana@example.com\nPhone: 555 0100\n\
                    First line\nSecond line\nBuy now";
        assert_eq!(all(std::slice::from_ref(&browser)).as_deref(), Some(want));
        // The page of a browser that is driven comes last.
        let files = app("Files", &[("window", "Home", None, None)]);
        assert_eq!(all(&[files.clone(), browser]).as_deref(), Some(want));
        // Without a page it is the window.
        let notes = [
            ("window", "", None, None),
            ("text_area", "", Some("Call Ada"), Some(0)),
        ];
        let notes = app("Notes", &notes);
        assert_eq!(all(&[notes, files]).as_deref(), Some("Call Ada"));
        assert_eq!(all(&[]), None);
        assert_eq!(all(&[app("Empty", &[("window", "", None, None)])]), None);
    }

    #[test]
    fn a_very_long_page_is_cut() {
        let texts: Vec<String> = (0..10)
            .map(|i| format!("{i} {}", "word ".repeat(1_000)))
            .collect();
        let texts: Vec<_> = texts
            .iter()
            .map(|t| ("static_text", t.as_str(), None, None))
            .collect();
        let read = all(&[app("Reader", &texts)]).unwrap();
        assert_eq!(read.chars().count(), MAX_PAGE);
        assert!(read.starts_with("0 word word"));
    }
}

//! What the elements of a screen say, without saying it twice.
//!
//! A paragraph often holds a text of the same words, a caption one of some of
//! its words, and a group is named by what is in it. [`Texts::own`] is what an
//! element says besides all that.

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
        let mut own = plain(self.said[i].label);
        for t in self.inside(i).filter(|t| self.is_text(*t)) {
            let inner = plain(self.said[t].label);
            if !inner.is_empty()
                && let Some(at) = own.find(&inner)
            {
                own.replace_range(at..at + inner.len(), " ");
            }
        }
        let own = plain(&own);
        own.contains(char::is_alphanumeric).then_some(own)
    }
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

//! Text with parameters: `{name}` stands for a parameter, and `{{` / `}}`
//! are literal braces.

use std::collections::BTreeMap;

use thiserror::Error;

/// Parameter values, by name.
pub type Args = BTreeMap<String, String>;

/// The longest parameter name.
pub const MAX_NAME: usize = 32;

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum TemplateError {
    #[error("{0:?}: a `{{` is not closed (write `{{{{` for a brace)")]
    Unclosed(String),
    #[error("{0:?}: a `}}` was not opened (write `}}}}` for a brace)")]
    Stray(String),
    #[error("{{{0}}} is not a parameter name: lowercase letters, digits and `_`, from a letter")]
    BadName(String),
    #[error("no value for {{{0}}}")]
    Missing(String),
}

/// A piece of a template.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Piece<'a> {
    Text(String),
    Slot(&'a str),
}

pub fn is_name(s: &str) -> bool {
    let mut c = s.chars();
    c.next().is_some_and(|f| f.is_ascii_lowercase())
        && s.len() <= MAX_NAME
        && c.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// The pieces of `s`.
pub fn pieces(s: &str) -> Result<Vec<Piece<'_>>, TemplateError> {
    let mut out = Vec::new();
    let mut text = String::new();
    let mut rest = s;
    while let Some(i) = rest.find(['{', '}']) {
        text.push_str(&rest[..i]);
        let brace = &rest[i..i + 1];
        let after = &rest[i + 1..];
        if after.starts_with(brace) {
            text.push_str(brace);
            rest = &after[1..];
            continue;
        }
        if brace == "}" {
            return Err(TemplateError::Stray(s.to_string()));
        }
        let Some(end) = after.find('}') else {
            return Err(TemplateError::Unclosed(s.to_string()));
        };
        let name = &after[..end];
        if !is_name(name) {
            return Err(TemplateError::BadName(name.to_string()));
        }
        if !text.is_empty() {
            out.push(Piece::Text(std::mem::take(&mut text)));
        }
        out.push(Piece::Slot(name));
        rest = &after[end + 1..];
    }
    text.push_str(rest);
    if !text.is_empty() {
        out.push(Piece::Text(text));
    }
    Ok(out)
}

/// The parameters `s` uses.
pub fn slots(s: &str) -> Result<Vec<&str>, TemplateError> {
    Ok(pieces(s)?
        .into_iter()
        .filter_map(|p| match p {
            Piece::Slot(n) => Some(n),
            Piece::Text(_) => None,
        })
        .collect())
}

/// `s` with its parameters filled in. In a URL, values are
/// percent-encoded.
pub fn fill(s: &str, args: &Args, url: bool) -> Result<String, TemplateError> {
    let mut out = String::with_capacity(s.len());
    for p in pieces(s)? {
        match p {
            Piece::Text(t) => out.push_str(&t),
            Piece::Slot(n) => {
                let v = args
                    .get(n)
                    .ok_or_else(|| TemplateError::Missing(n.to_string()))?;
                if url {
                    out.push_str(&percent_encode(v));
                } else {
                    out.push_str(v);
                }
            }
        }
    }
    Ok(out)
}

/// `s` as a template that means `s`.
pub fn escape(s: &str) -> String {
    s.replace('{', "{{").replace('}', "}}")
}

/// Every byte but the unreserved ones (RFC 3986) as `%XX`: right in a
/// path and in a query.
pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// As in a form: spaces as `+`, the rest as [`percent_encode`].
pub fn form_encode(s: &str) -> String {
    s.split(' ')
        .map(percent_encode)
        .collect::<Vec<_>>()
        .join("+")
}

/// `s` with each whole-word occurrence of `value` replaced by `{name}`.
/// `s` is a template: `value` is looked for in its text only, never in a
/// slot an earlier value made (`{field_123}` keeps its name when `123` is
/// a value too). A word ends where a letter or digit is next to something
/// else; a slot's braces are something else.
pub(super) fn parameterize(s: &str, value: &str, name: &str, whole_word: bool) -> String {
    let Ok(parts) = pieces(s) else {
        return s.to_string();
    };
    if value.is_empty() {
        return s.to_string();
    }
    let slot = format!("{{{name}}}");
    let bounded = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric());
    let mut out = String::with_capacity(s.len());
    for p in parts {
        let text = match p {
            Piece::Slot(n) => {
                out.push('{');
                out.push_str(n);
                out.push('}');
                continue;
            }
            Piece::Text(t) => t,
        };
        let mut rest = text.as_str();
        let mut prev: Option<char> = None;
        while let Some(i) = find_ci(rest, value) {
            let end = i + value.len();
            let before = rest[..i].chars().next_back().or(prev);
            let after = rest[end..].chars().next();
            if !whole_word || (bounded(before) && bounded(after)) {
                out.push_str(&escape(&rest[..i]));
                out.push_str(&slot);
            } else {
                out.push_str(&escape(&rest[..end]));
            }
            prev = rest[..end].chars().next_back();
            rest = &rest[end..];
        }
        out.push_str(&escape(rest));
    }
    out
}

/// The byte offset of `needle` in `hay`, ignoring ASCII case and, for
/// other letters, their simple lowercase.
pub(super) fn find_ci(hay: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() {
        return None;
    }
    let n: Vec<char> = needle.chars().flat_map(char::to_lowercase).collect();
    'outer: for (i, _) in hay.char_indices() {
        let mut h = hay[i..].chars().flat_map(char::to_lowercase);
        for want in &n {
            match h.next() {
                Some(c) if c == *want => {}
                _ => continue 'outer,
            }
        }
        // The match must end on a character boundary of `hay`.
        let mut len = 0;
        let mut lowered = 0;
        for c in hay[i..].chars() {
            if lowered >= n.len() {
                break;
            }
            lowered += c.to_lowercase().count();
            len += c.len_utf8();
        }
        if lowered == n.len() && len == needle.len() {
            return Some(i);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(kv: &[(&str, &str)]) -> Args {
        kv.iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    #[test]
    fn templates_fill_and_escape() {
        let a = args(&[("query", "flights to Rome"), ("n", "3")]);
        assert_eq!(
            fill("search {query}", &a, false).unwrap(),
            "search flights to Rome"
        );
        assert_eq!(
            fill("https://x.test/s?q={query}&n={n}", &a, true).unwrap(),
            "https://x.test/s?q=flights%20to%20Rome&n=3"
        );
        assert_eq!(fill("{{\"a\": {n}}}", &a, false).unwrap(), "{\"a\": 3}");
        assert_eq!(fill(&escape("{x}"), &a, false).unwrap(), "{x}");
        assert_eq!(
            fill("{who}", &a, false),
            Err(TemplateError::Missing("who".into()))
        );
        assert!(matches!(pieces("a {b"), Err(TemplateError::Unclosed(_))));
        assert!(matches!(pieces("a } b"), Err(TemplateError::Stray(_))));
        assert!(matches!(pieces("{Bad}"), Err(TemplateError::BadName(_))));
        assert!(matches!(pieces("{}"), Err(TemplateError::BadName(_))));
        assert_eq!(slots("{a} and {b_2}").unwrap(), ["a", "b_2"]);
        assert_eq!(percent_encode("é &+/"), "%C3%A9%20%26%2B%2F");
    }

    #[test]
    fn a_value_is_never_looked_for_inside_a_slot() {
        assert_eq!(
            parameterize("Book {field_123} now", "123", "pin", false),
            "Book {field_123} now"
        );
        assert_eq!(
            parameterize("Book {field_123} for 123", "123", "pin", false),
            "Book {field_123} for {pin}"
        );
        assert_eq!(
            parameterize("{a}x{b}", "x", "c", true),
            "{a}{c}{b}",
            "a slot's braces end a word"
        );
        // Escaped braces stay escaped around a new slot.
        assert_eq!(
            parameterize("{{123}} {n_123}", "123", "pin", false),
            "{{{pin}}} {n_123}"
        );
    }

    #[test]
    fn values_become_slots_only_as_whole_words() {
        assert_eq!(
            parameterize("Paris trip to paris", "paris", "city", true),
            "{city} trip to {city}"
        );
        assert_eq!(parameterize("Parisian", "Paris", "city", true), "Parisian");
        assert_eq!(
            parameterize("Parisian", "Paris", "city", false),
            "{city}ian"
        );
        // Braces in the text are escaped, and stay so.
        let t = escape("{Paris}");
        assert_eq!(parameterize(&t, "Paris", "city", true), "{{{city}}}");
        assert_eq!(
            fill("{{{city}}}", &args(&[("city", "Rome")]), false).unwrap(),
            "{Rome}"
        );
        assert_eq!(
            find_ci("Straße", "STRASSE"),
            None,
            "no length-changing folds"
        );
        assert_eq!(find_ci("an ÉCLAIR", "éclair"), Some(3));
    }
}

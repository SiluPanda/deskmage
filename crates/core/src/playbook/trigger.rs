//! Matching a request against a playbook's triggers.
//!
//! A trigger is a template: `search wikipedia for {topic}`. Its words
//! match the request's words in any case, ignoring the punctuation around
//! them; a parameter takes one or more whole words. Two parameters must
//! have a word between them, so a match is never a guess about where one
//! ends.

use super::template::{Args, Piece, TemplateError, pieces};

/// The most words a request may have to be matched.
pub const MAX_WORDS: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Tok {
    Word(String),
    Slot(String),
}

/// Characters trimmed around a word.
fn is_punct(c: char) -> bool {
    c.is_ascii_punctuation() && c != '{' && c != '}' || "“”‘’«»…–—".contains(c)
}

fn norm(w: &str) -> String {
    w.trim_matches(is_punct).to_lowercase()
}

/// The trigger's words and parameters, or why it is not a trigger.
fn tokens(trigger: &str) -> Result<Vec<Tok>, String> {
    let mut out = Vec::new();
    for w in trigger.split_whitespace() {
        let ps = pieces(w).map_err(|e: TemplateError| e.to_string())?;
        match ps.as_slice() {
            [Piece::Slot(n)] => {
                if matches!(out.last(), Some(Tok::Slot(_))) {
                    return Err(format!(
                        "{{{n}}} follows another parameter: put a word between them"
                    ));
                }
                out.push(Tok::Slot((*n).to_string()));
            }
            ps if ps.iter().any(|p| matches!(p, Piece::Slot(_))) => {
                return Err(format!(
                    "{w:?}: a parameter must be a word of its own, with spaces around it"
                ));
            }
            _ => {
                let n = norm(&super::template::fill(w, &Args::new(), false).unwrap_or_default());
                if !n.is_empty() {
                    out.push(Tok::Word(n));
                }
            }
        }
    }
    if !out.iter().any(|t| matches!(t, Tok::Word(_))) {
        return Err("a trigger needs at least one word that is not a parameter".into());
    }
    Ok(out)
}

/// Check a trigger; the parameters it uses.
pub fn check_trigger(trigger: &str) -> Result<Vec<String>, String> {
    Ok(tokens(trigger)?
        .into_iter()
        .filter_map(|t| match t {
            Tok::Slot(n) => Some(n),
            Tok::Word(_) => None,
        })
        .collect())
}

/// The parameters `request` gives `trigger`, if it matches.
pub fn match_trigger(trigger: &str, request: &str) -> Option<Args> {
    let toks = tokens(trigger).ok()?;
    let words: Vec<(&str, String)> = request
        .split_whitespace()
        .map(|w| (w, norm(w)))
        .filter(|(_, n)| !n.is_empty())
        .collect();
    if words.len() > MAX_WORDS {
        return None;
    }
    let mut got: Vec<(String, usize, usize)> = Vec::new();
    if !go(&toks, &words, 0, &mut got) {
        return None;
    }
    let mut args = Args::new();
    for (name, a, b) in got {
        let v = words[a..b]
            .iter()
            .map(|(w, _)| *w)
            .collect::<Vec<_>>()
            .join(" ");
        let v = v.trim_matches(|c| "\"'“”‘’«»".contains(c));
        let v = v.trim_end_matches(['.', '!', '?', ',', ';', ':']);
        let v = v.trim_matches(|c| "\"'“”‘’«»".contains(c)).trim();
        if v.is_empty() {
            return None;
        }
        args.insert(name, v.to_string());
    }
    Some(args)
}

/// Match `toks` against `words[at..]`, each parameter taking the fewest
/// words that let the rest match. A parameter used twice must be given
/// the same words twice.
fn go(
    toks: &[Tok],
    words: &[(&str, String)],
    at: usize,
    got: &mut Vec<(String, usize, usize)>,
) -> bool {
    let Some(t) = toks.first() else {
        return at == words.len();
    };
    match t {
        Tok::Word(w) => {
            words.get(at).is_some_and(|(_, n)| n == w) && go(&toks[1..], words, at + 1, got)
        }
        Tok::Slot(name) => {
            let earlier = got.iter().find(|(n, _, _)| n == name).map(|(_, a, b)| {
                words[*a..*b]
                    .iter()
                    .map(|(_, n)| n.clone())
                    .collect::<Vec<_>>()
            });
            for end in at + 1..=words.len() {
                if let Some(e) = &earlier {
                    let now: Vec<String> = words[at..end].iter().map(|(_, n)| n.clone()).collect();
                    if &now != e {
                        continue;
                    }
                }
                got.push((name.clone(), at, end));
                if go(&toks[1..], words, end, got) {
                    return true;
                }
                got.pop();
            }
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(t: &str, r: &str) -> Option<Vec<(String, String)>> {
        match_trigger(t, r).map(|a| a.into_iter().collect())
    }

    fn kv(pairs: &[(&str, &str)]) -> Option<Vec<(String, String)>> {
        Some(
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect(),
        )
    }

    #[test]
    fn words_match_in_any_case_and_parameters_take_the_rest() {
        assert_eq!(
            m(
                "search wikipedia for {topic}",
                "Search Wikipedia for Rust language."
            ),
            kv(&[("topic", "Rust language")])
        );
        assert_eq!(
            m(
                "search wikipedia for {topic}",
                "search wikipedia for “ownership”"
            ),
            kv(&[("topic", "ownership")])
        );
        assert_eq!(
            m("search wikipedia for {topic}", "search wikipedia for"),
            None
        );
        assert_eq!(
            m("search wikipedia for {topic}", "search google for cats"),
            None
        );
        assert_eq!(m("make a note", "Make a note!"), kv(&[]));
        assert_eq!(m("make a note", "make a note now"), None);
    }

    #[test]
    fn parameters_take_the_fewest_words_that_let_the_rest_match() {
        assert_eq!(
            m("send {msg} to {who}", "send see you at 5 to Sam"),
            kv(&[("msg", "see you at 5"), ("who", "Sam")])
        );
        assert_eq!(
            m("send {msg} to {who}", "send go to bed to Sam"),
            kv(&[("msg", "go"), ("who", "bed to Sam")])
        );
        assert_eq!(
            m("copy {f} to {f}", "copy a.txt to a.txt"),
            kv(&[("f", "a.txt")])
        );
        assert_eq!(m("copy {f} to {f}", "copy a.txt to b.txt"), None);
    }

    #[test]
    fn bad_triggers_are_refused() {
        assert!(check_trigger("{a} {b}").is_err());
        assert!(check_trigger("{a}").is_err());
        assert!(check_trigger("open {a}.txt").is_err());
        assert!(check_trigger("open {A}").is_err());
        assert_eq!(check_trigger("rename {a} to {b}").unwrap(), ["a", "b"]);
        // A literal brace is a word like any other.
        assert_eq!(m("type {{x}}", "type {x}"), kv(&[]));
    }
}

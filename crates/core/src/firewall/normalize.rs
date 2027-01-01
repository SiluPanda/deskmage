//! Label normalization that obfuscation cannot get around.
//!
//! Applied to every on-screen label before lexicon matching:
//! NFKD (folds fullwidth / compatibility forms **and** decomposes precomposed
//! accents, so "Sénd" becomes "s" "e" U+0301 "n" "d") → drop invisible format
//! characters (zero-width joiners, bidi controls, variation selectors, tag
//! characters, soft hyphens) → drop every combining mark → map common
//! Cyrillic/Greek homoglyphs to their Latin look-alikes → lowercase (dropping
//! any marks the case mapping introduces) → non-alphanumerics become spaces
//! → collapse whitespace. A second "leet" skeleton (`s3nd` → `send`) is matched as well;
//! both can only *add* matches, so normalization can raise a risk tier but
//! never lower one.

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

/// Characters that render as nothing (or nearly nothing) and are commonly
/// abused to split keywords.
pub fn is_invisible(c: char) -> bool {
    matches!(c as u32,
        0x00AD | 0x034F | 0x061C | 0x115F | 0x1160 | 0x17B4 | 0x17B5
        | 0x180B..=0x180F
        | 0x200B..=0x200F
        | 0x202A..=0x202E
        | 0x2060..=0x206F
        | 0x3164 | 0xFE00..=0xFE0F | 0xFEFF | 0xFFA0
        | 0x1D173..=0x1D17A
        | 0xE0000..=0xE0FFF)
}

/// Latin skeleton for common confusables (lowercase output).
fn confusable(c: char) -> Option<char> {
    Some(match c {
        // Cyrillic lowercase
        'а' => 'a',
        'в' => 'b',
        'е' => 'e',
        'ё' => 'e',
        'к' => 'k',
        'м' => 'm',
        'н' => 'h',
        'о' => 'o',
        'р' => 'p',
        'с' => 'c',
        'т' => 't',
        'у' => 'y',
        'х' => 'x',
        'ѕ' => 's',
        'і' => 'i',
        'ї' => 'i',
        'ј' => 'j',
        'ԁ' => 'd',
        'һ' => 'h',
        'ԛ' => 'q',
        'ԝ' => 'w',
        'ӏ' => 'l',
        'ɡ' => 'g',
        'ո' => 'n',
        'ս' => 'u',
        // Cyrillic uppercase
        'А' => 'a',
        'В' => 'b',
        'Е' => 'e',
        'Ё' => 'e',
        'К' => 'k',
        'М' => 'm',
        'Н' => 'h',
        'О' => 'o',
        'Р' => 'p',
        'С' => 'c',
        'Т' => 't',
        'У' => 'y',
        'Х' => 'x',
        'Ѕ' => 's',
        'І' => 'i',
        'Ї' => 'i',
        'Ј' => 'j',
        'Ԁ' => 'd',
        'Һ' => 'h',
        'Ԛ' => 'q',
        'Ԝ' => 'w',
        'Ӏ' => 'l',
        // Greek
        'α' => 'a',
        'β' => 'b',
        'ε' => 'e',
        'η' => 'n',
        'ι' => 'i',
        'κ' => 'k',
        'ν' => 'v',
        'ο' => 'o',
        'ρ' => 'p',
        'τ' => 't',
        'υ' => 'u',
        'χ' => 'x',
        'ω' => 'w',
        'Α' => 'a',
        'Β' => 'b',
        'Ε' => 'e',
        'Ζ' => 'z',
        'Η' => 'h',
        'Ι' => 'i',
        'Κ' => 'k',
        'Μ' => 'm',
        'Ν' => 'n',
        'Ο' => 'o',
        'Ρ' => 'p',
        'Τ' => 't',
        'Υ' => 'y',
        'Χ' => 'x',
        // Latin extensions frequently used as look-alikes
        'ı' => 'i',
        'ł' => 'l',
        'ø' => 'o',
        'đ' => 'd',
        'ħ' => 'h',
        'ŧ' => 't',
        _ => return None,
    })
}

fn leet(c: char) -> char {
    match c {
        '0' => 'o',
        '1' => 'i',
        '3' => 'e',
        '4' => 'a',
        '5' => 's',
        '7' => 't',
        '@' => 'a',
        '$' => 's',
        '!' => 'i',
        '|' => 'l',
        _ => c,
    }
}

fn finish(chars: impl Iterator<Item = char>) -> String {
    let mut out = String::new();
    let mut pending_space = false;
    for c in chars {
        if c.is_alphanumeric() {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            pending_space = false;
            out.push(c);
        } else {
            pending_space = true;
        }
    }
    out
}

/// Combining marks: General_Category=Mark plus the combining blocks
/// (accents stacked on letters, e.g. "s̲e̲n̲d̲", or decomposed "é").
fn is_mark(c: char) -> bool {
    is_combining_mark(c)
        || matches!(c as u32, 0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F)
}

/// Pre-mapping shared by both skeletons: NFKD (decomposition, so precomposed
/// accents split off and are stripped like stacked ones), strip invisibles,
/// strip marks, fold confusables, lowercase.
fn base_chars(s: &str) -> Vec<char> {
    s.nfkd()
        .filter(|c| !is_invisible(*c) && !is_mark(*c))
        .map(|c| confusable(c).unwrap_or(c))
        .flat_map(char::to_lowercase)
        .filter(|c| !is_mark(*c))
        .collect()
}

/// Canonical normalized form of a label.
pub fn normalize_label(s: &str) -> String {
    finish(base_chars(s).into_iter())
}

/// The form in which two labels are compared: [`normalize_label`], or, for
/// a label that is only symbols ("+", "×") and so has no such form, those
/// symbols. For finding elements; the lexicon judges words.
pub fn label_key(s: &str) -> String {
    let words = normalize_label(s);
    if !words.is_empty() {
        return words;
    }
    base_chars(s)
        .into_iter()
        // That stands for something in a text: a link, a picture.
        .filter(|c| !c.is_whitespace() && *c != '\u{fffc}')
        .map(|c| match c {
            // The dashes, and the minus sign: people write "-".
            '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
            c => c,
        })
        .collect()
}

/// Leet-folded skeleton (digits/symbols mapped to letters).
pub fn leet_skeleton(s: &str) -> String {
    finish(base_chars(s).into_iter().map(leet))
}

/// Both normalized forms (deduplicated).
pub fn label_forms(s: &str) -> Vec<String> {
    let a = normalize_label(s);
    let b = leet_skeleton(s);
    if a == b { vec![a] } else { vec![a, b] }
}

/// True if `phrase` (already normalized, space-separated words) occurs in
/// `normalized` on word boundaries. Words are also matched with their
/// letters run together ("s e n d", "send-now" → "send now"), which defeats
/// spacing obfuscation. A phrase in a script written without spaces between
/// words (Chinese, Japanese; Korean, which adds endings to a word) is found
/// anywhere in the label.
pub fn contains_phrase(normalized: &str, phrase: &str) -> bool {
    if normalized.is_empty() || phrase.is_empty() {
        return false;
    }
    let words: Vec<&str> = normalized.split(' ').collect();
    let pw: Vec<&str> = phrase.split(' ').collect();
    if words.windows(pw.len()).any(|w| w == pw.as_slice()) {
        return true;
    }
    // Spaced-out letters: "s e n d" → collapse runs of single characters.
    let joined_phrase: String = pw.concat();
    let mut run = String::new();
    for w in &words {
        if w.chars().count() == 1 {
            run.push_str(w);
            if run.contains(&joined_phrase) {
                return true;
            }
        } else {
            run.clear();
        }
    }
    joined_phrase.chars().any(is_unspaced_script) && words.concat().contains(&joined_phrase)
}

/// Letters of scripts whose words are not set apart by spaces, as they are
/// after NFKD: Han, kana, and the jamo that Hangul syllables decompose into.
fn is_unspaced_script(c: char) -> bool {
    matches!(c as u32,
        0x1100..=0x11FF
        | 0x3005..=0x3007
        | 0x3040..=0x30FF
        | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xF900..=0xFAFF
        | 0x20000..=0x3FFFF)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_obfuscations() {
        assert_eq!(
            normalize_label("  SEND\u{200B}  Message!! "),
            "send message"
        );
        assert_eq!(normalize_label("Ѕеnd"), "send"); // Cyrillic Ѕ, е
        assert_eq!(normalize_label("ＳＥＮＤ"), "send"); // fullwidth
        assert_eq!(
            normalize_label("S\u{0332}e\u{0332}n\u{0332}d\u{0332}"),
            "send"
        ); // combining underline
        assert_eq!(normalize_label("De\u{00AD}lete"), "delete"); // soft hyphen
        assert_eq!(normalize_label("Pay\u{202E}"), "pay"); // bidi override
        assert_eq!(leet_skeleton("D3L3T3"), "delete");
        assert_eq!(leet_skeleton("$end"), "send");
    }

    #[test]
    fn precomposed_accents_are_stripped() {
        // Precomposed (NFC) forms must not survive normalization.
        assert_eq!(normalize_label("Sénd"), "send");
        assert_eq!(normalize_label("Délété"), "delete");
        assert_eq!(normalize_label("PÀY NÖW"), "pay now");
        assert_eq!(normalize_label("Ŝëñđ"), "send");
        assert_eq!(normalize_label("Trásh"), "trash");
        // Decomposed (NFD) forms too, and accents on homoglyphs.
        assert_eq!(normalize_label("Se\u{0301}nd"), "send");
        assert_eq!(normalize_label("Ѕе\u{0301}nd"), "send");
        // Fullwidth + accent combined still folds.
        assert_eq!(normalize_label("ＳÉＮＤ"), "send");
        // Lowercasing İ (dotted capital I) must not leave a stray mark.
        assert_eq!(normalize_label("DELETİNG"), "deleting");
    }

    #[test]
    fn a_label_of_symbols_is_told_from_others() {
        assert_eq!(label_key(" + "), "+");
        assert_eq!(label_key("×"), "×");
        assert_eq!(label_key("\u{2212}"), label_key("-"));
        assert_ne!(label_key("+"), label_key("\u{2212}"));
        assert_eq!(label_key("\u{200B}"), "");
        assert_eq!(label_key("\u{FFFC} \u{FFFC}"), "");
        // With words in it, the words are the label.
        assert_eq!(label_key("+ New"), "new");
        assert_eq!(normalize_label("+"), "");
    }

    #[test]
    fn phrase_matching_is_word_based() {
        assert!(contains_phrase("send message", "send"));
        assert!(contains_phrase("move to trash", "move to trash"));
        assert!(!contains_phrase("sender name", "send"));
        assert!(!contains_phrase("resending", "send"));
        assert!(contains_phrase("s e n d now", "send"));
        assert!(!contains_phrase("", "send"));
    }
}

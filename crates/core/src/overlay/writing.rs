//! How a text becomes the letters on a line: which characters draw nothing,
//! which letters run to the left, and which change with their neighbours.
//! The card must say which file it is about in Arabic and in Hindi too.
//!
//! This does what makes a name readable, not all that a typesetter does.

use std::borrow::Cow;

use unicode_normalization::char::is_combining_mark;

/// Chinese, Japanese and Korean letters, and their punctuation.
pub fn east_asian(c: char) -> bool {
    matches!(c, '\u{1100}'..='\u{11ff}' | '\u{2e80}'..='\u{9fff}'
        | '\u{a960}'..='\u{a97f}' | '\u{ac00}'..='\u{d7ff}' | '\u{f900}'..='\u{faff}'
        | '\u{fe30}'..='\u{fe4f}' | '\u{ff00}'..='\u{ffef}' | '\u{20000}'..='\u{3ffff}')
}

/// Which font of a collection writes Chinese characters as people do here.
/// Noto's has Japan's, Korea's, China's, Taiwan's and Hong Kong's, in this
/// order, each with the letters of all.
pub fn region(locale: &str) -> u32 {
    match locale.get(..5).unwrap_or(locale) {
        "zh_CN" | "zh_SG" => 2,
        "zh_TW" => 3,
        "zh_HK" | "zh_MO" => 4,
        l if l.starts_with("ko") => 1,
        _ => 0,
    }
}

/// The letters that a font may lack, and may have only some of: all but
/// Latin's plain ones.
pub fn in_a_word(c: char) -> bool {
    !c.is_ascii() && (c.is_alphabetic() || is_combining_mark(c))
}

/// Characters that only steer the text around them, such as a joiner or a
/// direction mark: nothing is drawn for one, and none turns a file's name
/// around.
pub fn unseen(c: char) -> bool {
    matches!(c, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}'
        | '\u{e0000}'..='\u{e0fff}')
}

/// Hebrew's and Arabic's letters, which run to the left. (Their numbers do
/// not.)
fn leftward(c: char) -> bool {
    let theirs =
        matches!(c, '\u{590}'..='\u{8ff}' | '\u{fb1d}'..='\u{fdff}' | '\u{fe70}'..='\u{fefc}');
    theirs && !c.is_numeric()
}

/// Hindi's short i, which is written before the letters it is spoken after.
const SHORT_I: char = '\u{93f}';

/// `text` as its letters stand on the line, from left to right. `joins`: do
/// the fonts have the shapes of Arabic's letters?
pub fn on_the_line(text: &str, joins: impl FnOnce() -> bool) -> Cow<'_, str> {
    let arabic = text.contains(leftward);
    if !arabic && !text.contains(SHORT_I) {
        return Cow::Borrowed(text);
    }
    // (The marks of vowels are left out, as people mostly do.)
    let mut line: Vec<char> = text
        .chars()
        .filter(|c| !(leftward(*c) && is_combining_mark(*c)))
        .collect();
    short_i(&mut line);
    if arabic && joins() {
        line = joined(&line);
    }
    Cow::Owned(turned(&line))
}

/// Moves each short i of Hindi to where it is written.
fn short_i(line: &mut [char]) {
    const DOT: char = '\u{93c}';
    const NO_VOWEL: char = '\u{94d}';
    for i in 1..line.len() {
        if line[i] != SHORT_I || !matches!(line[i - 1], '\u{904}'..=DOT | '\u{958}'..='\u{95f}') {
            continue;
        }
        // Before all the letters with no vowel between them.
        let mut at = i;
        loop {
            at -= 1;
            if at > 0 && line[at] == DOT {
                at -= 1;
            }
            if at < 2 || line[at - 1] != NO_VOWEL {
                break;
            }
            at -= 1;
        }
        line[at..=i].rotate_right(1);
    }
}

/// How many shapes each letter has, from U+0621 on. They follow each other
/// in the same order from U+FE80 on. Four: alone, and joined to the last, to
/// the next, and to both. Two: it never joins the next.
const SHAPES: [u8; 42] = [
    1, 2, 2, 2, 2, 4, 2, 4, 2, 4, 4, 4, 4, 4, 2, 2, 2, 2, 4, 4, 4, 4, 4, 4, 4, 4, 0, 0, 0, 0, 0, 0,
    4, 4, 4, 4, 4, 4, 4, 2, 2, 4,
];

/// Persian's own letters: their first shape, and how many there are.
const PERSIAN: [(char, u32, u8); 6] = [
    ('\u{67e}', 0xfb56, 4),
    ('\u{686}', 0xfb7a, 4),
    ('\u{698}', 0xfb8a, 2),
    ('\u{6a9}', 0xfb8e, 4),
    ('\u{6af}', 0xfb92, 4),
    ('\u{6cc}', 0xfbfc, 4),
];

/// The first shape of a letter, and how many it has.
fn shapes(c: char) -> Option<(u32, u8)> {
    if let Some((_, first, n)) = PERSIAN.iter().find(|p| p.0 == c) {
        return Some((*first, *n));
    }
    let i = (c as usize).checked_sub(0x621)?;
    let n = *SHAPES.get(i)?;
    let before: u32 = SHAPES[..i].iter().map(|n| u32::from(*n)).sum();
    (n > 0).then_some((0xfe80 + before, n))
}

/// Arabic's letters in the shapes that they have next to each other.
fn joined(line: &[char]) -> Vec<char> {
    // A stroke that makes a word longer, and a joiner.
    let stroke = |c: char| matches!(c, '\u{640}' | '\u{200d}');
    let to_next = |c: char| stroke(c) || shapes(c).is_some_and(|(_, n)| n == 4);
    let to_last = |c: char| stroke(c) || shapes(c).is_some_and(|(_, n)| n > 1);
    let mut out = Vec::with_capacity(line.len());
    let mut i = 0;
    while let Some(&c) = line.get(i) {
        let next = line.get(i + 1).copied();
        i += 1;
        let Some((first, n)) = shapes(c) else {
            out.push(c);
            continue;
        };
        let last = n > 1 && i > 1 && to_next(line[i - 2]);
        // Lam and an alef after it are one letter.
        let alefs = ['\u{622}', '\u{623}', '\u{625}', '\u{627}'];
        let alef = alefs.iter().position(|a| next == Some(*a));
        let shape = if let ('\u{644}', Some(alef)) = (c, alef) {
            i += 1;
            0xfef5 + 2 * alef as u32 + u32::from(last)
        } else {
            let next = n == 4 && next.is_some_and(to_last);
            first + u32::from(last) + 2 * u32::from(next)
        };
        out.extend(char::from_u32(shape));
    }
    out
}

/// The other one of a pair of brackets.
fn other_bracket(c: char) -> Option<char> {
    const PAIRS: [(char, char); 6] = [
        ('(', ')'),
        ('[', ']'),
        ('{', '}'),
        ('<', '>'),
        ('«', '»'),
        ('‹', '›'),
    ];
    PAIRS.iter().find_map(|&(a, b)| match c {
        c if c == a => Some(b),
        c if c == b => Some(a),
        _ => None,
    })
}

/// The letters that run to the left, turned around: each stretch of them,
/// with the numbers and signs in it. A number itself runs to the right.
fn turned(line: &[char]) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(start) = rest.iter().position(|c| leftward(*c)) {
        out.extend(&rest[..start]);
        rest = &rest[start..];
        let rightward = |c: &char| c.is_alphabetic() && !leftward(*c);
        let end = rest.iter().position(rightward).unwrap_or(rest.len());
        let last = |c: &char| leftward(*c) || c.is_numeric();
        let mut end = 1 + rest[..end].iter().rposition(last).unwrap_or(0);
        // A bracket that opens in there closes there.
        let count = |end: usize, c: char| rest[..end].iter().filter(|x| **x == c).count();
        while let Some(&c) = rest.get(end)
            && other_bracket(c).is_some_and(|open| count(end, open) > count(end, c))
        {
            end += 1;
        }
        let mut at = end;
        while at > 0 {
            let mut from = at - 1;
            let number = |i: usize| rest[i].is_numeric();
            while from > 0
                && number(from)
                && (number(from - 1)
                    || (from > 1 && ".,:/".contains(rest[from - 1]) && number(from - 2)))
            {
                from -= if number(from - 1) { 1 } else { 2 };
            }
            let turn = |c: &char| other_bracket(*c).unwrap_or(*c);
            out.extend(rest[from..at].iter().map(turn));
            at = from;
        }
        rest = &rest[end..];
    }
    out.extend(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str) -> String {
        on_the_line(text, || true).into_owned()
    }

    #[test]
    fn chinese_is_written_as_people_do_here() {
        for (locale, n) in [
            ("zh_CN.UTF-8", 2),
            ("zh_TW.UTF-8", 3),
            ("zh_HK", 4),
            ("ko_KR.UTF-8", 1),
            ("ja_JP.UTF-8", 0),
            ("en_US.UTF-8", 0),
            ("C", 0),
            ("", 0),
        ] {
            assert_eq!(region(locale), n, "{locale}");
        }
    }

    #[test]
    fn what_needs_nothing_stays_as_it_is() {
        for text in [
            "",
            "Move “Old notes.txt” to the trash?",
            "删除 “旧笔记”",
            "Größe 12",
        ] {
            let same = on_the_line(text, || unreachable!());
            assert!(matches!(same, Cow::Borrowed(t) if t == text));
        }
    }

    #[test]
    fn arabic_letters_join_and_run_to_the_left() {
        // "File", "peace", "no", and "delete", whose second letter joins
        // only the one before it.
        assert_eq!(line("ملف"), "\u{fed2}\u{fee0}\u{fee3}");
        assert_eq!(line("السلام"), "\u{fee1}\u{fefc}\u{feb4}\u{fedf}\u{fe8d}");
        assert_eq!(line("لا"), "\u{fefb}");
        assert_eq!(line("حذف"), "\u{fed1}\u{feac}\u{fea3}");
        // Persian's own letters; and the marks of vowels are not in the way.
        assert_eq!(line("پیک"), "\u{fb8f}\u{fbff}\u{fb58}");
        assert_eq!(line("مَلَفّ"), line("ملف"));
        // Without the shapes, the letters themselves.
        assert_eq!(on_the_line("ملف", || false), "فلم");
        // Every letter's shapes begin where Unicode has them.
        for (c, first) in [
            ('\u{621}', 0xfe80),
            ('\u{628}', 0xfe8f),
            ('\u{63a}', 0xfecd),
            ('\u{641}', 0xfed1),
            ('\u{64a}', 0xfef1),
        ] {
            assert_eq!(shapes(c).unwrap().0, first, "{c}");
        }
        assert!(shapes('\u{640}').is_none() && shapes('a').is_none());
    }

    #[test]
    fn numbers_and_other_letters_among_them_run_to_the_right() {
        let turned = |text: &str| on_the_line(text, || false).into_owned();
        for (text, on_the_line) in [
            ("Delete “שלום.txt” in Files?", "Delete “םולש.txt” in Files?"),
            ("“שלום 12.txt”", "“12 םולש.txt”"),
            ("שלום (1).pdf", "(1) םולש.pdf"),
            ("שלום (עולם)", "(םלוע) םולש"),
            ("(שלום)", "(םולש)"),
            ("שלום, 10:30!", "10:30 ,םולש!"),
            ("a שלום b עולם c", "a םולש b םלוע c"),
            ("12 שלום", "12 םולש"),
            ("ש 1.5/2", "1.5/2 ש"),
        ] {
            assert_eq!(turned(text), on_the_line, "{text}");
        }
    }

    #[test]
    fn hindis_short_i_goes_before_the_letters_it_follows() {
        // "Hindi", "strength" (two letters with no vowel between them), and
        // a letter with a dot.
        assert_eq!(line("हिन्दी"), "िहन्दी");
        assert_eq!(line("शक्ति"), "शिक्त");
        assert_eq!(line("ज़िला"), "िज़ला");
        assert_eq!(line("\u{93f}"), "\u{93f}");
        assert_eq!(line(" \u{93f}"), " \u{93f}");
    }
}

//! Whether a request says itself what goes in a form: "Fill in the booking form
//! for Anna Berg, two people on Friday at 7 pm." There is nothing to ask then.

use deskmage_core::firewall::normalize::label_key;

use crate::task::days;

/// So much it has to say. "Fill in the form for Ann" says whom it is about, and
/// not what goes in it.
pub const ENOUGH: usize = 2;

/// A number after one of these tells which form it is, or where in it.
const NUMBERED: &[&str] = &[
    "form", "page", "step", "section", "question", "part", "version", "tab",
];
/// What is called like a person after one of these is none: "the Boston Marathon".
const OF_A_THING: &[&str] = &[
    "the", "this", "that", "my", "your", "our", "a", "an", "at", "in",
];

/// The words of `said` in the form in which they are compared.
fn keys(said: &str) -> Vec<String> {
    said.split_whitespace().map(label_key).collect()
}

/// How many things `said` tells that can go in a form. An address or a phone
/// number is enough by itself. Of names it counts one, and a day with its month
/// and year is one thing, too.
pub fn facts(said: &str) -> usize {
    let words: Vec<&str> = said.split_whitespace().collect();
    let keys = keys(said);
    let key = |i: usize| keys.get(i).map_or("", |k| &**k);
    let ends = |i: usize, marks: &[char]| words[i].ends_with(marks);
    let is_name = |i: usize| {
        let word = words
            .get(i)
            .map_or("", |w| w.trim_start_matches(['(', '"', '“']));
        let (first, mut rest) = (word.chars().next(), word.chars().skip(1));
        let is_one = first.is_some_and(char::is_uppercase) && rest.any(char::is_lowercase);
        is_one && !days::names_a_day(key(i)) && !days::names_a_month(key(i))
    };
    let (mut all, mut named, mut counts) = (0, false, false);
    for (i, word) in words.iter().enumerate() {
        let before = if i > 0 { key(i - 1) } else { "" };
        let address = word.split_once('@');
        let digits = word.chars().filter(char::is_ascii_digit).count();
        let is_a_date = digits > 0 && !days::written(word).is_empty();
        if address.is_some_and(|(who, at)| !who.is_empty() && at.contains('.'))
            || digits >= 6 && !is_a_date
        {
            return ENOUGH;
        }
        let is_number = digits > 0 || days::counted(key(i)).is_some_and(|n| n > 1);
        let tells = is_number && !NUMBERED.contains(&before) || days::names_a_day(key(i));
        // "15 January 2027", "January 15, 2027", "7 pm"
        let is_a_year = word.len() == 4 && digits == 4;
        let goes_on = counts && (is_a_year || !ends(i - 1, &[',', ';', '.']));
        all += usize::from(tells && !goes_on);
        counts = tells || goes_on && days::names_a_month(key(i));
        let starts = i == 0 || ends(i - 1, &['.', '!', '?', ':']);
        let in_full = is_name(i) && is_name(i + 1) && !starts && !OF_A_THING.contains(&before);
        if !named && (in_full || is_name(i) && before == "for") {
            named = true;
            all += 1;
        }
    }
    all
}

/// Does `said` leave words to find, as in "ask them for a quote" or "with a note
/// that we come by train"? They are not in it as they go in the form.
pub fn has_to_be_written(said: &str) -> bool {
    const SAY: &[&str] = &["say", "ask", "tell", "write", "mention"];
    const SAYING: &[&str] = &["saying", "asking", "telling", "mentioning", "explaining"];
    const WHAT: &[&str] = &[
        "that", "them", "for", "about", "if", "whether", "how", "when",
    ];
    const TEXTS: &[&str] = &["message", "note", "comment", "remark", "letter"];
    let keys = keys(said);
    let key = |i: usize| keys.get(i).map_or("", |k| &**k);
    (0..keys.len()).any(|i| {
        let (before, this, next) = (key(i.wrapping_sub(1)), key(i), key(i + 1));
        let one = ["a", "an"].contains(&before) || ["a", "an"].contains(&key(i.wrapping_sub(2)));
        SAY.contains(&this) && ["that", "them"].contains(&next)
            || SAYING.contains(&this) && WHAT.contains(&next) && before != "without"
            || TEXTS.contains(&this) && one && ["that", "about"].contains(&next)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_can_say_what_goes_in_a_form() {
        for (enough, said) in [
            (
                true,
                "Could you fill in the booking form for Anna Berg, 2 people on 15 January 2027?",
            ),
            (
                true,
                "fill in the booking form for two people on Friday evening",
            ),
            (true, "fill in the form for ann, ann@example.com"),
            (
                true,
                "I'm Dana Whitfield, 555 0100 22. Fill in the contact form",
            ),
            (true, "fill in the claim form, it is about order 4711338"),
            (true, "complete the registration for Ravi Menon, 3 nights"),
            (true, "fill in the form for Dana, aged 41"),
            (true, "fill in the form for January 15, 2027, from 5 pm"),
            (false, "fill in this form"),
            (false, "Fill In The Contact Form And Save It"),
            (false, "fill in the booking form for Anna Berg"),
            (
                false,
                "You may fill in the booking form for Anna Berg today",
            ),
            (
                false,
                "Please complete the registration for the Boston Marathon on 19 April 2027",
            ),
            (false, "fill in the form for January 15, 2027"),
            (false, "fill in form 1040 for 2026"),
            (false, "fill in the claim form for 2027-01-15"),
            (false, "Fill in the form on page 2 and then stop"),
            (
                false,
                "fill in the application for a job at Northwind Traders",
            ),
            (false, "Fill in the timesheet form for Monday, and save it"),
            (false, "fill in the form with my details"),
        ] {
            assert_eq!(facts(said) >= ENOUGH, enough, "{said}: {}", facts(said));
        }
    }

    #[test]
    fn some_words_for_a_form_are_still_to_be_found() {
        for (is, said) in [
            (true, "fill out the contact form and ask them for a quote"),
            (
                true,
                "fill in the contact form, saying that I come by train",
            ),
            (
                true,
                "fill in the form with a message asking whether they have a room",
            ),
            (
                true,
                "fill in the form with a note that we need a high chair",
            ),
            (
                true,
                "fill in the form with a short message about the broken lamp",
            ),
            (false, "fill in the form and ask me before you send it"),
            (false, "fill in the form without asking if it is right"),
            (false, "fill in the form with my notes"),
            (false, "fill in the form from a letter from my bank"),
            (false, "fill in the form from the notes that I took"),
            (false, "fill in the form and say so when it is done"),
        ] {
            assert_eq!(has_to_be_written(said), is, "{said}");
        }
    }
}

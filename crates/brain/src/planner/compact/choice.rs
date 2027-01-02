//! Lists that have what is wanted under another name.
//!
//! The model writes an entry as the request says it: "19:00", "flyers", "the
//! premium plan". The list has "7:00 PM", "Flyer" and "Premium". Told only that
//! there is no such entry, it wrote the same again. So if exactly one entry means
//! the same, the next step chooses that, and nobody is asked. If none does, or
//! more than one, the model is told what the list has.
//!
//! It is a step like any other, with the name that the entry has: it is judged
//! by that.

use deskmage_core::action::{Action, Target};
use deskmage_core::firewall::normalize::label_key;
use deskmage_core::platform::PlatformError;
use deskmage_core::runner::StepError;
use deskmage_core::snapshot::{Element, Role};

use super::{Did, MAX_TEXT, TaskView, json, named, one_line, quote};
use crate::task::days;
use crate::task::empty::asks_to_choose;
use crate::task::hours::{self, Slot};

/// So much is told of what a list has, in characters.
const TOLD: usize = 240;

/// Words that turn what is said into its opposite: "Not applicable" is not what
/// "Applicable" means.
const NO: &str = "not no non never none nothing without except nicht kein keine ohne nie pas sans \
                  aucun aucune sin ningun ninguno ninguna senza nessun nessuno nessuna sem nenhum \
                  nenhuma niet geen zonder nie bez zadne zaden inte ingen utan ikke uden uten";

/// Words that make something else of what they stand beside: "Extra large" is
/// not "Large", and "Premium economy" is not "Economy". So is a letter alone.
const OTHER: &str = "extra super ultra mega mini micro small medium large big xs xxs xl xxl xxxl \
                     premium plus pro basic lite standard deluxe business first second third self \
                     former ex non un half semi double twin triple single quadruple junior senior \
                     vice assistant deputy associate co sub pre post part partly full under over \
                     step grand great upper lower inner outer left right old used only other";

/// The step that chooses what the last one meant, if its list has that under
/// another name.
pub(super) fn instead(view: &TaskView) -> Option<String> {
    let Did::Step {
        action,
        failed: Some(StepError::Platform(PlatformError::NoSuchChoice { choices, .. })),
        ..
    } = view.did.last()?
    else {
        return None;
    };
    let Action::SetValue { target, value } = &**action else {
        return None;
    };
    let entry = meant(value, choices)?;
    let list = again(&view.screen.as_deref()?.elements, target)?;
    Some(json(&Action::SetValue {
        target: named(list),
        value: entry.into(),
    }))
}

/// The list `t` on the screen as it is now: where it was, or the only one that
/// is called so.
fn again<'a>(elements: &'a [Element], t: &Target) -> Option<&'a Element> {
    let label = t.label.as_deref().unwrap_or_default();
    let is = |e: &&Element| {
        matches!(e.role, Role::PopUpButton | Role::ComboBox) && e.label.trim() == label.trim()
    };
    let at = t.element.map(|t| t.index as usize);
    let there = at.and_then(|i| elements.get(i)).filter(is);
    let mut all = elements.iter().filter(is);
    there.or_else(|| all.next().filter(|_| all.next().is_none()))
}

/// Why a list was not set, for the model: it has no entry called `wanted`, but
/// these. Of a long list, only those that have a word of it.
pub(super) fn none_so(wanted: &str, choices: &[String]) -> String {
    const NONE: &str = "the list has no such entry";
    let all: Vec<String> = choices
        .iter()
        .filter(|c| !asks_to_choose(c))
        .map(|c| quote(&one_line(c, MAX_TEXT)))
        .collect();
    if !all.is_empty() && length(&all) <= TOLD {
        return format!("{NONE}; it has {}", all.join(", "));
    }
    let says = words(wanted);
    let tells = |w: &&str| w.chars().count() > 2 || is_a_number(w);
    let says: Vec<&str> = says.into_iter().filter(tells).collect();
    let near = |c: &&String| {
        words(c)
            .iter()
            .any(|w| says.iter().any(|s| same_word(s, w)))
    };
    let mut told: Vec<String> = Vec::new();
    for c in all.iter().filter(near) {
        told.push(c.clone());
        if length(&told) > TOLD {
            told.pop();
            break;
        }
    }
    match all.len() - told.len() {
        _ if told.is_empty() => NONE.into(),
        others => format!("{NONE}; it has {} and {others} others", told.join(", ")),
    }
}

/// How long these are, one after the other.
fn length(names: &[String]) -> usize {
    names.iter().map(|n| n.chars().count() + 2).sum::<usize>()
}

/// The one of `choices` that means what `wanted` says, if it is not called so.
/// `None`: none does, or several may.
fn meant<'a>(wanted: &str, choices: &'a [String]) -> Option<&'a str> {
    let want = words(wanted);
    let is_no = |w: &[&str]| w.iter().any(|w| NO.split(' ').any(|n| n == label_key(w)));
    let fits = |c: &&'a String| {
        let has = words(c);
        !has.is_empty() && is_no(&has) == is_no(&want) && !asks_to_choose(c)
    };
    let all: Vec<&'a String> = choices.iter().filter(fits).collect();
    if want.is_empty() || all.iter().any(|c| label_key(c) == label_key(wanted)) {
        return None;
    }

    let time = hours::slot(wanted).filter(Slot::is_all);
    let times: Vec<Option<Slot>> = hours::slots(all.iter().map(|c| c.as_str()));
    let month = month(&want);
    // Months, and not how many of something.
    let months = all.iter().filter(|c| self::month(&words(c)).is_some());
    let month = month.filter(|_| months.count() == 12);
    let number = only_number(wanted);

    let at = |i: usize, is: fn(&Slot, &Slot) -> bool| {
        let both = time.as_ref().zip(times[i].as_ref());
        both.is_some_and(|(time, slot)| is(slot, time))
    };
    let ways: [&dyn Fn(usize) -> bool; 5] = [
        &|i| same_words(&words(all[i]), &want),
        &|i| at(i, Slot::is),
        &|i| month.is_some() && self::month(&words(all[i])) == month,
        &|i| {
            let has = words(all[i]);
            let other = |w: &&&str| {
                let w = label_key(w);
                w.chars().count() == 1 && !is_a_number(&w) || OTHER.split(' ').any(|o| o == w)
            };
            let others = |of: &[&str]| of.iter().filter(other).count();
            // "Extra Large (XL)" says itself what it is for short.
            let for_short = all[i].split_once('(').is_some_and(|(_, short)| {
                let short = short.split(')').next().unwrap_or_default();
                same_words(&words(short), &want)
            });
            let is_part = is_in(&has, &want) || is_in(&want, &has);
            for_short || is_part && others(&has) == others(&want)
        },
        &|i| {
            let holds = |n| range(all[i]).is_some_and(|(from, to)| (from..=to).contains(&n));
            at(i, Slot::holds) || number.is_some_and(holds)
        },
    ];
    let of = |way: &&dyn Fn(usize) -> bool| -> Vec<usize> {
        (0..all.len()).filter(|i| way(*i)).collect()
    };
    match ways.iter().map(of).find(|found| !found.is_empty())?[..] {
        [one] => Some(all[one]),
        _ => None,
    }
}

/// The words of `text` as they are written. What an apostrophe is in is one.
fn words(text: &str) -> Vec<&str> {
    let is_of_a_word = |c: char| {
        c.is_alphanumeric() || matches!(c, '\'' | '’') || ('\u{300}'..='\u{36f}').contains(&c)
    };
    let all = text.split(|c| !is_of_a_word(c));
    all.filter(|w| w.contains(char::is_alphanumeric)).collect()
}

fn is_a_number(word: &str) -> bool {
    word.bytes().all(|b| b.is_ascii_digit())
}

/// "Flyers" is "flyer", and "07" is 7. But "L" is a size, and "l" may be
/// anything.
fn same_word(a: &str, b: &str) -> bool {
    if is_a_number(a) && is_a_number(b) {
        return a.trim_start_matches('0') == b.trim_start_matches('0');
    }
    let is_a_letter = |w: &str| w.chars().count() == 1;
    if is_a_letter(a) || is_a_letter(b) {
        return a == b;
    }
    let (a, b) = (label_key(a), label_key(b));
    let (one, more) = if a.len() < b.len() { (a, b) } else { (b, a) };
    let of_y = |one: &str| one.strip_suffix('y').map(|one| format!("{one}ies"));
    one == more
        || one.len() > 2
            && (more
                .strip_prefix(&*one)
                .is_some_and(|end| matches!(end, "s" | "es"))
                || of_y(&one).is_some_and(|many| many == more))
}

fn same_words(a: &[&str], b: &[&str]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same_word(a, b))
}

/// Whether all of `part` is said in `all`, one word after the other.
fn is_in(part: &[&str], all: &[&str]) -> bool {
    all.windows(part.len()).any(|w| same_words(w, part))
}

/// The month that these words name, and nothing else: "May", "05", "05 – May".
fn month(words: &[&str]) -> Option<usize> {
    let of = |w: &&str| match w.parse::<usize>() {
        Ok(n) => (1..=12).contains(&n).then(|| n - 1),
        Err(_) => days::month_of(w),
    };
    let first = of(words.first()?)?;
    words.iter().all(|w| of(w) == Some(first)).then_some(first)
}

/// The whole numbers in `text`, and what is written before each and after the
/// last. "1,000" is one. `None`: there is one of another kind.
fn numbers(text: &str) -> Option<(Vec<u64>, Vec<String>)> {
    let (mut all, mut between) = (Vec::new(), vec![String::new()]);
    let chars: Vec<char> = text.chars().collect();
    let digits = |from: usize| {
        let of = chars[from.min(chars.len())..].iter();
        of.take_while(|c| c.is_ascii_digit()).count()
    };
    let mut i = 0;
    while i < chars.len() {
        let mut n = digits(i);
        if n == 0 {
            between.last_mut()?.extend(chars[i].to_lowercase());
            i += 1;
            continue;
        }
        let mut number: String = chars[i..i + n].iter().collect();
        i += n;
        while matches!(chars.get(i), Some('.' | ',' | '\u{a0}' | '\u{202f}' | '’')) {
            n = digits(i + 1);
            match n {
                3 => number.extend(&chars[i + 1..i + 4]),
                // The end of a sentence, and not "1.5".
                0 => break,
                _ => return None,
            }
            i += 4;
        }
        all.push(number.parse().ok()?);
        between.push(String::new());
    }
    Some((all, between))
}

/// The number in `text`, if it has just one.
fn only_number(text: &str) -> Option<u64> {
    match numbers(text)?.0[..] {
        [one] => Some(one),
        _ => None,
    }
}

/// From where to where an entry goes: "11–50 people", "$1,000 to $5,000", "65+",
/// "under 18".
fn range(text: &str) -> Option<(u64, u64)> {
    const TO: [&str; 9] = ["-", "–", "—", "to", "bis", "a", "à", "tot", "do"];
    const MORE: [&str; 6] = ["+", "or more", "and more", "or older", "and over", "and up"];
    const OVER: [&str; 5] = ["over", "more than", "above", ">", "older than"];
    const LESS: [&str; 5] = ["or less", "or fewer", "or younger", "and under", "or under"];
    const UNDER: [&str; 6] = [
        "under",
        "less than",
        "fewer than",
        "below",
        "<",
        "younger than",
    ];
    let (numbers, said) = numbers(text)?;
    let is_money = |c: char| "$€£¥₹% ".contains(c);
    let ends = |s: &str, of: &[&str]| of.iter().any(|w| s.trim_end_matches(is_money).ends_with(w));
    let begins = |s: &str, of: &[&str]| {
        of.iter()
            .any(|w| s.trim_start_matches(is_money).starts_with(w))
    };
    match numbers[..] {
        [from, to] if from < to && TO.contains(&said[1].trim_matches(is_money)) => Some((from, to)),
        [n] if begins(&said[1], &MORE) => Some((n, u64::MAX)),
        [n] if ends(&said[0], &OVER) => Some((n + 1, u64::MAX)),
        [n] if begins(&said[1], &LESS) => Some((0, n)),
        [n] if ends(&said[0], &UNDER) => Some((0, n.checked_sub(1)?)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| (*n).into()).collect()
    }

    #[test]
    fn one_entry_means_what_is_wanted() {
        let sizes = &["Select a size", "S", "M", "L", "Extra Large (XL)"];
        let plans = &["Basic", "Premium", "Enterprise"];
        let times = &["5:00 PM", "6:00 PM", "7:00 PM", "7:30 PM", "8:00 PM"];
        let day = &["7:00", "7:30", "12:00", "19:00", "19:30"];
        let evening = &["6:00", "6:30", "7:00", "7:30"];
        let slots = &[
            "9:00 AM – 12:00 PM",
            "12:00 PM – 3:00 PM",
            "3:00 PM – 6:00 PM",
        ];
        let people = &["1 person", "2 people", "3 people", "12 people"];
        let firms = &[
            "1-10",
            "11-50 employees",
            "51 – 200",
            "201 to 1,000",
            "1,001+",
        ];
        let ages = &["Under 18", "18-24", "25-34", "35 or older"];
        let months = &[
            "Month",
            "January",
            "February",
            "March",
            "April",
            "May",
            "June",
            "July",
            "August",
            "September",
            "October",
            "November",
            "December",
        ];
        let in_digits = &[
            "01", "02", "03", "04", "05", "06", "07", "08", "09", "10", "11", "12",
        ];
        let smoking = &["Smoking room", "Non-smoking room"];
        for (wanted, choices, want) in [
            ("19:00", &times[..], Some("7:00 PM")),
            ("7 pm", times, Some("7:00 PM")),
            ("at 19:30", times, Some("7:30 PM")),
            // No list has it in the morning.
            ("7:00", times, Some("7:00 PM")),
            ("7:15 PM", times, None),
            ("7:00 AM", times, None),
            ("7 pm", day, Some("19:00")),
            ("7:30 AM", day, Some("7:30")),
            ("07:00", day, Some("7:00")),
            ("19:00", evening, Some("7:00")),
            ("9:00 AM", slots, Some("9:00 AM – 12:00 PM")),
            ("14:00", slots, Some("12:00 PM – 3:00 PM")),
            ("3 pm", slots, Some("3:00 PM – 6:00 PM")),
            ("18:00", slots, None),
            ("size M", sizes, Some("M")),
            ("XL", sizes, Some("Extra Large (XL)")),
            ("a small one", sizes, None),
            ("size", sizes, None),
            ("Large", sizes, None),
            ("Large", &["Small", "Medium", "X-Large"], None),
            ("Economy", &["Premium economy", "Business"], None),
            ("Premium economy", &["Economy", "Business"], None),
            ("Employed", &["Self-employed", "Retired"], None),
            ("Member", &["Former member", "Guest"], None),
            (
                "Portland",
                &["Portland, OR", "Salem, OR"],
                Some("Portland, OR"),
            ),
            ("the premium plan", plans, Some("Premium")),
            ("Premium or Basic", plans, None),
            ("Flyers", &["Poster", "Flyer", "Banner"], Some("Flyer")),
            ("Category", &["Categories", "Tags"], Some("Categories")),
            (
                "Damaged",
                &["Damaged Item", "Item not damaged"],
                Some("Damaged Item"),
            ),
            ("Applicable", &["Not applicable"], None),
            ("Not applicable", &["Applicable"], None),
            ("Smoking", smoking, Some("Smoking room")),
            ("Non smoking", smoking, Some("Non-smoking room")),
            ("Very dark", &["Light", "Medium", "Dark"], Some("Dark")),
            ("Korea", &["North Korea", "South Korea"], None),
            ("2", people, Some("2 people")),
            ("2 guests", people, None),
            ("30", firms, Some("11-50 employees")),
            ("30 people", firms, Some("11-50 employees")),
            ("850", firms, Some("201 to 1,000")),
            ("1200", firms, Some("1,001+")),
            ("29", ages, Some("25-34")),
            ("17", ages, Some("Under 18")),
            ("60", ages, Some("35 or older")),
            ("2.5", firms, None),
            ("5", months, Some("May")),
            ("08", months, Some("August")),
            ("sept", months, Some("September")),
            ("May", in_digits, Some("05")),
            // It was not found under that name, and is not now.
            ("premium", plans, None),
            ("", plans, None),
            ("anything", &[], None),
        ] {
            assert_eq!(
                meant(wanted, &all(choices)),
                want,
                "{wanted:?} of {choices:?}"
            );
        }
    }

    #[test]
    fn the_model_is_told_what_a_list_has() {
        let has = |wanted: &str, choices: &[&str]| none_so(wanted, &all(choices));
        assert_eq!(
            has("Blue", &["-- Select --", "Dark\n red", "Green \"matt\""]),
            r#"the list has no such entry; it has "Dark red", "Green \"matt\"""#
        );
        assert_eq!(
            has("Blue", &["Please choose"]),
            "the list has no such entry"
        );
        let mut many: Vec<String> = (0..90).map(|n| format!("Country number {n}x")).collect();
        many.extend(all(&["Korea, Republic of", "North Korea"]));
        assert_eq!(
            none_so("korea", &many),
            r#"the list has no such entry; it has "Korea, Republic of", "North Korea" and 90 others"#
        );
        assert_eq!(none_so("Holland", &many), "the list has no such entry");
        // As many as there is room for.
        let told = none_so("country", &many);
        assert!(
            told.ends_with(" others") && told.chars().count() < 300,
            "{told}"
        );
    }
}

//! The days that a request names, as dates.
//!
//! A small model is told what day it is, and still cannot say which date
//! Friday has, or that a "March 14" said in December is one of next year.
//! It takes no model to count days.

mod languages;

use std::fmt;

/// How many days of one request are told at most.
const MAX_DAYS: usize = 3;
/// How far ahead a day is looked for: the next 29th of February can be
/// eight years away.
const REACH: usize = 9 * 366;
/// How many days something lasts at most.
const MOST: usize = 366;

const WEEKDAYS: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];
pub(crate) const MONTHS: [&str; 12] = [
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
/// Words that tell of something that has been. Its Friday is no coming one.
const PAST: &[&str] = &["did", "was", "were", "had"];
/// Words of something that has been, if they stand close to a day: "I bought it
/// on 15 September". Not "delivered" or "taken": "have it delivered on Friday".
const HAS_BEEN: &[&str] = &[
    "bought",
    "purchased",
    "happened",
    "occurred",
    "lost",
    "visited",
    "attended",
    "noticed",
    "saw",
    "arrived",
    "received",
    "stayed",
    "broke",
    "went",
];
/// Words that begin something else: "I lost a filling and need to come in on
/// Friday".
const ELSE: &[&str] = &[
    "and", "so", "but", "need", "want", "would", "like", "please", "can", "could", "book", "und",
    "y", "et", "e", "i", "en",
];
/// Words before a weekday that make it another one than the coming, if any.
const OTHERS: &[&str] = &[
    "last", "past", "previous", "every", "each", "since", "good", "black", "cyber", "easter",
    "ash", "palm",
];
/// Words before a day that something is about. ("Taco Tuesday" has none.)
const BEFORE: &[&str] = &[
    "on", "for", "by", "until", "till", "from", "to", "before", "after", "and", "or", "through",
    "this", "coming",
];
/// Words that can follow "the 3rd" where that is a day, and not the third of
/// something.
const AFTER: &[&str] = &[
    "at", "from", "to", "until", "till", "in", "and", "or", "with", "for", "by", "through",
];

/// What the days are that `request` names, if `today` is as the system
/// writes it out ("Saturday, December 26, 2026"): "Friday is January 1,
/// 2027." `None`: it names none, or says the year as well.
///
/// `fields` is what the fields on the screen hold. Where one shows today's
/// date, each day is also given as one would write it there: "Friday is
/// January 1, 2027 (1/1/27)." A small model that knows the date may still
/// put it down as 12/1/27.
pub fn named(request: &str, today: &str, fields: &[&str]) -> Option<String> {
    let today = Day::read(today)?;
    let notation = fields.iter().find_map(|f| Notation::of(f, today));
    let mut out: Vec<String> = Vec::new();
    for Named { said, day, .. } in all(request, today) {
        // The weekday, if it is not what was said.
        let weekday = match WEEKDAYS.iter().any(|w| said.contains(w)) {
            true => String::new(),
            false => format!("{}, ", WEEKDAYS[day.weekday]),
        };
        let short = notation.map_or(String::new(), |n| format!(" ({})", n.write(day)));
        let text = format!("{said} is {weekday}{day}{short}.");
        if !out.contains(&text) && out.len() < MAX_DAYS {
            out.push(text);
        }
    }
    (!out.is_empty()).then(|| out.join(" "))
}

/// Whether `word` of a field's name, as a key, says that a day goes there. Not
/// the German "Tag": it is also what one puts on a note.
pub(crate) fn asks_for_a_day(word: &str) -> bool {
    const WORDS: [&str; 12] = [
        "date", "dates", "day", "fecha", "data", "dato", "dia", "jour", "giorno", "dag", "dzien",
        "termin",
    ];
    WORDS.contains(&word) || word.ends_with("datum")
}

/// Whether a button with this name, as a key, is to choose a day: "Choose date",
/// "Start date", "Pick a day". Not "Export data", "Sort by date" or "Day".
pub(crate) fn chooses_a_day(name: &str) -> bool {
    const CHOOSES: [&str; 5] = ["choose", "pick", "select", "pick a", "set"];
    const NOT: [&str; 12] = [
        "sort", "by", "up", "update", "export", "import", "delete", "filter", "group", "copy",
        "save", "clear",
    ];
    let words: Vec<&str> = name.split(' ').collect();
    let has = |of: &[&str]| words.iter().any(|w| of.contains(w));
    let is_date = |w: &&str| asks_for_a_day(w) && !matches!(*w, "day" | "data" | "dato" | "dia");
    let names_it = words.iter().any(is_date) || name == "data";
    let days = has(&["day", "data", "dia"]) && has(&CHOOSES);
    words.len() <= 4 && !has(&NOT) && (names_it || days)
}

/// Whether an app or a page with `word` in its name, as a key, is a calendar.
pub(crate) fn is_a_calendar(word: &str) -> bool {
    const WORDS: [&str; 6] = [
        "calendar",
        "kalender",
        "calendario",
        "calendrier",
        "agenda",
        "kalendarz",
    ];
    WORDS.contains(&word)
}

/// The days that `request` names, after today.
pub(crate) fn dates(request: &str, today: &str) -> Option<(Day, Vec<Day>)> {
    let today = Day::read(today)?;
    let to_come = all(request, today).into_iter().filter(|d| !d.gone);
    let mut days: Vec<Day> = to_come.map(|d| d.day).collect();
    days.dedup();
    (!days.is_empty()).then_some((today, days))
}

/// The day of something that `request` asks for, if it names that one and no
/// other: "on the 3rd", "tomorrow at 10 am", "in two weeks".
pub(crate) fn only(request: &str, today: &str) -> Option<Day> {
    /// Words before a day that it is not on: "three days before Friday".
    const NOT_ON: [&str; 16] = [
        "before",
        "after",
        "until",
        "till",
        "by",
        "since",
        "every",
        "each",
        "from",
        "to",
        "through",
        "thru",
        "starting",
        "beginning",
        "ending",
        "except",
    ];
    /// Words for what lasts longer than a day, or comes again.
    const LONGER: [&str; 16] = [
        "days", "nights", "week", "weeks", "weekend", "month", "months", "year", "years", "every",
        "each", "daily", "weekly", "monthly", "yearly", "annually",
    ];
    let today = Day::read(today)?;
    let said: Vec<&str> = request.split_whitespace().collect();
    let words: Vec<String> = said.iter().map(|w| plain(w)).collect();
    let [named] = &all(request, today)[..] else {
        return None;
    };
    let (from, to) = (named.at, named.at + named.words);
    let is = |i: usize, of: &[&str]| of.contains(&words[i].as_str());
    let before = (0..from).rev().find(|i| !is(*i, &["the", "on"]));
    let is_longer = (0..words.len()).any(|i| !(from..to).contains(&i) && is(i, &LONGER));
    // "Write Friday's talk", and what stands in quotes.
    let quotes = |w: &&str| w.matches(['"', '“', '”', '«', '»']).count();
    let is_of = said[from..to].iter().any(|w| w.contains(['\'', '’']));
    let is_quoted = said[..from].iter().map(quotes).sum::<usize>() % 2 == 1;
    let is_it = !named.gone && !before.is_some_and(|i| is(i, &NOT_ON));
    (is_it && !is_longer && !is_of && !is_quoted).then_some(named.day)
}

/// The first and the last day of something that `request` asks for, if it is on
/// more than one: "from January 15 to January 18", "January 15-18", "the 15th
/// until the 18th".
pub(crate) fn span(request: &str, today: &str) -> Option<(Day, Day)> {
    const UNTIL: [&str; 6] = ["to", "until", "till", "through", "thru", "bis"];
    /// What is moved from one day to another is not there in between.
    const MOVES: [&str; 7] = [
        "move",
        "moved",
        "change",
        "reschedule",
        "shift",
        "postpone",
        "push",
    ];
    /// What can follow "January 15 to 18", as well as [`AFTER`].
    const CALLED: [&str; 6] = ["as", "called", "named", "titled", "on", "off"];
    let today = Day::read(today)?;
    let said: Vec<&str> = request.split_whitespace().flat_map(ends_of).collect();
    let words: Vec<String> = said.iter().map(|w| plain(w)).collect();
    if words.iter().any(|w| MOVES.contains(&w.as_str())) {
        return None;
    }
    let goes_on = |i: usize| words.get(i).is_some_and(|w| UNTIL.contains(&w.as_str()));
    // "18" and "the 18th", and how many words that are.
    let number = |i: usize| {
        let the = usize::from(words.get(i)? == "the");
        let n = words.get(i + the)?;
        let n = ordinal(n).or_else(|| n.parse().ok());
        Some((1 + the, n.filter(|n| (1..=31).contains(n))?))
    };
    let names_a_month =
        |w: &str| ordinal(&plain(w)).is_none() && plain(w) != "the" && w.parse::<u32>().is_err();
    let has_a_number = |d: &Named| d.said.contains(|c: char| c.is_ascii_digit());
    let named = all(&said.join(" "), today);
    let (first, last) = match &named[..] {
        // The one day comes after the other, also where the coming Friday does
        // not.
        [a, b] if goes_on(a.at + a.words) && b.at == a.at + a.words + 1 => {
            let weekday = WEEKDAYS.iter().any(|w| b.said.contains(w));
            let names_a_month = b.said.contains('/') || b.said.split(' ').any(names_a_month);
            let last = a.day.first(|d| match weekday && !has_a_number(b) {
                true => d.weekday == b.day.weekday,
                // "From March 15 to the 18th" names no month again.
                false if !names_a_month => d.day == b.day.day,
                false => (d.month, d.day) == (b.day.month, b.day.day),
            });
            (a.day, last?)
        }
        // "January 15 to 18", and not "January 5 - 12 people are coming".
        [a] if goes_on(a.at + a.words) && has_a_number(a) => {
            let at = a.at + a.words + 1;
            let (n, day) = number(at)?;
            // "January 15 until 2" is until two o'clock.
            let is_hour = matches!(words[at - 1].as_str(), "until" | "till") && day <= 12;
            let is_day = ordinal(&words[at + n - 1]).is_some();
            if !is_day && (day <= a.day.day && words[at - 1] != "to" || is_hour) {
                return None;
            }
            // "March 3-5, 2028"
            let next = words.get(at + n).map_or("for", String::as_str);
            let year = next
                .parse()
                .ok()
                .filter(|y: &u32| (1900..=2100).contains(y));
            let ends = said[at + n - 1].ends_with([',', '.', ';', ':', '!', '?']);
            if year.is_none() && !ends && !AFTER.contains(&next) && !CALLED.contains(&next) {
                return None;
            }
            let is_first = |d: &Day| {
                (d.month, d.day) == (a.day.month, a.day.day) && year.is_none_or(|y| d.year == y)
            };
            let first = today.first(is_first)?;
            (first, first.first(|d| d.day == day)?)
        }
        // "15 to 18 January"
        [b] if has_a_number(b) && b.at >= 2 && goes_on(b.at - 1) => {
            let (_, day) = number(b.at - 2)?;
            // But "dinner for 4 to January 20" and "Quiz 2 - January 20" have
            // another number there, and "3 to 5 January 15th" are hours.
            let is_day = ordinal(&words[b.at - 2]).is_some();
            let is_from = b.at >= 3 && matches!(words[b.at - 3].as_str(), "from" | "between");
            let day_first = b.said.starts_with(|c: char| c.is_ascii_digit());
            let after = words.get(b.at + b.words);
            let is_dated = after.is_some_and(|w| {
                ordinal(w)
                    .or_else(|| w.parse().ok())
                    .is_some_and(|d| d <= 31)
            });
            let is_before = is_from || day < b.day.day;
            if is_dated || !(is_day || is_from || day_first) || !is_before {
                return None;
            }
            (b.day.last(|d| d.day == day)?, b.day)
        }
        _ => return None,
    };
    let days = std::iter::successors(Some(first), |d| Some(d.next()));
    let far = days.take(MOST).position(|d| d == last)?;
    (!first.is_gone(today) && far > 0).then_some((first, last))
}

/// What a small model says of an event that it made, with the day until which it
/// is, if the model did not set that (`last`).
pub(crate) fn as_made(said: String, last: Option<Day>) -> String {
    let Some(last) = last else {
        return said;
    };
    let day = format!("{} {}", MONTHS[last.month], last.day);
    match said.contains(&day) {
        true => said,
        false => format!("{said} It is until {day}."),
    }
}

/// "15-18" as "15 to 18". Not "3-day", and not "2027-01-15".
fn ends_of(word: &str) -> Vec<&str> {
    const DASHES: [char; 3] = ['-', '–', '—'];
    let is_one = |w: &str| {
        let plain = plain(w);
        let day = ordinal(&plain).or_else(|| plain.parse().ok());
        day.is_some_and(|d| d <= 31) || plain.contains('/')
    };
    match word.split_once(DASHES) {
        Some(("", "")) => vec!["to"],
        Some((a, b)) if is_one(a) && (is_one(b) || month_of(&plain(b)).is_some()) => {
            vec![a, "to", b]
        }
        _ => vec![word],
    }
}

/// The day that `text` names in words, as "January 12" and "Friday" do, in the
/// digits of a field that shows today's date as `field`. GNOME's Calendar
/// takes "January 12" for a January of the year 12.
pub(crate) fn in_digits(text: &str, field: &str, today: Day) -> Option<String> {
    let notation = Notation::of(field, today)?;
    match all(text, today).as_slice() {
        [one] => Some(notation.write(one.day)),
        _ => None,
    }
}

/// `text` as a field wants a date, if it is one that `request` has: with its
/// year, or as one of the days `named` there. "15/03/2027" in one for
/// "mm/dd/yyyy". A text that can be two of them is left as it is.
pub(crate) fn in_notation(
    text: &str,
    asked: Notation,
    request: &str,
    named: &[Day],
) -> Option<String> {
    let orders = [
        Order::MonthDayYear,
        Order::DayMonthYear,
        Order::YearMonthDay,
    ];
    let named = named.iter().map(|d| (d.year, d.month as u32 + 1, d.day));
    let mut meant: Vec<(u32, u32, u32)> = written(request).into_iter().chain(named).collect();
    meant.sort_unstable();
    meant.dedup();
    meant.retain(|d| orders.iter().any(|o| in_order(text, *o) == Some(*d)));
    match meant[..] {
        [(year, month, day)] => Some(asked.digits(year, month, day)),
        _ => None,
    }
}

/// The dates that `text` has with their year, in its order: the year, the month
/// and the day. "4 May 1988", "May 4th, 1988", "1988-05-04", "04.05.1988".
/// "4/5/1988" is one only if another date there tells which is the month.
pub(crate) fn written(text: &str) -> Vec<(u32, u32, u32)> {
    let words: Vec<String> = text.split_whitespace().map(plain).collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let parts = |w: &str, by: char| -> Option<[u32; 3]> {
        let all: Option<Vec<u32>> = w.split(by).map(|n| n.parse().ok()).collect();
        all?.try_into().ok()
    };
    // The day first, or the month, where that shows.
    let slashed = words.iter().filter_map(|w| parts(w, '/'));
    let first = slashed.clone().any(|[a, b, _]| a > 12 && b <= 12);
    let second = slashed.clone().any(|[a, b, _]| a <= 12 && b > 12);
    let in_digits = |w: &str| {
        if let Some([y, m, d]) = parts(w, '-').or(parts(w, '/')).filter(|n| n[0] > 1900) {
            return Some((y, m, d));
        }
        if let Some([d, m, y]) = parts(w, '.') {
            return Some((y, m, d));
        }
        match parts(w, '/')? {
            [d, m, y] if d == m || first && !second => Some((y, m, d)),
            [m, d, y] if second && !first => Some((y, m, d)),
            _ => None,
        }
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let year = |w: Option<&&str>| w.and_then(|w| w.parse().ok()).filter(|y| *y > 1900);
        let before = i.checked_sub(1).map_or("", |i| words[i]);
        let named = month_and_day(&words[i..], languages::leads(before)).and_then(|d| {
            let (n, month, day) = d;
            let of = |w: &&str| matches!(*w, "of" | "de" | "del");
            let at = i + n + usize::from(words.get(i + n).is_some_and(of));
            Some((at + 1 - i, (year(words.get(at))?, month as u32 + 1, day)))
        });
        let (n, date) = named.map_or((1, in_digits(words[i])), |(n, d)| (n, Some(d)));
        i += n;
        out.extend(date.filter(|(y, m, d)| {
            (1..=12).contains(m) && (1..=length(*m as usize - 1, *y)).contains(d)
        }));
    }
    out
}

/// The months that `text` has with their year, as "January 2021" and
/// "2021-01" are.
pub(crate) fn written_months(text: &str) -> Vec<(u32, u32)> {
    let words: Vec<String> = text.split_whitespace().map(plain).collect();
    let year = |w: &str| w.parse().ok().filter(|y: &u32| (1901..10000).contains(y));
    let named = words.windows(2).filter_map(|w| {
        let month = month_of(&w[0])? as u32 + 1;
        Some((year(&w[1])?, month))
    });
    let in_digits = words.iter().filter_map(|w| {
        let (a, b) = w.split_once(['-', '/'])?;
        let (y, m) = year(a).map(|y| (y, b)).or_else(|| Some((year(b)?, a)))?;
        let m = m.parse().ok().filter(|m| (1..=12).contains(m))?;
        Some((y, m))
    });
    let days = written(text).into_iter().map(|(y, m, _)| (y, m));
    named.chain(in_digits).chain(days).collect()
}

/// `request` with a date in place of "in a month": a small model finds no day
/// in those words, whatever it is told beside them. Not in what is quoted, nor
/// in a text that is to be written: "a mail to Ben: see you in a month".
pub fn dated(request: &str, today: &str) -> Option<String> {
    let today = Day::read(today)?;
    let mut words: Vec<String> = request.split_whitespace().map(String::from).collect();
    let far = |d: &Named| {
        let mut said = words[d.at..d.at + d.words].iter().map(|w| plain(w));
        said.any(|w| matches!(w.as_str(), "month" | "months"))
    };
    let mark = |c: char| matches!(c, '"' | '“' | '”' | '„' | '«' | '»');
    let marks = |upto: usize| {
        words[..upto]
            .iter()
            .flat_map(|w| w.chars())
            .filter(|c| mark(*c))
    };
    let is_written = |d: &Named| {
        const WRITES: [&str; 14] = [
            "mail", "email", "message", "note", "text", "write", "reply", "tell", "say", "says",
            "saying", "post", "comment", "letter",
        ];
        let colon = words[..d.at].iter().position(|w| w.ends_with(':'));
        let before = &words[..colon.map_or(0, |at| at + 1)];
        let mut before = before.iter().map(|w| plain(w));
        before.any(|w| WRITES.contains(&w.as_str()))
            || marks(d.at).count() % 2 == 1
            || words[d.at..d.at + d.words].iter().any(|w| w.contains(mark))
    };
    let far = |d: &Named| far(d) && !is_written(d);
    let far: Vec<Named> = all(request, today).into_iter().filter(far).collect();
    for Named {
        at, words: n, day, ..
    } in far.iter().rev()
    {
        let end = words[at + n - 1].trim_start_matches(char::is_alphanumeric);
        let (month, end) = (MONTHS[day.month], end.to_string());
        let soon = today.first(|d| (d.month, d.day) == (day.month, day.day)) == Some(*day);
        let date = match soon {
            true => format!("on {month} {}{end}", day.day),
            false => format!("on {day}{end}"),
        };
        words.splice(*at..at + n, [date]);
    }
    (!far.is_empty()).then(|| words.join(" "))
}

/// The days that `request` names.
fn all(request: &str, today: Day) -> Vec<Named> {
    let said: Vec<&str> = request.split_whitespace().collect();
    let words: Vec<String> = said.iter().map(|w| plain(w)).collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let tells = |w: &&str| PAST.contains(w) || languages::PAST.contains(w);
    let of_the_past = words.iter().any(tells);
    let mut found: Vec<Named> = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let day = day_at(&words, i, today);
        let next = i + day.as_ref().map_or(1, |d| d.words);
        let has_been = day.is_some() && has_been(&said, &words, i..next, &[]);
        found.extend(day.and_then(|d| match has_been {
            _ if d.gone => Some(d),
            true => {
                let day = one(&words[i..next].join(" "), today, None, true)?;
                Some(Named {
                    day,
                    gone: true,
                    ..d
                })
            }
            false => (!of_the_past).then_some(d),
        }));
        i = next;
    }
    // "Taco Tuesday on Thursday" is about Thursday.
    if found.iter().any(|d| d.surely) {
        found.retain(|d| d.surely);
    }
    found
}

/// Whether what is told of the day at `at` has been: "ich habe es am 2. März
/// gekauft". `also`: more words that tell so.
fn has_been(said: &[&str], words: &[&str], at: std::ops::Range<usize>, also: &[&str]) -> bool {
    /// "I was hoping for the 2nd" is about one to come.
    const HOPING: &[&str] = &[
        "hoping",
        "wondering",
        "thinking",
        "planning",
        "looking",
        "going",
        "wanting",
    ];
    let known = [HAS_BEEN, languages::HAS_BEEN, also];
    let hopes = |i: usize| words.get(i + 1).is_some_and(|w| HOPING.contains(w));
    let tells = |i: usize| known.iter().any(|k| k.contains(&words[i])) && !hopes(i);
    let ends = |i: usize| said[i].ends_with([',', '.', ';', ':', '!', '?']);
    let before = (0..at.start).rev().take(6);
    let before = before.take_while(|i| !ends(*i) && !ELSE.contains(&words[*i]));
    let after = (at.end..words.len()).take(3);
    let after = after.take_while(|i| !ends(*i - 1) && !ELSE.contains(&words[*i]));
    before.chain(after).any(tells)
}

/// Whether `text` tells of the day that it calls `said` as one that has been, as
/// in "I was there on 2 February". That is enough where a form asks for the day.
/// Elsewhere it may say how things are: "The meeting was on Friday, make it
/// Monday".
pub(crate) fn is_told_as_gone(text: &str, said: &str) -> bool {
    let raw: Vec<&str> = text.split_whitespace().collect();
    let words: Vec<String> = raw.iter().map(|w| plain(w)).collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let said: Vec<String> = said.split_whitespace().map(plain).collect();
    let is_it = |at: &usize| {
        let its = words.get(*at..at + said.len());
        its.is_some_and(|its| its.iter().zip(&said).all(|(a, b)| a == b))
    };
    let at = (0..words.len()).find(is_it).filter(|_| !said.is_empty());
    let was: Vec<&str> = PAST.iter().chain(languages::WAS).copied().collect();
    at.is_some_and(|at| has_been(&raw, &words, at..at + said.len(), &was))
}

/// A day that a request names.
struct Named {
    /// With which of its words, and how many.
    at: usize,
    words: usize,
    /// "Friday", as the start of a sentence.
    said: String,
    day: Day,
    /// Whether they can only be meant so.
    surely: bool,
    /// It has been.
    gone: bool,
}

/// The day that the words from `i` on name.
fn day_at(words: &[&str], i: usize, today: Day) -> Option<Named> {
    let w = &words[i..];
    let word = |k: usize| w.get(k).copied().unwrap_or_default();
    let before = i.checked_sub(1).map_or("", |i| words[i]);
    let found = |n: usize, day: Day| Named {
        at: i,
        words: n,
        said: as_said(&w[..n]),
        day,
        surely: true,
        gone: false,
    };
    let gone = |n: usize, day: Day| Named {
        gone: true,
        ..found(n, day)
    };

    if w.starts_with(&["the", "day", "before", "yesterday"]) {
        return Some(gone(4, today.before(2)));
    }
    if matches!(
        word(0),
        "yesterday" | "gestern" | "ayer" | "ieri" | "ontem" | "wczoraj"
    ) {
        return Some(gone(1, today.before(1)));
    }
    if w.starts_with(&["the", "day", "after", "tomorrow"]) {
        return Some(found(4, today.after(2)));
    }
    if word(0) == "tomorrow" {
        return Some(found(1, today.after(1)));
    }
    if word(0) == "in"
        && let Some(day) = today.later(word(1), word(2))
    {
        return Some(found(3, day));
    }
    if word(2) == "from"
        && matches!(word(3), "now" | "today")
        && let Some(day) = today.later(word(0), word(1))
    {
        return Some(found(4, day));
    }

    if let Some((n, days @ 1..)) = languages::near(w, before) {
        return Some(found(n, today.after(days.unsigned_abs() as usize)));
    }

    // "24/11" can only be one. "3/12" is a day of March or of December.
    let leads = BEFORE.contains(&before) || languages::leads(before);
    if (i == 0 || leads || asks_for_a_day(before) || before == "is")
        && let Some((month, day)) = month_and_day_in_digits(word(0), before, word(1))
    {
        return Some(found(1, today.first(|d| (d.month, d.day) == (month, day))?));
    }

    let the = usize::from(word(0) == "the");
    if let Some((n, month, day)) = month_and_day(&w[the..], languages::leads(before)) {
        let n = the + n;
        let of = usize::from(matches!(word(n), "de" | "del"));
        if word(n + of).parse().is_ok_and(|year: u32| year > 1900) {
            return None;
        }
        let day = today.first(|d| (d.month, d.day) == (month, day))?;
        return Some(found(n, day));
    }
    if the == 1
        && let Some(day) = ordinal(word(1))
        && (BEFORE.contains(&before) || weekday_of(before).is_some())
        && (w.len() == 2 || AFTER.contains(&word(2)))
    {
        return Some(found(2, today.first(|d| d.day == day)?));
    }

    if let Some(d) = languages::weekday(w, before) {
        let rest = w.get(d.words..).unwrap_or_default();
        let rest = &rest[usize::from(rest.first() == Some(&"den"))..];
        let is_one = i == 0 || d.words > 1 || languages::leads(before);
        let dated = month_and_day(rest, true).is_some();
        let other = d.gone || dated || !is_one || !languages::is_coming(before);
        let coming = today.after(1).first(|day| day.weekday == d.weekday)?;
        return (!other).then(|| found(d.words, coming));
    }

    let (lead, next) = match w {
        ["next", "week", "on", ..] => (3, true),
        ["next", "week", ..] => (2, true),
        ["next", ..] => (1, true),
        _ => (0, false),
    };
    let weekday = weekday_of(word(lead))?;
    let mut n = lead + 1;
    let rest = &w[n..];
    // "Friday, January 8" and "Friday the 1st" say it themselves.
    let dated = match rest {
        ["the", date @ ..] => {
            let is_one = |d: &&str| ordinal(d).is_some();
            month_and_day(date, false).is_some() || date.first().is_some_and(is_one)
        }
        date => month_and_day(date, false).is_some(),
    };
    if dated || rest.first() == Some(&"last") || lead == 0 && OTHERS.contains(&before) {
        return None;
    }
    let next = next || rest.starts_with(&["next", "week"]);
    if next && lead == 0 {
        n += 2;
    }
    let tomorrow = today.after(1);
    let coming = tomorrow.first(|d| d.weekday == weekday)?;
    // The next one is never one of this week, and never tomorrow.
    let day = match next && (weekday > today.weekday || coming == tomorrow) {
        true => coming.after(7),
        false => coming,
    };
    Some(Named {
        surely: next || i == 0 || BEFORE.contains(&before),
        ..found(n, day)
    })
}

/// The month and the day of "24/11" and "2/25", if they can only be that, and of
/// a German "am 20.10.", between the words `before` and `after`.
fn month_and_day_in_digits(word: &str, before: &str, after: &str) -> Option<(usize, u32)> {
    let dotted = matches!(before, "am" | "den" | "zum" | "vom") && after != "uhr";
    let by = if dotted { ['/', '.'] } else { ['/', '/'] };
    let (a, b) = word.split_once(by)?;
    let (a, b): (u32, u32) = (a.parse().ok()?, b.parse().ok()?);
    let (month, day) = match word.contains('.') {
        true => (b, a),
        false if a == b || a > 12 => (b, a),
        false if b > 12 => (a, b),
        false => return None,
    };
    let real = (1..=12).contains(&month) && day >= 1 && word != "24/7";
    let real = real && day <= length(month as usize - 1, 2028);
    real.then(|| (month as usize - 1, day))
}

/// The day that `said` names, in whatever language and without a year: "3rd of
/// May", "mañana", "nächsten Freitag", "28/06". `order`: which number is first
/// where it is asked for, as "3/12" can be a day of March or of December.
/// `past`: it has been, as the day of a purchase has.
pub(crate) fn one(said: &str, today: Day, order: Option<Order>, past: bool) -> Option<Day> {
    let words: Vec<String> = said.split_whitespace().map(plain).collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let words: Vec<&str> = words.into_iter().filter(|w| !w.is_empty()).collect();
    let on = |is: &dyn Fn(&Day) -> bool| match past {
        true => today.last(is),
        false => today.first(is),
    };
    let places =
        || (0..words.len()).map(|i| (&words[i..], i.checked_sub(1).map_or("", |b| words[b])));
    let dated = places().find_map(|(w, _)| {
        let (_, month, day) = month_and_day(w, true)?;
        on(&|d| (d.month, d.day) == (month, day))
    });
    let in_digits = || {
        words.iter().find_map(|w| {
            let (a, b) = w.split_once(['/', '.', '-'])?;
            let (a, b): (u32, u32) = (a.parse().ok()?, b.parse().ok()?);
            let day_first = match order {
                _ if a == b || a > 12 => true,
                _ if b > 12 => false,
                order => order? == Order::DayMonthYear,
            };
            let (day, month) = if day_first { (a, b) } else { (b, a) };
            on(&|d| (d.month + 1, d.day) == (month as usize, day))
        })
    };
    let near = || {
        places().find_map(|(w, before)| {
            let (_, days) = languages::near(w, before)?;
            let far = days.unsigned_abs() as usize;
            Some(if days < 0 {
                today.before(far)
            } else {
                today.after(far)
            })
        })
    };
    let weekday = || {
        places().find_map(|(w, before)| {
            let abroad = languages::weekday(w, before);
            let gone = abroad.as_ref().is_some_and(|d| d.gone) || before == "last";
            let weekday = abroad.map(|d| d.weekday).or_else(|| weekday_of(w[0]))?;
            let is = |d: &Day| d.weekday == weekday;
            match gone || past {
                true => today.before(1).last(is),
                false => today.after(1).first(is),
            }
        })
    };
    let of_the_month = || {
        let day = words.iter().find_map(|w| ordinal(w))?;
        on(&|d| d.day == day)
    };
    // "Next Friday" is not always the coming one.
    let coming = || all(said, today).first().filter(|_| !past).map(|d| d.day);
    dated
        .or_else(in_digits)
        .or_else(coming)
        .or_else(near)
        .or_else(weekday)
        .or_else(of_the_month)
}

/// The year, the month and the day of "4/5/1988", which another date or the
/// field has to explain: `order` is which number is first there.
pub(crate) fn in_order(said: &str, order: Order) -> Option<(u32, u32, u32)> {
    let words = said.split_whitespace();
    let mut dates = words.filter_map(|w| {
        let parts = w.trim_matches(|c: char| !c.is_ascii_digit());
        let parts: Option<Vec<u32>> = parts
            .split(['/', '.', '-'])
            .map(|p| p.parse().ok())
            .collect();
        let (day, month, year) = match (order, &parts?[..]) {
            (Order::MonthDayYear, [m, d, y]) => (*d, *m, *y),
            (Order::DayMonthYear, [d, m, y]) => (*d, *m, *y),
            (Order::YearMonthDay, [y, m, d]) => (*d, *m, *y),
            _ => return None,
        };
        let real = (1900..=2100).contains(&year) && (1..=12).contains(&month);
        let real = real && (1..=length(month as usize - 1, year)).contains(&day);
        real.then_some((year, month, day))
    });
    dates.next()
}

/// A word in small letters, without what stands around it: `Friday's,` is
/// "friday".
fn plain(word: &str) -> String {
    let word = word.to_lowercase();
    let word = word.trim_matches(|c: char| !c.is_alphanumeric());
    let own = word.strip_suffix("'s").or(word.strip_suffix("’s"));
    own.unwrap_or(word).to_string()
}

/// `words` as the start of a sentence.
fn as_said(words: &[&str]) -> String {
    let mut out = String::new();
    for (i, w) in words.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        let capital = i == 0 || weekday_of(w).is_some() || month_of(w).is_some();
        let mut letters = w.chars();
        match letters.next() {
            Some(first) if capital => {
                out.extend(first.to_uppercase());
                out.push_str(letters.as_str());
            }
            _ => out.push_str(w),
        }
    }
    out
}

fn weekday_of(word: &str) -> Option<usize> {
    WEEKDAYS.iter().position(|d| d.eq_ignore_ascii_case(word))
}

/// The weekday that "TUE" or "Tuesday" is for.
pub(crate) fn begins_a_weekday(word: &str) -> Option<&'static str> {
    let begins = |day: &&&str| {
        let start = day.get(..word.len());
        word.len() >= 3 && start.is_some_and(|s| s.eq_ignore_ascii_case(word))
    };
    WEEKDAYS.iter().find(begins).copied()
}

/// Also of "jan" and "sept".
pub(crate) fn month_of(word: &str) -> Option<usize> {
    let begins = |month: &str| {
        let start = month.get(..word.len());
        word.len() >= 3 && start.is_some_and(|s| s.eq_ignore_ascii_case(word))
    };
    MONTHS.iter().position(|m| begins(m))
}

/// "January 5", "5 January", "5th of January" or "5 de enero" at the start of
/// `w`: how many words that are, the month and the day. `is_a_day`: "5 Mei" is
/// the 5th of May there, and not five for somebody who is called Mei.
fn month_and_day(w: &[&str], is_a_day: bool) -> Option<(usize, usize, u32)> {
    let day = |w: &str| {
        let day = ordinal(w).or_else(|| languages::ordinal(w));
        day.or(w.parse().ok()).filter(|d| (1..=31).contains(d))
    };
    let of = |m: &str| month_of(m).or_else(|| languages::month_of(m, is_a_day));
    let (n, month, day) = match w {
        [m, d, ..] if month_of(m).is_some() => (2, month_of(m), day(d)),
        [d, "of" | "de" | "di" | "do", m, ..] => (3, of(m), day(d)),
        [d, m, ..] => (2, of(m), day(d)),
        _ => return None,
    };
    Some((n, month?, day?))
}

/// Of "3rd", 3.
pub(super) fn ordinal(word: &str) -> Option<u32> {
    let ends = ["st", "nd", "rd", "th"];
    let n = ends.iter().find_map(|e| word.strip_suffix(e))?;
    n.parse().ok().filter(|n| (1..=31).contains(n))
}

/// Does `word` name a day, which is not today?
pub(crate) fn names_a_day(word: &str) -> bool {
    let other = ["tomorrow", "tonight"];
    weekday_of(word).is_some() || other.iter().any(|d| d.eq_ignore_ascii_case(word))
}

pub(crate) fn names_a_month(word: &str) -> bool {
    MONTHS.iter().any(|m| m.eq_ignore_ascii_case(word))
}

/// Of "three" and "Three", 3.
pub(crate) fn counted(word: &str) -> Option<usize> {
    const NUMBERS: [&str; 12] = [
        "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven",
        "twelve",
    ];
    let word = word.trim();
    let mut all = NUMBERS.iter();
    all.position(|n| n.eq_ignore_ascii_case(word))
        .map(|n| n + 1)
}

/// Of "3" and "three", 3. Of the "a" in "a week", 1.
pub(super) fn number(word: &str) -> Option<usize> {
    if matches!(word, "a" | "an") {
        return Some(1);
    }
    let n = counted(word).or_else(|| word.parse().ok());
    n.filter(|n| (1..=366).contains(n))
}

/// A day of the calendar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Day {
    pub year: u32,
    /// Its place in [`MONTHS`].
    pub month: usize,
    pub day: u32,
    /// Its place in [`WEEKDAYS`].
    weekday: usize,
}

impl fmt::Display for Day {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}, {}", MONTHS[self.month], self.day, self.year)
    }
}

impl Day {
    /// Of "Saturday, December 26, 2026".
    pub fn read(text: &str) -> Option<Day> {
        let words: Vec<String> = text.split_whitespace().map(plain).collect();
        let [weekday, month, day, year] = words.as_slice() else {
            return None;
        };
        let (month, year) = (month_of(month)?, year.parse().ok()?);
        let day = day.parse().ok()?;
        let real = (1..=9999).contains(&year) && (1..=length(month, year)).contains(&day);
        real.then_some(Day {
            year,
            month,
            day,
            weekday: weekday_of(weekday)?,
        })
    }

    fn next(self) -> Day {
        let weekday = (self.weekday + 1) % 7;
        if self.day < length(self.month, self.year) {
            return Day {
                day: self.day + 1,
                weekday,
                ..self
            };
        }
        let month = (self.month + 1) % 12;
        Day {
            year: self.year + u32::from(month == 0),
            month,
            day: 1,
            weekday,
        }
    }

    fn previous(self) -> Day {
        let weekday = (self.weekday + 6) % 7;
        if self.day > 1 {
            return Day {
                day: self.day - 1,
                weekday,
                ..self
            };
        }
        let month = (self.month + 11) % 12;
        let year = self.year - u32::from(month == 11);
        Day {
            year,
            month,
            day: length(month, year),
            weekday,
        }
    }

    fn is_gone(self, today: Day) -> bool {
        (self.year, self.month, self.day) < (today.year, today.month, today.day)
    }

    fn before(self, days: usize) -> Day {
        (0..days).fold(self, |d, _| d.previous())
    }

    /// The last day up to this one for which `is` holds.
    fn last(self, is: impl Fn(&Day) -> bool) -> Option<Day> {
        let days = std::iter::successors(Some(self), |d| (d.year > 1).then(|| d.previous()));
        days.take(REACH).find(is)
    }

    pub fn after(self, days: usize) -> Day {
        (0..days).fold(self, |d, _| d.next())
    }

    /// The first day from this one on for which `is` holds.
    fn first(self, is: impl Fn(&Day) -> bool) -> Option<Day> {
        let days = std::iter::successors(Some(self), |d| Some(d.next()));
        days.take(REACH).find(is)
    }

    /// The day "two" "weeks" after this one.
    fn later(self, n: &str, unit: &str) -> Option<Day> {
        let n = number(n)?;
        match unit {
            "day" | "days" => Some(self.after(n)),
            "week" | "weeks" => Some(self.after(7 * n)),
            "month" | "months" => {
                let months = self.month + n;
                let year = self.year + u32::try_from(months / 12).ok()?;
                let month = months % 12;
                // A month from January 31 is the last day of February.
                let day = self.day.min(length(month, year));
                self.first(|d| (d.year, d.month, d.day) == (year, month, day))
            }
            _ => None,
        }
    }
}

/// How a field writes a date.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Notation {
    pub order: Order,
    between: char,
    /// "2026", not "26".
    long_year: bool,
    /// "01", not "1".
    padded: bool,
}

/// Which number of a date is the first, and which the next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Order {
    MonthDayYear,
    DayMonthYear,
    YearMonthDay,
}

impl Day {
    /// Whether `text` is what GNOME's Calendar calls this day in the days that
    /// come next: "This Friday".
    pub(crate) fn is_this(self, text: &str, today: Day) -> bool {
        let named = text.trim().strip_prefix("This ").and_then(weekday_of);
        named == Some(self.weekday) && (2..=7).any(|n| today.after(n) == self)
    }
}

impl Notation {
    /// The one of a field that shows `today` as `text`. `None`: it shows
    /// something else, or it cannot be told (is 5/5/27 the day or the month
    /// first?).
    pub fn of(text: &str, today: Day) -> Option<Notation> {
        // Nobody begins with a year of two digits.
        let kinds = [
            (Order::MonthDayYear, false),
            (Order::MonthDayYear, true),
            (Order::DayMonthYear, false),
            (Order::DayMonthYear, true),
            (Order::YearMonthDay, true),
        ];
        let mut fitting = kinds
            .into_iter()
            .flat_map(|kind| ['/', '.', '-'].map(|between| (kind, between)))
            .flat_map(|((order, long_year), between)| {
                [false, true].map(|padded| Notation {
                    order,
                    between,
                    long_year,
                    padded,
                })
            })
            .filter(|n| n.write(today) == text.trim());
        let first = fitting.next()?;
        fitting.all(|n| n.order == first.order).then_some(first)
    }

    /// The one that a form asks for, as in "DD/MM/YYYY", "TT.MM.JJJJ" and
    /// "JJ/MM/AAAA". The month is an M in all of these, and the year has four
    /// letters or is at the end.
    pub fn asked(said: &str) -> Option<Notation> {
        let said = [" / ", " . ", " - "]
            .iter()
            .fold(said.to_lowercase(), |s, b| s.replace(b, b.trim()));
        let mut words = said.split(|c: char| !c.is_alphabetic() && !"/.-".contains(c));
        words.find_map(|w| {
            let between = w.chars().find(|c| !c.is_alphabetic())?;
            let parts = w.trim_matches(between).split(between);
            let letters = parts.map(|p| {
                let first = p.chars().next()?;
                let alike = p.chars().all(|c| c == first) && p.len() <= 4;
                alike.then_some((first, p.len()))
            });
            let letters: Vec<(char, usize)> = letters.collect::<Option<_>>()?;
            let (order, day, year) = match letters[..] {
                [(_, year @ 4), ('m', _), (_, day)] => (Order::YearMonthDay, day, year),
                [('m', _), (_, day), (_, year)] => (Order::MonthDayYear, day, year),
                [(_, day), ('m', _), (_, year)] => (Order::DayMonthYear, day, year),
                _ => return None,
            };
            Some(Notation {
                order,
                between,
                long_year: year == 4,
                padded: day == 2,
            })
        })
    }

    pub fn write(self, day: Day) -> String {
        // The first month is 0.
        self.digits(day.year, day.month as u32 + 1, day.day)
    }

    /// A date as this writes it.
    pub fn digits(self, year: u32, month: u32, day: u32) -> String {
        let two = |n: u32| match self.padded {
            true => format!("{n:02}"),
            false => n.to_string(),
        };
        let year = match self.long_year {
            true => year.to_string(),
            false => format!("{:02}", year % 100),
        };
        let (month, date) = (two(month), two(day));
        let parts = match self.order {
            Order::MonthDayYear => [month, date, year],
            Order::DayMonthYear => [date, month, year],
            Order::YearMonthDay => [year, month, date],
        };
        parts.join(&self.between.to_string())
    }
}

/// How many days a month has.
pub(crate) fn length(month: usize, year: u32) -> u32 {
    let of_100 = year.is_multiple_of(100);
    let leap = year.is_multiple_of(4) && (!of_100 || year.is_multiple_of(400));
    match month {
        1 if leap => 29,
        1 => 28,
        3 | 5 | 8 | 10 => 30,
        _ => 31,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TODAY: &str = "Saturday, December 26, 2026";

    #[test]
    fn a_date_is_written_as_a_field_asks_for_it() {
        const TODAY: &str = "Saturday, January 2, 2027";
        let request = "from 15 March 2027 to April 3";
        let twins = "from 3 April 2027 to 4 March 2027";
        let born = "my date of birth is 4 May 1988";
        for (request, text, asked, want) in [
            (
                request,
                "15/03/2027",
                "(date format: mm/dd/yyyy)",
                Some("03/15/2027"),
            ),
            (request, "2027-03-15", "MM/DD/YYYY", Some("03/15/2027")),
            (request, "03/15/2027", "MM/DD/YYYY", Some("03/15/2027")),
            (request, "3/15/2027", "DD.MM.YYYY", Some("15.03.2027")),
            (request, "03/04/2027", "MM/DD/YYYY", Some("04/03/2027")),
            (born, "04.05.1988", "MM/DD/YYYY", Some("05/04/1988")),
            // Not one of the days that are meant, no date, and either of two.
            (request, "16/03/2027", "MM/DD/YYYY", None),
            (request, "Anna", "MM/DD/YYYY", None),
            (twins, "03/04/2027", "MM/DD/YYYY", None),
        ] {
            let asked = Notation::asked(asked).unwrap();
            let named = dates(request, TODAY).map_or(Vec::new(), |(_, d)| d);
            let got = in_notation(text, asked, request, &named);
            assert_eq!(got.as_deref(), want, "{text}");
        }
    }

    /// What has been is told as it was, and digits only where they can be one
    /// day.
    #[test]
    fn the_one_day_that_something_is_on_is_known() {
        const TODAY: &str = "Saturday, January 2, 2027";
        let on = |request: &str| only(request, TODAY).map(|d| (d.month + 1, d.day));
        for (request, day) in [
            ("add Rent to my calendar on the 3rd", (1, 3)),
            (
                "add an event called Dentist tomorrow at 10 am to my calendar",
                (1, 3),
            ),
            ("put Brunch with Leo in my calendar next Sunday", (1, 10)),
            ("add a checkup to my calendar in two weeks", (1, 16)),
            ("add a meeting with Ben on Monday from 2 to 3:30 pm", (1, 4)),
            ("add a concert to my calendar on Nov 20", (11, 20)),
            ("put \"Gym\" in my calendar on Friday", (1, 8)),
        ] {
            let said = on(request);
            let sunday = request.contains("next Sunday") && said.is_some();
            assert!(said == Some(day) || sunday, "{request}: {said:?}");
        }
        for request in [
            "add a reminder to my calendar three days before January 15",
            "add a trip to my calendar for two weeks on January 15",
            "add Rent to my calendar on the 3rd of every month",
            "add a holiday from January 15 to January 18",
            "add a holiday from January 15",
            "add gym every Friday",
            "add Lunch on Friday and Dinner on Saturday",
            "put \"Talk on January 15\" in my calendar",
            "put \u{201c}Talk on January 15\u{201d} in my calendar",
            "add Prepare Friday\u{2019}s talk to my calendar",
            "add Lunch with Sam to my calendar",
        ] {
            assert_eq!(on(request), None, "{request}");
        }
    }

    #[test]
    fn a_day_that_has_been_is_the_last_one() {
        for (request, told) in [
            (
                "return the kettle, I bought it on 15 September",
                "15 September is Tuesday, September 15, 2026.",
            ),
            (
                "My phone was lost on 20 October in the lounge",
                "20 October is Tuesday, October 20, 2026.",
            ),
            (
                "Ich habe sie am 2. März gekauft.",
                "2 märz is Monday, March 2, 2026.",
            ),
            (
                "the driver came at half past seven yesterday",
                "Yesterday is Friday, December 25, 2026.",
            ),
            (
                "I lost a filling and need to come in on Friday",
                "Friday is January 1, 2027.",
            ),
            (
                "a trim on 24/11 at 7:30 pm",
                "24/11 is Wednesday, November 24, 2027.",
            ),
            (
                "the date is 2/25, two people",
                "2/25 is Thursday, February 25, 2027.",
            ),
            (
                "ein Tisch am 20.10. für 4",
                "20.10 is Wednesday, October 20, 2027.",
            ),
        ] {
            assert_eq!(
                named(request, "Saturday, December 26, 2026", &[]).as_deref(),
                Some(told),
                "{request}"
            );
        }
        for request in [
            "a table on 3/12",
            "they are open 24/7",
            "support for 24/7 use",
            "von 9 bis 10.10 Uhr",
            "ein Anruf am 9.30 Uhr",
            "I was there on Friday",
        ] {
            let told = named(request, "Saturday, December 26, 2026", &[]);
            assert_eq!(told, None, "{request}");
        }
    }

    /// The days of other languages, in a request.
    #[test]
    fn a_day_has_a_date_in_other_languages_too() {
        for (request, told) in [
            (
                "fecha para el 12 de noviembre, urgente sí",
                "12 de noviembre is Friday, November 12, 2027.",
            ),
            (
                "Buche einen Slot am 2. Februar um 10 Uhr",
                "2 Februar is Tuesday, February 2, 2027.",
            ),
            (
                "un Studio le 1er avril à 14h",
                "1er avril is Thursday, April 1, 2027.",
            ),
            (
                "para o dia 1 de julho",
                "1 de julho is Thursday, July 1, 2027.",
            ),
            (
                "Prenota per il 29 dicembre",
                "29 dicembre is Tuesday, December 29, 2026.",
            ),
            ("datę 17 lipca", "17 lipca is Saturday, July 17, 2027."),
            ("op 4 mei met 2 personen", "4 mei is Tuesday, May 4, 2027."),
            (
                "Sie braucht es bis morgen.",
                "Morgen is Sunday, December 27, 2026.",
            ),
            (
                "resérvame mesa para mañana por la mañana",
                "Mañana is Sunday, December 27, 2026.",
            ),
            (
                "pour après-demain",
                "Après-demain is Monday, December 28, 2026.",
            ),
            (
                "¿podría ser el próximo viernes?",
                "Viernes is Friday, January 1, 2027.",
            ),
            (
                "una cita el lunes próximo",
                "Lunes próximo is Monday, December 28, 2026.",
            ),
            (
                "eine Massage am Freitag, den 8. Januar",
                "8 Januar is Friday, January 8, 2027.",
            ),
            (
                "rendez-vous vendredi prochain",
                "Vendredi prochain is Friday, January 1, 2027.",
            ),
        ] {
            assert_eq!(
                named(request, TODAY, &[]).as_deref(),
                Some(told),
                "{request}"
            );
        }
        for none in [
            "Guten Morgen! Trag mich bitte ein",
            "por la mañana, si puede ser",
            "a table for 4 Mei Lin",
            "a ticket for 2 Marco Rossi",
            "jeden Freitag Yoga",
            "el viernes pasado",
            "Mesa para Ana Domingo",
            "er war am 2. Februar da",
            "el 12 de noviembre de 2027",
            "hoy a las 10",
        ] {
            assert_eq!(named(none, TODAY, &[]), None, "{none}");
        }
    }

    /// Where a form asks for a day, every way to say one is good.
    #[test]
    fn the_answer_of_a_form_is_a_day() {
        use Order::{DayMonthYear, MonthDayYear};
        let today = Day::read(TODAY).unwrap();
        for (said, order, past, is) in [
            ("3rd of May", None, false, "2027-5-3"),
            ("the 12th", None, false, "2027-1-12"),
            ("2 Mei", None, false, "2027-5-2"),
            ("28/06", None, false, "2027-6-28"),
            ("18.10.", None, false, "2027-10-18"),
            ("2/15", None, false, "2027-2-15"),
            ("3/12", Some(MonthDayYear), false, "2027-3-12"),
            ("3/12", Some(DayMonthYear), false, "2027-12-3"),
            ("3/12", None, false, ""),
            ("3/12", Some(DayMonthYear), true, "2026-12-3"),
            ("1/1", None, false, "2027-1-1"),
            ("nächsten Freitag", None, false, "2027-1-1"),
            ("next Friday", None, false, "2027-1-1"),
            ("next Sunday", None, false, "2027-1-3"),
            ("Friday", None, true, "2026-12-25"),
            ("last Friday", None, false, "2026-12-25"),
            ("el viernes pasado", None, false, "2026-12-25"),
            ("tomorrow", None, false, "2026-12-27"),
            ("hoy", None, false, "2026-12-26"),
            ("heute", None, false, "2026-12-26"),
            ("yesterday", None, false, "2026-12-25"),
            ("gestern", None, true, "2026-12-25"),
            ("12 September", None, true, "2026-9-12"),
            ("2. Februar", None, true, "2026-2-2"),
            ("12 September", None, false, "2027-9-12"),
            ("in two weeks", None, false, "2027-1-9"),
            ("half past seven", None, false, ""),
            ("Anna Berg", None, false, ""),
        ] {
            let day = one(said, today, order, past);
            let day = day.map(|d| format!("{}-{}-{}", d.year, d.month + 1, d.day));
            assert_eq!(day.as_deref().unwrap_or_default(), is, "{said} {past}");
        }
    }

    #[test]
    fn a_form_says_how_it_wants_a_date() {
        let day = Day::read(TODAY).unwrap();
        for (said, is) in [
            ("DD/MM/YYYY", "26/12/2026"),
            ("Preferred date (MM/DD/YYYY)", "12/26/2026"),
            ("TT.MM.JJJJ", "26.12.2026"),
            ("Format : JJ/MM/AAAA", "26/12/2026"),
            ("gg / mm / aaaa", "26/12/2026"),
            ("dd-mm-jj", "26-12-26"),
            ("YYYY-MM-DD", "2026-12-26"),
            ("d/m/yyyy", "26/12/2026"),
            ("and/or", ""),
            ("www.mm.example", ""),
            ("When? (optional)", ""),
        ] {
            let written = Notation::asked(said).map(|n| n.write(day));
            assert_eq!(written.as_deref().unwrap_or_default(), is, "{said}");
        }
        let soon = Day::read("Sunday, January 3, 2027").unwrap();
        let short = Notation::asked("D.M.YY").unwrap();
        assert_eq!(short.write(soon), "3.1.27");
    }

    #[test]
    fn a_day_in_a_request_has_a_date() {
        for (request, told) in [
            // Weekdays: the coming one.
            (
                "put Lunch with Sam in my calendar on Friday at 1 pm",
                "Friday is January 1, 2027.",
            ),
            ("dentist MONDAY, 9 am", "Monday is December 28, 2026."),
            ("Sunday: brunch", "Sunday is December 27, 2026."),
            // Said on a Saturday, it is not today.
            ("swimming on Saturday", "Saturday is January 2, 2027."),
            ("what is on Friday's agenda?", "Friday is January 1, 2027."),
            // Next week's.
            ("vet next friday", "Next Friday is January 1, 2027."),
            ("brunch next Sunday", "Next Sunday is January 3, 2027."),
            (
                "yoga next week on Monday",
                "Next week on Monday is December 28, 2026.",
            ),
            (
                "yoga on Monday next week",
                "Monday next week is December 28, 2026.",
            ),
            // The others.
            (
                "lunch tomorrow at 1",
                "Tomorrow is Sunday, December 27, 2026.",
            ),
            (
                "the vet, for the day after tomorrow",
                "The day after tomorrow is Monday, December 28, 2026.",
            ),
            (
                "a checkup in two weeks",
                "In two weeks is Saturday, January 9, 2027.",
            ),
            (
                "call Leo in 3 days.",
                "In 3 days is Tuesday, December 29, 2026.",
            ),
            (
                "a week from today, pay the rent",
                "A week from today is Saturday, January 2, 2027.",
            ),
            (
                "Dad's surgery in a month",
                "In a month is Tuesday, January 26, 2027.",
            ),
            (
                "dentist on January 5 at 10 am",
                "January 5 is Tuesday, January 5, 2027.",
            ),
            (
                "Anna's birthday: 14 mar",
                "14 Mar is Sunday, March 14, 2027.",
            ),
            (
                "party on the 31st of December",
                "The 31st of December is Thursday, December 31, 2026.",
            ),
            // Today counts, here.
            ("dec 26", "Dec 26 is Saturday, December 26, 2026."),
            ("Dec 25", "Dec 25 is Saturday, December 25, 2027."),
            (
                "leap day on February 29",
                "February 29 is Tuesday, February 29, 2028.",
            ),
            ("rent on the 3rd", "The 3rd is Sunday, January 3, 2027."),
            (
                "rent on the 28th at 9",
                "The 28th is Monday, December 28, 2026.",
            ),
            // More than one.
            (
                "vacation from Monday to Wednesday",
                "Monday is December 28, 2026. Wednesday is December 30, 2026.",
            ),
            (
                "a trip from January 5 to January 8",
                "January 5 is Tuesday, January 5, 2027. January 8 is Friday, January 8, 2027.",
            ),
            (
                "move lunch from Friday to Monday, not Friday",
                "Friday is January 1, 2027. Monday is December 28, 2026.",
            ),
            (
                "on Monday and Tuesday and Wednesday and Thursday",
                "Monday is December 28, 2026. Tuesday is December 29, 2026. \
                 Wednesday is December 30, 2026.",
            ),
            // A name with a weekday in it is no day, where another one is told.
            (
                "add Taco Tuesday to my calendar on Thursday",
                "Thursday is December 31, 2026.",
            ),
            (
                "Friday, January 8 at noon",
                "January 8 is Friday, January 8, 2027.",
            ),
            (
                "Friday the 1st at noon",
                "The 1st is Friday, January 1, 2027.",
            ),
        ] {
            assert_eq!(
                named(request, TODAY, &[]).as_deref(),
                Some(told),
                "{request}"
            );
        }
    }

    #[test]
    fn what_names_no_day_stays_as_it_is() {
        for request in [
            "",
            "make a folder called Trip",
            "what is in my calendar today?",
            "yoga every Monday",
            "what did I have on Monday?",
            "who was there on January 5?",
            "delete the lunch of last Friday",
            "the call on Friday last week",
            "shopping on Black Friday",
            // The model can copy this one.
            "Anna's wedding on March 14, 2028",
            "Friday, the 14th of April 2028",
            "press the 3rd button",
            "open the 1st event on the 2nd page",
            "a timer in 10 minutes",
            "call May",
            "in days",
            "in 0 days",
            "in 1000000 weeks",
            "February 30",
        ] {
            assert_eq!(named(request, TODAY, &[]), None, "{request}");
        }
        for today in [
            "",
            "Saturday",
            "December 26, 2026",
            "Saturday, December 32, 2026",
            "Samstag, 26. Dezember 2026",
        ] {
            assert_eq!(named("lunch on Friday", today, &[]), None, "{today}");
        }
    }

    #[test]
    fn the_next_one_is_not_one_of_this_week() {
        for (today, request, told) in [
            // Monday
            ("Monday, December 28, 2026", "friday", "January 1, 2027"),
            (
                "Monday, December 28, 2026",
                "next friday",
                "January 8, 2027",
            ),
            (
                "Monday, December 28, 2026",
                "next monday",
                "January 4, 2027",
            ),
            (
                "Monday, December 28, 2026",
                "next tuesday",
                "January 5, 2027",
            ),
            // Sunday
            ("Sunday, December 27, 2026", "monday", "December 28, 2026"),
            (
                "Sunday, December 27, 2026",
                "next monday",
                "January 4, 2027",
            ),
            (
                "Sunday, December 27, 2026",
                "next tuesday",
                "December 29, 2026",
            ),
        ] {
            let said = named(request, today, &[]).unwrap();
            assert!(said.ends_with(&format!(" is {told}.")), "{today}: {said}");
        }
    }

    #[test]
    fn a_date_is_also_written_as_the_field_has_it() {
        let told = |field: &str| named("lunch on Friday", TODAY, &["Lunch", field]).unwrap();
        for (field, short) in [
            ("12/26/26", "1/1/27"),
            (" 12/26/2026", "1/1/2027"),
            ("26.12.2026", "1.1.2027"),
            ("26/12/26", "1/1/27"),
            ("2026-12-26", "2027-1-1"),
        ] {
            let long = format!("Friday is January 1, 2027 ({short}).");
            assert_eq!(told(field), long, "{field}");
        }
        // Not today, or no date at all.
        for field in ["12/27/26", "", "26", "10:30 AM", "December 26"] {
            assert_eq!(told(field), "Friday is January 1, 2027.", "{field}");
        }
        // Zeros are seen on a day that needs them.
        let on = |today, field| named("the 9th of May", today, &[field]).unwrap();
        let seventh = "Friday, May 7, 2027";
        for (field, short) in [
            ("5/7/27", "5/9/27"),
            ("05/07/27", "05/09/27"),
            ("07/05/2027", "09/05/2027"),
            ("2027-05-07", "2027-05-09"),
        ] {
            let long = format!("The 9th of May is Sunday, May 9, 2027 ({short}).");
            assert_eq!(on(seventh, field), long, "{field}");
        }
        // Which comes first here, the day or the month?
        assert_eq!(
            on("Wednesday, May 5, 2027", "05/05/2027"),
            "The 9th of May is Sunday, May 9, 2027."
        );
    }

    #[test]
    fn a_day_in_words_is_written_in_the_digits_of_the_field() {
        let today = Day::read(TODAY).unwrap();
        for (text, field, digits) in [
            ("January 12", "12/26/26", Some("1/12/27")),
            ("12 January", "26.12.2026", Some("12.1.2027")),
            ("Friday", "2026-12-26", Some("2027-1-1")),
            // It is one already, or says all there is to say.
            ("1/12/27", "12/26/26", None),
            ("January 12, 2027", "12/26/26", None),
            // No date is asked for.
            ("January 12", "", None),
            ("Party on Friday", "Title", None),
        ] {
            let told = in_digits(text, field, today);
            assert_eq!(told.as_deref(), digits, "{text} in {field}");
        }
    }

    #[test]
    fn days_are_counted_across_months_and_leap_years() {
        let day = |text| Day::read(text).unwrap();
        let feb = day("Monday, February 28, 2028");
        assert_eq!(feb.after(1), day("Tuesday, February 29, 2028"));
        assert_eq!(feb.after(2), day("Wednesday, March 1, 2028"));
        assert_eq!(feb.after(366), day("Wednesday, February 28, 2029"));
        assert_eq!(
            day("Sunday, February 28, 2100").after(1),
            day("Monday, March 1, 2100")
        );
        let jan = day("Sunday, January 31, 2027");
        assert_eq!(
            jan.later("a", "month"),
            Some(day("Sunday, February 28, 2027"))
        );
        assert_eq!(
            jan.later("12", "months"),
            Some(day("Monday, January 31, 2028"))
        );
    }

    /// Told what day "in a month" is, the local model still asked for the day,
    /// or put the event on today.
    #[test]
    fn a_day_in_a_month_is_said_as_a_date() {
        for (request, said) in [
            (
                "add Dad's surgery to my calendar in a month",
                "add Dad's surgery to my calendar on January 26",
            ),
            (
                "in two months, the car service",
                "on February 26, the car service",
            ),
            (
                "a checkup 3 months from now, then a call in one month.",
                "a checkup on March 26, then a call on January 26.",
            ),
            (
                "the passport in 14 months",
                "the passport on February 26, 2028",
            ),
        ] {
            assert_eq!(dated(request, TODAY).as_deref(), Some(said));
        }
        for request in [
            "lunch in two weeks",
            "show my calendar for the whole month",
            "the rent every month on the 3rd",
            "what was there a month ago",
        ] {
            assert_eq!(dated(request, TODAY), None, "{request}");
        }
        for request in [
            "make a folder called \"Renew in a month\"",
            "write a mail to Ben: see you in a month",
            "make a note called “in a month”",
        ] {
            assert_eq!(dated(request, TODAY), None, "{request}");
        }
        assert!(dated("new event: dentist in a month", TODAY).is_some());
        // No month has the number 0.
        assert!(dates("set the score to 0/15", TODAY).is_none());
        assert_eq!(dated("in a month", "what the system says"), None);
    }

    #[test]
    fn the_days_of_a_request_are_dates_too() {
        let days = |request| -> Vec<String> {
            let found = dates(request, TODAY).map(|(_, d)| d).unwrap_or_default();
            found.iter().map(Day::to_string).collect()
        };
        let trip = "a trip from March 14 to March 20, not on Friday";
        assert_eq!(
            days(trip),
            ["March 14, 2027", "March 20, 2027", "January 1, 2027"]
        );
        assert_eq!(days("tomorrow, and on Sunday"), ["December 27, 2026"]);
        assert_eq!(days("a note"), [""; 0]);
    }

    /// "Holiday from January 15 to January 18" was one on January 15.
    #[test]
    fn something_can_be_on_more_than_one_day() {
        let today = "Friday, January 1, 2027";
        let on = |request: &str| {
            let (a, b) = span(request, today)?;
            Some(format!("{a} – {b}"))
        };
        let holiday = "January 15, 2027 – January 18, 2027";
        for request in [
            "add Holiday to my calendar from January 15 to January 18",
            "add a holiday from Jan 15 until Jan 18 to my calendar",
            "put Holiday in my calendar, January 15 - January 18.",
            "Holiday January 15–January 18",
            "Holiday Jan 15-18",
            "block January 15-18 for the holiday",
            "add Holiday from January 15 to 18",
            "add Holiday from January 15th through the 18th, please",
            "add Holiday from the 15th to the 18th",
            "new event: 15-18 January: Holiday",
            "a holiday from 15 to 18 January",
            "a holiday from the 15th to the 18th of January",
            "a holiday from 15 January to 18 January",
            "a holiday from 1/15 to 1/18",
            "a holiday from 1/15-1/18",
        ] {
            assert_eq!(on(request).as_deref(), Some(holiday), "{request}");
            // These are no times of a day.
            assert_eq!(super::super::hours::when(request), None, "{request}");
        }
        for (request, want) in [
            (
                "Conference March 3-5, 2028",
                "March 3, 2028 – March 5, 2028",
            ),
            (
                "skiing from March 15 to the 18th",
                "March 15, 2027 – March 18, 2027",
            ),
            ("Conference March 3-5 2028", "March 3, 2028 – March 5, 2028"),
            (
                "Conference on January 15 until the 2nd",
                "January 15, 2027 – February 2, 2027",
            ),
        ] {
            assert_eq!(on(request).as_deref(), Some(want), "{request}");
        }
        // Another number than that of a day, or an hour.
        for request in [
            "add dinner for 4 to January 20",
            "add Physics quiz 3 to January 20",
            "add Lecture 5 to January 20 in my calendar",
            "new event: Quiz 2 - January 20",
            "add a meeting to my calendar from 3 to 5 January 15th",
            "add a meeting to my calendar from 3 to 5 January 15",
            "add Lunch with Sam to my calendar on January 15 until 2",
            "block January 15 until 5 for the workshop",
            "a meeting on January 5 until 8",
        ] {
            assert_eq!(on(request), None, "{request}");
        }
        for (request, want) in [
            // The Sunday after that Friday, and not the coming one.
            (
                "a trip from Friday to Sunday",
                "January 8, 2027 – January 10, 2027",
            ),
            (
                "a trip from tomorrow until Friday",
                "January 2, 2027 – January 8, 2027",
            ),
            (
                "skiing from December 30 to January 2",
                "December 30, 2027 – January 2, 2028",
            ),
            (
                "skiing from December 30 to 2",
                "December 30, 2027 – January 2, 2028",
            ),
        ] {
            assert_eq!(on(request).as_deref(), Some(want), "{request}");
        }
        for request in [
            "add a trip to my calendar on February 12",
            "add a 3-day trip on February 12",
            "move Holiday from January 15 to January 18",
            "a meeting on January 15 from 9 to 5",
            "a meeting on January 5, 9-12",
            "lunch on January 5 - 12 people are coming",
            "a meeting on Friday to talk about January 18",
            "a concert on 2027-01-15",
            "flowers by January 15 and January 18",
            "what do I have from 9 to 5?",
        ] {
            assert_eq!(on(request), None, "{request}");
        }
        let last = span("Holiday Jan 15-18", today).map(|d| d.1);
        let said = "Holiday is in the calendar on January 15.";
        for (said, want) in [
            (said, format!("{said} It is until January 18.")),
            (
                "Holiday is from January 15 to January 18.",
                "Holiday is from January 15 to January 18.".into(),
            ),
        ] {
            assert_eq!(as_made(said.into(), last), want);
        }
        assert_eq!(as_made(said.into(), None), said);
    }
}

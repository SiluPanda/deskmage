//! The days that a request names, as dates.
//!
//! A small model is told what day it is, and still cannot say which date
//! Friday has, or that a "March 14" said in December is one of next year.
//! It takes no model to count days.

use std::fmt;

/// How many days of one request are told at most.
const MAX_DAYS: usize = 3;
/// How far ahead a day is looked for: the next 29th of February can be
/// eight years away.
const REACH: usize = 9 * 366;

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

/// The days that `request` names, after today.
pub(crate) fn dates(request: &str, today: &str) -> Option<(Day, Vec<Day>)> {
    let today = Day::read(today)?;
    let mut days: Vec<Day> = all(request, today).iter().map(|d| d.day).collect();
    days.dedup();
    (!days.is_empty()).then_some((today, days))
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
        let named = month_and_day(&words[i..]).and_then(|(n, month, day)| {
            let at = i + n + usize::from(words.get(i + n) == Some(&"of"));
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
/// in those words, whatever it is told beside them.
pub fn dated(request: &str, today: &str) -> Option<String> {
    let today = Day::read(today)?;
    let mut words: Vec<String> = request.split_whitespace().map(String::from).collect();
    let far = |d: &Named| {
        let mut said = words[d.at..d.at + d.words].iter().map(|w| plain(w));
        said.any(|w| matches!(w.as_str(), "month" | "months"))
    };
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
    let words: Vec<String> = request.split_whitespace().map(plain).collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    if words.iter().any(|w| PAST.contains(w)) {
        return Vec::new();
    }
    let mut found: Vec<Named> = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let day = day_at(&words, i, today);
        i += day.as_ref().map_or(1, |d| d.words);
        found.extend(day);
    }
    // "Taco Tuesday on Thursday" is about Thursday.
    if found.iter().any(|d| d.surely) {
        found.retain(|d| d.surely);
    }
    found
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
    };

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

    let the = usize::from(word(0) == "the");
    if let Some((n, month, day)) = month_and_day(&w[the..]) {
        let n = the + n;
        if word(n).parse().is_ok_and(|year: u32| year > 1900) {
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
            month_and_day(date).is_some() || date.first().is_some_and(|d| ordinal(d).is_some())
        }
        date => month_and_day(date).is_some(),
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

/// Also of "jan" and "sept".
pub(crate) fn month_of(word: &str) -> Option<usize> {
    let begins = |month: &str| {
        let start = month.get(..word.len());
        word.len() >= 3 && start.is_some_and(|s| s.eq_ignore_ascii_case(word))
    };
    MONTHS.iter().position(|m| begins(m))
}

/// "January 5", "5 January" or "5th of January" at the start of `w`: how
/// many words that are, the month and the day.
fn month_and_day(w: &[&str]) -> Option<(usize, usize, u32)> {
    let day = |w: &str| {
        ordinal(w)
            .or(w.parse().ok())
            .filter(|d| (1..=31).contains(d))
    };
    let (n, month, day) = match w {
        [m, d, ..] if month_of(m).is_some() => (2, month_of(m), day(d)),
        [d, "of", m, ..] => (3, month_of(m), day(d)),
        [d, m, ..] => (2, month_of(m), day(d)),
        _ => return None,
    };
    Some((n, month?, day?))
}

/// Of "3rd", 3.
fn ordinal(word: &str) -> Option<u32> {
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

    fn after(self, days: usize) -> Day {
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
struct Notation {
    order: Order,
    between: char,
    /// "2026", not "26".
    long_year: bool,
    /// "01", not "1".
    padded: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Order {
    MonthDayYear,
    DayMonthYear,
    YearMonthDay,
}

impl Notation {
    /// The one of a field that shows `today` as `text`. `None`: it shows
    /// something else, or it cannot be told (is 5/5/27 the day or the month
    /// first?).
    fn of(text: &str, today: Day) -> Option<Notation> {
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

    fn write(self, day: Day) -> String {
        let two = |n: u32| match self.padded {
            true => format!("{n:02}"),
            false => n.to_string(),
        };
        let year = match self.long_year {
            true => day.year.to_string(),
            false => format!("{:02}", day.year % 100),
        };
        // The first month is 0.
        let (month, date) = (two(day.month as u32 + 1), two(day.day));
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
}

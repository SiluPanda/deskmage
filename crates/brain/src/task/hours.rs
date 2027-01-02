//! The time that a request names for an event.
//!
//! The form for a new event in GNOME's Calendar begins as one for the whole
//! day. The local model learned that this calendar takes no time from it, and
//! wrote the time into the title. So the time is found here, and set by code;
//! the model is asked about the rest.

use std::fmt;

use super::days::{month_of, ordinal};

/// A time of day.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Time {
    pub hour: u32,
    pub minute: u32,
}

/// "1:00 PM"
impl fmt::Display for Time {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let half = if self.hour < 12 { "AM" } else { "PM" };
        write!(f, "{}:{:02} {half}", self.on_a_clock(), self.minute)
    }
}

impl Time {
    /// Its hour as a clock face has it: 12, 1, 2 … 11.
    pub fn on_a_clock(self) -> u32 {
        (self.hour + 11) % 12 + 1
    }

    /// So many minutes later, if that is on the same day.
    pub fn later(self, minutes: u32) -> Option<Time> {
        let all = self.hour * 60 + self.minute + minutes;
        (all < 24 * 60).then_some(Time {
            hour: all / 60,
            minute: all % 60,
        })
    }
}

/// When an event is, and the request for it without the words that say so.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct When {
    pub start: Time,
    /// If the request says when it ends, or how long it takes.
    pub end: Option<Time>,
    pub rest: String,
}

/// As a sentence about an event that was made.
impl fmt::Display for When {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.end {
            Some(end) => write!(f, "It is from {} to {end}.", self.start),
            None => write!(f, "It starts at {}.", self.start),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Half {
    Am,
    Pm,
}

/// A time as it is written: "9", "9:30", "9 pm", "21:00".
#[derive(Clone, Copy, Debug)]
struct Written {
    hour: u32,
    minute: Option<u32>,
    half: Option<Half>,
    /// "09": nobody writes half past nine in the evening so.
    zero: bool,
}

/// Words of a request that say in which half of the day something is.
const AM: &[&str] = &["morning", "breakfast"];
const PM: &[&str] = &[
    "afternoon",
    "evening",
    "tonight",
    "night",
    "dinner",
    "supper",
    "drinks",
    "party",
    "concert",
    "movie",
];
const UNTIL: &[&str] = &["to", "until", "till", "-", "–", "—"];
/// What comes after these is not when something begins.
const NOT_AT: &[&str] = &["before", "after", "by", "until", "till", "since"];

/// The time that an app shows as "10:00 am" or "13:00".
pub(crate) fn shown(text: &str) -> Option<Time> {
    let text = plain(text);
    let words: Vec<&str> = text.split_whitespace().collect();
    let (n, time) = time_at(&words)?;
    let whole = n == words.len() && time.minute.is_some();
    // Of 1:00 without a word on it, only a clock of 24 hours can say more.
    let time = match time.half {
        None => Time {
            hour: time.hour,
            minute: time.minute?,
        },
        Some(_) => settled(time, None),
    };
    whole.then_some(time)
}

/// A time in a list, or one that is looked for there, in each way that it can be
/// read: "7:00" may be in the morning or in the evening.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Slot {
    /// From when, and until when, if it says so.
    ways: Vec<(Time, Option<Time>)>,
    /// It is written as on a clock of 24 hours.
    is_of_24: bool,
    is_all: bool,
}

/// The time that `text` begins with: "19:00", "7 PM", "9:00 – 12:00 (two left)".
pub(crate) fn slot(text: &str) -> Option<Slot> {
    /// What may stand before a time, and after it.
    const BEFORE: [&str; 7] = ["at", "@", "from", "about", "around", "um", "ab"];
    const AFTER: [&str; 5] = ["uhr", "h", "hrs", "hours", "sharp"];
    let apart = text.replace(['-', '–', '—'], " - ");
    let words: Vec<String> = apart.split_whitespace().map(plain).collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let words = match words.split_first() {
        Some((first, rest)) if BEFORE.contains(first) => rest,
        _ => &words[..],
    };
    let (mut n, mut a) = time_at(words)?;
    let to = words.get(n).filter(|w| UNTIL.contains(w));
    let mut b = None;
    if let Some((m, t)) = to.and_then(|_| time_at(&words[n + 1..])) {
        n += 1 + m;
        a.half = a.half.or(t.half.filter(|_| a.hour % 12 <= t.hour % 12));
        b = Some(t);
    }
    let tells = |t: &Written| t.half.is_some() || t.minute.is_some();
    if !tells(&a) && !b.is_some_and(|b| tells(&b)) {
        return None;
    }
    let both = [Some(a), b];
    let both = || both.iter().flatten();
    let is_of_24 = both().any(|t| t.half.is_none() && (t.zero || t.hour == 0 || t.hour > 12));
    let is_open = !is_of_24 && both().all(|t| t.half.is_none());
    let read = |later: bool| {
        let of = |t: &Written| {
            let half = if later { Half::Pm } else { Half::Am };
            let half = t.half.or((is_open && t.hour < 12).then_some(half));
            let minute = t.minute.unwrap_or(0);
            match half {
                Some(_) => settled(*t, half),
                None => Time {
                    hour: t.hour,
                    minute,
                },
            }
        };
        let (start, end) = (of(&a), b.as_ref().map(of));
        let end = end.map(
            |e| match e.later(12 * 60).filter(|e| is_open && *e > start) {
                _ if e > start => e,
                // "11:00 – 1:00"
                Some(afternoon) => afternoon,
                // "10 PM – 2 AM"
                None => Time {
                    hour: e.hour + 24,
                    ..e
                },
            },
        );
        (start, end)
    };
    let mut ways = vec![read(false), read(true)];
    ways.dedup();
    let rest = &words[n..];
    Some(Slot {
        ways,
        is_of_24,
        is_all: rest.iter().all(|w| AFTER.contains(w)),
    })
}

/// The times that the entries of a list begin with. If one of them is as on a
/// clock of 24 hours, all are.
pub(crate) fn slots<'a>(entries: impl Iterator<Item = &'a str>) -> Vec<Option<Slot>> {
    let mut all: Vec<Option<Slot>> = entries.map(slot).collect();
    if all.iter().flatten().any(|s| s.is_of_24) {
        all.iter_mut().flatten().for_each(|s| s.ways.truncate(1));
    }
    all
}

impl Slot {
    /// Whether the text says no more than that.
    pub fn is_all(&self) -> bool {
        self.is_all
    }

    /// Whether both can be the same.
    pub fn is(&self, other: &Slot) -> bool {
        let same = |a: &(Time, Option<Time>), b: &(Time, Option<Time>)| {
            a.0 == b.0 && a.1.zip(b.1).is_none_or(|(a, b)| a == b)
        };
        self.ways
            .iter()
            .any(|a| other.ways.iter().any(|b| same(a, b)))
    }

    /// Whether `other` begins while this lasts.
    pub fn holds(&self, other: &Slot) -> bool {
        let lasts = |(start, end): &(Time, Option<Time>), t: Time| {
            *start <= t && end.is_some_and(|end| t < end)
        };
        self.ways
            .iter()
            .any(|a| other.ways.iter().any(|b| lasts(a, b.0)))
    }
}

/// What a small model says of an event that it made for `request`, with its
/// time if that was set (`when`), and without one that nobody named: "Haircut
/// is in the calendar on December 29 at 02:00." It takes the first hour that
/// the calendar shows beside its days.
pub(crate) fn as_made(said: String, request: &str, when: Option<&When>) -> String {
    let words: Vec<String> = request.split_whitespace().map(plain).collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let named = (0..words.len()).any(|i| span_at(&words[i..], None).is_some());
    let at = said.trim_end_matches('.').rsplit_once(" at ");
    let at = at.and_then(|(event, time)| Some((event, shown(time)?)));
    match (at, when) {
        (Some((_, time)), Some(when)) if time == when.start => said,
        (Some((event, _)), Some(when)) => format!("{event}. {when}"),
        (Some((event, _)), None) if !named && event.contains(" in the calendar on ") => {
            format!("{event}.")
        }
        (None, Some(when)) if !said.contains(&when.start.to_string()) => format!("{said} {when}"),
        _ => said,
    }
}

/// Of "from 15 to 18 January", how many words that is: these are days, and no
/// hours. In "from 3 to 5 January 15" they are.
fn days_at(w: &[&str]) -> Option<usize> {
    let from = usize::from(w.first() == Some(&"from"));
    let [a, to, b, month, rest @ ..] = w.get(from..)? else {
        return None;
    };
    let number = |w: &str| w.parse::<u32>().is_ok();
    let days = number(a) && number(b) && UNTIL.contains(to) && month_of(month).is_some();
    let is_day = |w: &str| number(w) && w.len() <= 2 || ordinal(w).is_some();
    let dated = rest.first().is_some_and(|w| is_day(w));
    (days && !dated).then_some(from + 4)
}

/// Is the word at `i` the day of a month, and no hour: "January 15 until 3 pm"?
fn is_a_day(words: &[&str], i: usize) -> bool {
    let after_a_month = i > 0 && month_of(words[i - 1]).is_some();
    let number = words[i].parse::<u32>().is_ok_and(|d| (1..=31).contains(&d));
    let until = matches!(words.get(i + 1), Some(&"until" | &"till"));
    after_a_month && number && until
}

/// When the event is that `request` asks for. `None`: it names no time, or
/// more than one.
pub(crate) fn when(request: &str) -> Option<When> {
    let words: Vec<&str> = request.split_whitespace().collect();
    let quoted = quoted(&words);
    let plain: Vec<String> = words.iter().map(|w| plain(w)).collect();
    let plain: Vec<&str> = plain.iter().map(String::as_str).collect();
    let has = |list: &[&str]| plain.iter().any(|w| list.contains(w));
    let half = match (has(AM), has(PM)) {
        (true, false) => Some(Half::Am),
        (false, true) => Some(Half::Pm),
        _ => None,
    };

    let mut found = None;
    let mut long = None;
    let mut i = 0;
    while i < words.len() {
        let mut n = 1;
        if quoted[i] {
            // What it is called.
        } else if is_a_day(&plain, i) {
            // And what comes next is only when it ends.
        } else if let Some(days) = days_at(&plain[i..]) {
            n = days;
        } else if let Some((words, span)) = span_at(&plain[i..], half) {
            let not_at = i > 0 && NOT_AT.contains(&plain[i - 1]);
            if not_at || found.replace((i..i + words, span)).is_some() {
                return None;
            }
            n = words;
        } else if let Some((words, minutes)) = length_at(&plain[i..]) {
            if long.replace((i..i + words, minutes)).is_some() {
                return None;
            }
            n = words;
        }
        i += n;
    }
    let (at, (start, end)) = found?;
    let mut gone = vec![at];
    let end = match (end, long) {
        (None, Some((at, minutes))) => {
            gone.push(at);
            Some(start.later(minutes)?)
        }
        (end, _) => end,
    };
    let kept = (0..words.len()).filter(|i| !gone.iter().any(|g| g.contains(i)));
    let rest: Vec<&str> = kept.map(|i| words[i]).collect();
    let rest = rest.join(" ");
    Some(When {
        start,
        end,
        rest: rest.trim_end_matches([',', ' ', ':', ';']).to_string(),
    })
}

/// For each word, whether it is part of something in quotes.
fn quoted(words: &[&str]) -> Vec<bool> {
    let mut inside = false;
    let mark = |c: char| matches!(c, '"' | '“' | '”');
    words
        .iter()
        .map(|w| {
            let marks = w.chars().filter(|c| mark(*c)).count();
            let was = inside;
            inside ^= marks % 2 == 1;
            was || marks > 0
        })
        .collect()
}

/// A word in small letters without what stands around it.
fn plain(word: &str) -> String {
    let word = word.to_lowercase();
    if word.chars().all(|c| matches!(c, '-' | '–' | '—')) {
        return word;
    }
    let word = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '@');
    word.to_string()
}

/// "at 9 am", "from 2 to 3 pm", "2-3pm" at the start of `w`: how many words
/// that is, and from when to when.
fn span_at(w: &[&str], half: Option<Half>) -> Option<(usize, (Time, Option<Time>))> {
    let lead = match w {
        ["at" | "@", "about" | "around", ..] => 2,
        ["at" | "@" | "from" | "between", ..] => 1,
        _ => 0,
    };
    let from = matches!(w.first(), Some(&"from" | &"between"));
    let at = lead > 0 && !from || w.first()?.starts_with('@');
    // Any other number is one of something.
    let alone = |t: &Written| at || t.half.is_some() || t.minute.is_some();

    // "2-3pm"
    let first = w.get(lead)?.trim_start_matches('@');
    if let Some((a, b)) = first.split_once(['-', '–', '—'])
        && let (Some(a), Some(mut b)) = (written(a), written(b))
    {
        let mut n = lead + 1;
        if b.half.is_none() {
            (n, b.half) = half_after(w, n);
        }
        let sure = from || alone(&a) || alone(&b);
        let span = sure.then(|| span(a, b, half))??;
        return Some((n + part_of_day(&w[n..]), span));
    }

    let (n, a) = time_at(&w[lead..])?;
    let n = lead + n;
    let until = |u: &&str| UNTIL.contains(u) || *u == "and" && w[0] == "between";
    if w.get(n).is_some_and(until)
        && let Some((m, b)) = time_at(&w[n + 1..])
        && (from || alone(&a) || alone(&b))
        && let Some(span) = span(a, b, half)
    {
        let n = n + 1 + m;
        return Some((n + part_of_day(&w[n..]), span));
    }
    alone(&a).then(|| (n + part_of_day(&w[n..]), (settled(a, half), None)))
}

/// "9", "9 am", "9 o'clock", "noon" at the start of `w`.
fn time_at(w: &[&str]) -> Option<(usize, Written)> {
    let first = w.first()?;
    if matches!(*first, "noon" | "midday") {
        let noon = Written {
            hour: 12,
            minute: Some(0),
            half: Some(Half::Pm),
            zero: false,
        };
        return Some((1, noon));
    }
    let mut t = written(first.trim_start_matches('@'))?;
    let mut n = 1;
    if t.half.is_none() {
        (n, t.half) = half_after(w, n);
        if n == 1 && matches!(w.get(1), Some(&"o'clock" | &"o’clock" | &"oclock")) {
            n = 2;
        }
    }
    Some((n, t))
}

/// "am" or "pm" as the word `n`: how many words are read then, and which.
/// ("At 9 a friend comes" has none.)
fn half_after(w: &[&str], n: usize) -> (usize, Option<Half>) {
    let word = w.get(n).filter(|w| w.len() > 1);
    match word.and_then(|w| half_of(w)) {
        Some(half) => (n + 1, Some(half)),
        None => (n, None),
    }
}

/// How many words "in the evening" and "tonight" are, where they follow a
/// time. (The day they name is told by others: "tomorrow", or none.)
fn part_of_day(w: &[&str]) -> usize {
    match w {
        ["in", "the", "morning" | "afternoon" | "evening", ..] => 3,
        ["at", "night", ..] => 2,
        _ => 0,
    }
}

/// "am", "p.m."
fn half_of(word: &str) -> Option<Half> {
    match word.replace('.', "").as_str() {
        "am" | "a" => Some(Half::Am),
        "pm" | "p" => Some(Half::Pm),
        _ => None,
    }
}

/// "9", "9:30", "9.30", "9pm", "9:30am", "09:00", "21:00".
fn written(word: &str) -> Option<Written> {
    let end = word.find(|c: char| !c.is_ascii_digit());
    let (hour, rest) = word.split_at(end.unwrap_or(word.len()));
    let minute = rest
        .strip_prefix([':', '.'])
        .and_then(|m| m.get(..2))
        .filter(|m| m.chars().all(|c| c.is_ascii_digit()));
    let rest = minute.map_or(rest, |_| &rest[3..]);
    let half = if rest.is_empty() {
        None
    } else {
        Some(half_of(rest)?)
    };
    let zero = hour.len() == 2 && hour.starts_with('0');
    let hour = hour.parse().ok().filter(|h| hour.len() <= 2 && *h < 24)?;
    let minute = match minute {
        Some(m) => Some(m.parse().ok().filter(|m| *m < 60)?),
        None => None,
    };
    let fits = half.is_none() || (1..=12).contains(&hour);
    fits.then_some(Written {
        hour,
        minute,
        half,
        zero,
    })
}

/// The time that is meant. Without a word on it, a time from 7 to 11 is one
/// of the morning, and one from 12 to 6 one of the afternoon.
fn settled(t: Written, half: Option<Half>) -> Time {
    let as_written = t.half.is_none() && (t.zero || t.hour == 0 || t.hour > 12);
    let by_itself = match t.hour {
        7..=11 => Half::Am,
        _ => Half::Pm,
    };
    let hour = match t.half.or(half).unwrap_or(by_itself) {
        _ if as_written => t.hour,
        Half::Am => t.hour % 12,
        Half::Pm => t.hour % 12 + 12,
    };
    Time {
        hour,
        minute: t.minute.unwrap_or(0),
    }
}

/// "from 2 to 3 pm", "11 to 1", "14:00 to 15:30".
fn span(a: Written, b: Written, half: Option<Half>) -> Option<(Time, Option<Time>)> {
    let end = settled(b, half);
    let mut start = settled(a, half);
    if a.half.is_none() && b.half.is_some() {
        // In the same half of the day, if that fits.
        let with = |h| settled(Written { half: h, ..a }, half);
        let mut halves = [b.half, Some(Half::Am)].into_iter().map(with);
        start = halves.find(|s| *s < end)?;
    }
    let end = match end {
        end if end > start => end,
        // "9 to 5"
        end if b.half.is_none() && end.hour < 12 => Time {
            hour: end.hour + 12,
            ..end
        },
        _ => return None,
    };
    (end > start).then_some((start, Some(end)))
}

/// "for an hour", "for 30 minutes", "for half an hour" at the start of `w`:
/// how many words that is, and how many minutes.
fn length_at(w: &[&str]) -> Option<(usize, u32)> {
    let ["for", rest @ ..] = w else { return None };
    if let ["half", "an", "hour", ..] = rest {
        return Some((4, 30));
    }
    let [n, unit, ..] = rest else { return None };
    let n = u32::try_from(super::days::number(n)?).ok()?;
    let one = match *unit {
        "minute" | "minutes" | "min" | "mins" => 1,
        "hour" | "hours" | "hr" | "hrs" | "h" => 60,
        _ => return None,
    };
    Some((3, n * one))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn told(request: &str) -> Option<(String, String)> {
        let w = when(request)?;
        let end = w.end.map(|e| format!(" to {e}")).unwrap_or_default();
        Some((format!("{}{end}", w.start), w.rest))
    }

    #[test]
    fn a_time_is_found_and_taken_out_of_the_request() {
        for (request, time, rest) in [
            (
                "put Lunch with Sam in my calendar on Friday at 1 pm",
                "1:00 PM",
                "put Lunch with Sam in my calendar on Friday",
            ),
            (
                "add an event called Dentist tomorrow at 10 am",
                "10:00 AM",
                "add an event called Dentist tomorrow",
            ),
            ("dentist MONDAY, 9 am", "9:00 AM", "dentist MONDAY"),
            ("dentist at 9am on Monday", "9:00 AM", "dentist on Monday"),
            ("call Leo, 4:30pm tomorrow", "4:30 PM", "call Leo, tomorrow"),
            ("standup on Monday at 9:15", "9:15 AM", "standup on Monday"),
            ("Standup, 10.30 a.m., Monday", "10:30 AM", "Standup, Monday"),
            ("a call on Monday at 14:00", "2:00 PM", "a call on Monday"),
            ("a call on Monday 16:45", "4:45 PM", "a call on Monday"),
            ("the bus on Monday at 05:10", "5:10 AM", "the bus on Monday"),
            ("lunch on Friday at noon", "12:00 PM", "lunch on Friday"),
            ("lunch at 12 on Friday", "12:00 PM", "lunch on Friday"),
            ("lunch at 13 pm on Friday", "1:00 PM", "lunch on Friday"),
            ("flight at 12:20 am on May 3", "12:20 AM", "flight on May 3"),
            ("yoga on Monday @ 6", "6:00 PM", "yoga on Monday"),
            ("yoga on Monday @7", "7:00 AM", "yoga on Monday"),
            // Without a word on it.
            (
                "swimming on Saturday at 9",
                "9:00 AM",
                "swimming on Saturday",
            ),
            ("coffee tomorrow at 3 o'clock", "3:00 PM", "coffee tomorrow"),
            // The rest says which half of the day it is.
            (
                "dinner with Ana at 8 on Monday",
                "8:00 PM",
                "dinner with Ana on Monday",
            ),
            (
                "a run tomorrow morning at 6",
                "6:00 AM",
                "a run tomorrow morning",
            ),
            (
                "a call on Friday at 8 in the evening",
                "8:00 PM",
                "a call on Friday",
            ),
            (
                "a walk on Friday at 6 in the morning, by the lake",
                "6:00 AM",
                "a walk on Friday by the lake",
            ),
            // With an end.
            (
                "a meeting on Monday from 2 to 3 pm",
                "2:00 PM to 3:00 PM",
                "a meeting on Monday",
            ),
            (
                "a meeting on Monday, 11-1pm",
                "11:00 AM to 1:00 PM",
                "a meeting on Monday",
            ),
            (
                "a class 10am-11:30am on Monday",
                "10:00 AM to 11:30 AM",
                "a class on Monday",
            ),
            (
                "work on Monday from 9 to 5",
                "9:00 AM to 5:00 PM",
                "work on Monday",
            ),
            (
                "a talk on Monday, 14:00 – 15:30",
                "2:00 PM to 3:30 PM",
                "a talk on Monday",
            ),
            (
                "a visit between 3 and 4 on Monday",
                "3:00 PM to 4:00 PM",
                "a visit on Monday",
            ),
            (
                "brunch on Sunday from 10 am until noon",
                "10:00 AM to 12:00 PM",
                "brunch on Sunday",
            ),
            (
                "a call with Leo on Monday at 3 pm for 30 minutes",
                "3:00 PM to 3:30 PM",
                "a call with Leo on Monday",
            ),
            (
                "yoga for an hour at 7 am on Monday",
                "7:00 AM to 8:00 AM",
                "yoga on Monday",
            ),
            ("a nap at 2 for half an hour", "2:00 PM to 2:30 PM", "a nap"),
        ] {
            let told = told(request);
            let told = told.as_ref().map(|(t, r)| (t.as_str(), r.as_str()));
            assert_eq!(told, Some((time, rest)), "{request}");
        }
    }

    #[test]
    fn an_event_is_told_with_its_own_time_only() {
        let told = |said: &str, request| as_made(said.into(), request, None);
        let haircut = "I have a haircut on Tuesday, put it in my calendar";
        let short = "Haircut is in the calendar on December 29.";
        for time in ["02:00", "12:00 PM", "2:00 am"] {
            let said = format!("Haircut is in the calendar on December 29 at {time}.");
            assert_eq!(told(&said, haircut), short);
            // It was asked for.
            let request = "put a haircut in my calendar on Tuesday at 2";
            assert_eq!(told(&said, request), said);
        }
        for said in [
            short,
            "On December 29 you have Haircut at 09:00.",
            "Haircut is in the calendar on December 29 at Luigi's.",
        ] {
            assert_eq!(told(said, haircut), said);
        }
        // It was set.
        let told = |said: &str, request| as_made(said.into(), request, when(request).as_ref());
        let swim = "add Swimming to my calendar on Saturday at 9";
        let it_is = "Swimming is in the calendar on January 2";
        for (at, then) in [
            (".", ". It starts at 9:00 AM."),
            (" at 02:00.", ". It starts at 9:00 AM."),
            (" at 9:00 AM.", " at 9:00 AM."),
            (" at 09:00.", " at 09:00."),
        ] {
            assert_eq!(
                told(&format!("{it_is}{at}"), swim),
                format!("{it_is}{then}")
            );
        }
        let class = "add Swimming to my calendar on Saturday from 9 to 10:30";
        let want = format!("{it_is}. It is from 9:00 AM to 10:30 AM.");
        assert_eq!(told(&format!("{it_is}."), class), want);
    }

    #[test]
    fn what_names_no_time_or_two_stays_as_it_is() {
        for request in [
            "",
            "put the vet in my calendar for Wednesday",
            "add Rent to my calendar on the 3rd",
            "a trip from January 5 to January 8",
            "a checkup in 2 weeks",
            "a meeting with 3 people on Monday",
            "Apollo 13 on Friday",
            "look at 3 houses and at 5 cars",
            // Which of them?
            "move lunch from 1 pm to 2 pm and dinner to 7 pm",
            "the 3 pm meeting, move it to 4 pm",
            // What it is called.
            "add an event called \"Dinner at 8\" on Friday",
            "add “9 to 5” to my calendar on Friday",
            "call the plumber on Monday before noon",
            "send the report by 5 pm on Friday",
            // No such time.
            "lunch at 25:00",
            "lunch at 9:75",
            // Not on one day.
            "a party on Friday from 10 pm to 2 am",
            "a party on Friday at 11 pm for 3 hours",
        ] {
            assert_eq!(told(request), None, "{request}");
        }
    }
}

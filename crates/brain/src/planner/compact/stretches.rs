//! How long something took, all together: "Total years of full-time work".
//!
//! The small model copies well, and is good at yes or no. It is bad at sums of
//! years: asked for the total, it was wrong for nearly every CV. So the
//! stretches of time in a text are found here, each with what the text says
//! about it. The model only says which of them count, and they are added up
//! here.

use std::sync::LazyLock;

use deskmage_core::firewall::normalize::label_key;
use regex::Regex;

use super::form::{Field, Takes};
use super::one_line;
use crate::planner::{Reply, Turn};
use crate::task::days::{Day, month_of};

/// More are no list of jobs or homes.
const MOST: usize = 24;
const MAX_ABOUT: usize = 240;
/// So many lines after its dates can be about a stretch.
const LINES: usize = 5;

/// A month, counted from the year 0.
type Month = u32;

const DATE: &str = r"(?:\d{1,2}\s+)?(?:(MONTHS)[a-z]*\.?,?\s+|(\d{1,2})[/.])?((?:19|20)\d\d)";
const OPEN: &str = r"present|now|today|current|currently|date|ongoing";
static DATES: LazyLock<Regex> = LazyLock::new(|| of(DATE));
static SPANS: LazyLock<Regex> = LazyLock::new(|| {
    of(&format!(
        r"(?:{DATE}\s*(?:-|–|—|\bto\b|\buntil\b|\btill\b)\s*(?:the\s+)?(?:{DATE}\b|({OPEN})\b)|since\s+{DATE}\b)"
    ))
});

#[allow(clippy::expect_used)] // Both are tried in a test.
fn of(pattern: &str) -> Regex {
    let months = "jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec";
    let pattern = format!(r"(?i)\b{}", pattern.replace("MONTHS", months));
    Regex::new(&pattern).expect("a pattern of ours")
}

/// The month that the groups of [`DATE`] say, the first of which is `n`.
fn month(c: &regex::Captures, n: usize) -> Option<Month> {
    let year: u32 = c.get(n + 2)?.as_str().parse().ok()?;
    let named = c.get(n).and_then(|m| month_of(m.as_str()));
    let counted = c.get(n + 1).and_then(|m| m.as_str().parse().ok());
    let of_year = match (named, counted) {
        (Some(m), _) => u32::try_from(m).ok()?,
        (_, Some(m @ 1..=12)) => m - 1,
        (_, Some(_)) => return None,
        _ => 0,
    };
    Some(year * 12 + of_year)
}

/// A stretch of time that a text names.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Stretch {
    from: Month,
    to: Month,
    /// As in the text: "January 2019 to present".
    said: String,
    /// The lines about it.
    about: String,
}

/// What a field wants to know how long.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unit {
    Years,
    Months,
}

/// The stretches of a text, for a field that asks how long.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stretches {
    all: Vec<Stretch>,
    unit: Unit,
    /// Which of them count, as far as the model has said so.
    counts: Vec<bool>,
}

fn unit(field: &Field) -> Option<Unit> {
    let words = format!(" {} ", label_key(&field.name));
    let has = |w: &str| words.contains(&format!(" {w} "));
    let age = has("old") || has("age") || has("notice");
    match () {
        () if field.takes != Takes::Number || age => None,
        () if has("years") => Some(Unit::Years),
        () if has("months") => Some(Unit::Months),
        () => None,
    }
}

/// Does `text` say itself how many? Then nothing is to be added up.
fn says_how_many(text: &str, unit: Unit) -> bool {
    let words: Vec<String> = text.split_whitespace().map(label_key).collect();
    let unit = match unit {
        Unit::Years => ["year", "years"],
        Unit::Months => ["month", "months"],
    };
    let number = |w: &str| w.chars().next().is_some_and(|c| c.is_ascii_digit());
    let said = |w: &[String]| number(&w[0]) && unit.contains(&&*w[1]);
    words.windows(2).any(said)
}

impl Stretches {
    /// Those in `text`, if `field` asks how long and nothing says it. What
    /// goes on ends when the field says ("Up to January 2027"), or `today`.
    pub fn of(field: &Field, text: &str, headings: &[String], today: Option<Day>) -> Option<Self> {
        let unit = unit(field)?;
        if says_how_many(text, unit) {
            return None;
        }
        let end = [&field.hint, &field.name].into_iter().find_map(|s| {
            let last = DATES.captures_iter(s).last()?;
            month(&last, 1)
        });
        let today = today.and_then(|d| Some(d.year * 12 + u32::try_from(d.month).ok()?));
        let all = found(text, headings, end.or(today)?);
        (1..=MOST).contains(&all.len()).then_some(Stretches {
            all,
            unit,
            counts: Vec::new(),
        })
    }

    pub const SYSTEM: &str = "You help to fill in a form. You get a field of the form, and the \
         parts of a text that name a stretch of time. Say for each part whether it counts for the \
         field: its number, a colon, and Yes or No.";

    /// The question which of them count, after an example of one.
    pub fn turns(&self, field: &Field) -> Vec<Turn> {
        const ASKED: &str = "Parts:\n\
            1. Big garden, River Street, Shared (May 2010 to May 2014)\n\
            2. Balcony, Hill Street, Her own (May 2014 to May 2015)\n\
            3. Small garden, Lake Street, Shared (May 2015 to May 2019)\n\n\
            Field: Years with a shared garden";
        let mut ask = String::from("Parts:\n");
        for (n, s) in (1..).zip(&self.all) {
            ask.push_str(&match s.about.is_empty() {
                true => format!("{n}. {}\n", s.said),
                false => format!("{n}. {} ({})\n", s.about, s.said),
            });
        }
        ask.push_str(&format!("\nField: {}", field.name));
        if !field.hint.is_empty() {
            ask.push_str(&format!(" ({})", field.hint));
        }
        let said = Reply {
            text: "1: Yes\n2: No\n3: Yes".into(),
            native: None,
        };
        vec![Turn::user(ASKED), Turn::Assistant(said), Turn::user(ask)]
    }

    pub fn grammar(&self) -> String {
        let line = |n: usize| format!("\"{n}: \" (\"Yes\" | \"No\")");
        let lines: Vec<String> = (1..=self.all.len()).map(line).collect();
        format!("root ::= {}\n", lines.join(" \"\\n\" "))
    }

    /// Takes in a line of the answer. `Some` once that was the last: how long
    /// those that count are together, or `None` if none does.
    pub fn line(&mut self, line: &str) -> Option<Option<String>> {
        let (n, said) = line.trim().split_once(':')?;
        if n.trim().parse() != Ok(self.counts.len() + 1) {
            return None;
        }
        self.counts.push(said.trim().eq_ignore_ascii_case("yes"));
        (self.counts.len() == self.all.len()).then(|| self.together())
    }

    /// Time that two of them share counts once. What is left of a year does
    /// not count.
    fn together(&self) -> Option<String> {
        let counted = self.all.iter().zip(&self.counts).filter(|(_, c)| **c);
        let mut counted: Vec<&Stretch> = counted.map(|(s, _)| s).collect();
        counted.sort_by_key(|s| s.from);
        let (mut months, mut until) = (0, 0);
        for s in &counted {
            months += s.to.saturating_sub(s.from.max(until));
            until = until.max(s.to);
        }
        let long = match self.unit {
            Unit::Years => months / 12,
            Unit::Months => months,
        };
        (!counted.is_empty()).then(|| long.to_string())
    }
}

/// The stretches in `text`, each with the lines about it.
fn found(text: &str, headings: &[String], end: Month) -> Vec<Stretch> {
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    let border = |l: &&str| l.is_empty() || headings.contains(&label_key(l));
    let borders: Vec<bool> = lines.iter().map(border).collect();
    // Which line each is in, and what that says about it.
    let mut all: Vec<(usize, Stretch)> = Vec::new();
    for (k, line) in lines.iter().enumerate() {
        let spans: Vec<regex::Captures> = SPANS.captures_iter(line).collect();
        let range = |i: usize| spans.get(i).and_then(|c| c.get(0)).map(|m| m.range());
        // "2019 to 2021: a job, 2021 to now: another", or the dates at the end?
        let first = range(0).map_or("", |r| &line[..r.start]);
        let dates_first = bare(first).is_empty();
        for (i, c) in spans.iter().enumerate() {
            let Some(here) = range(i) else { continue };
            let before = i.checked_sub(1).and_then(range).map_or(0, |r| r.end);
            let after = range(i + 1).map_or(line.len(), |r| r.start);
            let is_last = i + 1 == spans.len();
            let mut own = Vec::new();
            if !dates_first || i == 0 {
                own.push(bare(&line[before..here.start]));
            }
            if dates_first || is_last {
                own.push(bare(&line[here.end..after]));
            }
            own.retain(|o| o.chars().count() > 2);
            // "to present", or "since 2019".
            let open = c.get(7).is_some() || c.get(10).is_some();
            let to = if open { Some(end) } else { month(c, 4) };
            let (Some(from), Some(to)) = (month(c, 1).or(month(c, 8)), to) else {
                continue;
            };
            if from < to.min(end) {
                let stretch = Stretch {
                    from,
                    to: to.min(end),
                    said: line[here].to_string(),
                    about: own.join(", "),
                };
                all.push((k, stretch));
            }
        }
    }
    let mut rows: Vec<usize> = all.iter().map(|(k, _)| *k).collect();
    rows.dedup();
    let near = around(&borders, &rows);
    let with_lines = |(k, mut s): (usize, Stretch)| {
        let row = rows.iter().position(|r| *r == k)?;
        let (above, below) = near[row];
        let alone = !has_two(&lines[k]);
        let mut about: Vec<&str> = Vec::new();
        if alone {
            about.extend(&lines[k - above..k]);
        }
        let own = std::mem::take(&mut s.about);
        about.extend(Some(&*own).filter(|o| !o.is_empty()));
        if alone {
            about.extend(&lines[k + 1..=k + below]);
        }
        s.about = one_line(&about.join(", "), MAX_ABOUT);
        Some(s)
    };
    all.into_iter().filter_map(with_lines).collect()
}

fn has_two(line: &str) -> bool {
    SPANS.find_iter(line).nth(1).is_some()
}

/// `s` without what is only between it and the dates.
fn bare(s: &str) -> &str {
    let s = s.trim_matches(|c: char| c.is_whitespace() || ",;:-–—.|·".contains(c));
    // Of "(2019 to 2021)" and "Baker (2019 to 2021)" the bracket is left.
    let s = s.strip_prefix(')').unwrap_or(s);
    let s = s.strip_suffix('(').unwrap_or(s);
    s.trim()
}

/// How many of the lines above and below each of the `rows` are about it.
///
/// Entries of a list are all alike: a title, the dates, a place, or the dates
/// before the rest. Where that starts shows at the last of them, which ends
/// at a border: a heading, or an empty line.
fn around(borders: &[bool], rows: &[usize]) -> Vec<(usize, usize)> {
    let mut near: Vec<(usize, usize)> = Vec::new();
    for (i, k) in rows.iter().enumerate() {
        let from = i.checked_sub(1).map_or(0, |i| rows[i] + 1);
        let to = rows.get(i + 1).map_or(borders.len(), |n| *n);
        let above = (from..*k).rev().position(|i| borders[i]);
        let below = (k + 1..to).position(|i| borders[i]);
        let (above, below) = (above.unwrap_or(k - from), below.unwrap_or(to - k - 1));
        near.push((above, below));
    }
    // The lines between two that no border parts belong to both so far.
    let touch = |i: usize| rows[i] + near[i].1 + 1 == rows[i + 1];
    let shared: Vec<bool> = (0..rows.len().saturating_sub(1)).map(touch).collect();
    let between = (0..shared.len()).filter(|i| shared[*i]).map(|i| near[i].1);
    let Some(most) = between.clone().max() else {
        return near
            .into_iter()
            .map(|(a, b)| (a.min(LINES), b.min(LINES)))
            .collect();
    };
    let least = between.min().unwrap_or_default();
    // The end of the last says how many lines come after the dates.
    let last = (0..rows.len()).rev().find(|i| *i > 0 && shared[*i - 1]);
    let after = last.map_or(0, |i| near[i].1);
    let first = shared.iter().position(|s| *s).map_or(0, |i| near[i].0);
    let above = match least.checked_sub(after) {
        Some(above) => above.min(first),
        None => least.min(first),
    };
    let mut out = near.clone();
    for i in 0..rows.len() {
        let (joins, joined) = (i > 0 && shared[i - 1], shared.get(i) == Some(&true));
        if joins || joined {
            out[i].0 = above.min(near[i].0);
        }
        if joined {
            out[i].1 = near[i].1 - above;
        } else if joins {
            out[i].1 = near[i].1.min(most - above);
        }
    }
    let few = |(a, b): (usize, usize)| (a.min(LINES), b.min(LINES));
    out.into_iter().map(few).collect()
}

#[cfg(test)]
mod tests;

//! The days of a little month, by the month they are in.
//!
//! The first line of such a month begins with days of the one before, and its
//! last one ends with days of the one after. They are grey, which a list of
//! names does not tell: it has two buttons called "2". So the model is given
//! the grey ones with their month, "January 2".
//!
//! It also takes the number of the day it means for the day, whichever month
//! is shown: a birthday on March 14 went on December 14. Where a request names
//! the date, [`instead`] tells what to press for it, and [`on_to`] how to go
//! on from there.

use std::collections::HashMap;

use deskmage_core::snapshot::{Element, Role};

use super::{interactive, upward};
use crate::task::days::{Day, MONTHS, length, month_of};

/// How many elements before the first day the month's own name may be. The
/// weekdays are in between, and the numbers of the weeks.
const HEAD: usize = 60;
/// So many days of another month are shown at most.
const GREY: usize = 14;
/// How far from the month's name the buttons are that turn its page.
const BESIDE: usize = 8;

/// The month that a page is of, the year if it says that too, and the element
/// that does.
type Page = (usize, Option<u32>, usize);

/// A day, as its element shows it.
#[derive(Clone, Copy)]
pub struct Shown {
    month: usize,
    day: u32,
    page: Page,
}

impl Shown {
    /// Whether it is of another month than its page.
    pub fn grey(&self) -> bool {
        self.month != self.page.0
    }

    /// "January 2".
    pub fn name(&self) -> String {
        format!("{} {}", MONTHS[self.month], self.day)
    }

    /// Whether it is the `day` of the month that is `away` from its page's.
    fn is(&self, away: i64, day: u32) -> bool {
        let off = match (self.month + 12 - self.page.0) % 12 {
            11 => -1,
            n => n as i64,
        };
        (off, self.day) == (away, day)
    }
}

/// What to press instead of a day of the wrong month.
#[derive(Debug, PartialEq)]
pub enum Instead {
    /// The right one is on the same page.
    Day(usize),
    /// It is on another one.
    Turn(Paging),
}

/// How to get to the page with a day.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Paging {
    pub to: Day,
    pub button: usize,
    /// How often that is to be pressed.
    pub times: usize,
}

/// What is meant by a press on the element `i`, if that is a day with the
/// number of one of `dates`, but of another month.
pub fn instead(elements: &[Element], i: usize, today: Day, dates: &[Day]) -> Option<Instead> {
    let shown = days(elements);
    let pressed = *shown.get(&i)?;
    let mut same = dates.iter().filter(|d| d.day == pressed.day);
    let (to, None) = (same.next()?, same.next()) else {
        // Which of them?
        return None;
    };
    let away = away(elements, pressed.page, today, *to);
    if pressed.is(away, to.day) {
        return None;
    }
    let is_it = |(at, s): &(&usize, &Shown)| {
        let like_it = s.page == pressed.page && elements[**at].role == elements[i].role;
        like_it && s.is(away, to.day)
    };
    match shown.iter().filter(is_it).map(|(at, _)| *at).min() {
        Some(at) => Some(Instead::Day(at)),
        None => turn(elements, pressed.page, away, *to).map(Instead::Turn),
    }
}

/// How to go on to the page with the day `to`, if the only month that is
/// shown has another one.
pub fn on_to(elements: &[Element], today: Day, to: Day) -> Option<Paging> {
    let shown = days(elements);
    let page = shown.values().next()?.page;
    let away = away(elements, page, today, to);
    let there = shown.values().any(|s| s.page != page || s.is(away, to.day));
    if there {
        return None;
    }
    turn(elements, page, away, to)
}

/// How many months it is from a page to the one with the day `to`. A page that
/// does not say its year is of one that is told beside it. Else it is taken for
/// the one that is wanted, for one on the way there from today, or for the
/// nearest to today: on the way from January to November, July was taken for
/// the one before, and a concert went there.
fn away(elements: &[Element], (month, year, _): Page, today: Day, to: Day) -> i64 {
    let count = |year: u32, month: usize| i64::from(year) * 12 + month as i64;
    let (wanted, now) = (count(to.year, to.month), count(today.year, today.month));
    let on_the_way = now.min(wanted)..=now.max(wanted);
    let told = years(elements);
    let near = |told: &[u32]| {
        let years =
            (today.year - 1..=today.year + 1).filter(|y| told.is_empty() || told.contains(y));
        let all = years.map(|y| count(y, month));
        all.min_by_key(|n| (!on_the_way.contains(n), (n - now).abs()))
    };
    let shown = match year {
        Some(y) => count(y, month),
        None => match near(&told).filter(|_| !told.is_empty()) {
            Some(shown) => shown,
            None if month == to.month => wanted,
            None => near(&[]).unwrap_or(now),
        },
    };
    wanted - shown
}

/// The years that are told beside names of months: GNOME's Calendar has "June–July"
/// and "2027" over the weeks, and nothing but "July" over its little month.
fn years(elements: &[Element]) -> Vec<u32> {
    fn words(e: &Element) -> Vec<&str> {
        let all = e.label.split(|c: char| !c.is_alphanumeric());
        all.filter(|w| !w.is_empty()).collect()
    }
    let year = |w: &&str| w.parse().ok().filter(|_| w.len() == 4);
    let months = |e: &Element| {
        let words = words(e);
        !words.is_empty() && words.iter().all(|w| month_of(w).is_some())
    };
    let mut out = Vec::new();
    for (i, e) in elements.iter().enumerate() {
        let all: Option<Vec<u32>> = words(e).iter().map(year).collect();
        let beside = &elements[i.saturating_sub(1)..(i + 2).min(elements.len())];
        if beside.iter().any(months) {
            out.extend(all.unwrap_or_default());
        }
    }
    out
}

fn turn(elements: &[Element], page: Page, away: i64, to: Day) -> Option<Paging> {
    let times = usize::try_from(away.abs()).ok()?;
    let button = turns(elements, page.2, away > 0)?;
    (1..=12)
        .contains(&times)
        .then_some(Paging { to, button, times })
}

/// The button that shows the next month, or the one before: by its name, or
/// it has none and is right beside the month's.
fn turns(elements: &[Element], head: usize, next: bool) -> Option<usize> {
    let button = |i: &usize| elements[*i].role == Role::Button;
    let label = |i: usize| elements[i].label.trim().to_lowercase();
    let around = head.saturating_sub(BESIDE)..(head + BESIDE).min(elements.len());
    let words: &[&str] = if next {
        &["next month", "next"]
    } else {
        &["previous month", "previous", "last month"]
    };
    let named = |w: &&str| around.clone().filter(button).find(|&i| label(i) == **w);
    if let Some(i) = words.iter().find_map(named) {
        return Some(i);
    }
    // The name may be a button itself, or be written on one.
    let of_the_month = |i: usize| i == head || shown_on(&elements[i].label).is_some();
    let beside = |all: &mut dyn Iterator<Item = usize>| {
        all.filter(button)
            .find(|&i| !of_the_month(i))
            .filter(|&i| label(i).is_empty())
    };
    let before = beside(&mut (around.start..head).rev())?;
    let after = beside(&mut (head + 1..around.end))?;
    Some(if next { after } else { before })
}

/// A number, and the elements that are called so: a button in a cell is one
/// day.
type Seen = (u32, Vec<usize>);

/// The days of each month that is shown, by their place in `elements`.
pub fn days(elements: &[Element]) -> HashMap<usize, Shown> {
    let mut out = HashMap::new();
    let mut seen: Vec<Seen> = Vec::new();
    for (i, e) in elements.iter().enumerate() {
        if !interactive(&e.role) && e.role != Role::Cell {
            continue;
        }
        let label = e.label.trim();
        let number = label.parse().ok().filter(|_| label.len() <= 2);
        let Some(day) = number.filter(|d| (1..=31).contains(d)) else {
            name(elements, &seen, &mut out);
            seen.clear();
            continue;
        };
        match seen.last_mut() {
            Some((last, all)) if *last == day && upward(elements, i).any(|a| all.contains(&a)) => {
                all.push(i);
            }
            _ => seen.push((day, vec![i])),
        }
    }
    name(elements, &seen, &mut out);
    out
}

/// Names the days `seen` one after the other, if they are those of a month.
fn name(elements: &[Element], seen: &[Seen], out: &mut HashMap<usize, Shown>) {
    let count = |days: &[Seen], from: u32| {
        let next = days.iter().zip(from..);
        next.take_while(|((day, _), n)| day == n).count()
    };
    let Some(first) = seen.iter().position(|(day, _)| *day == 1) else {
        return;
    };
    let (before, rest) = seen.split_at(first);
    let (own, after) = rest.split_at(count(rest, 1));
    let whole = |days: &[Seen], from: u32| days.len() <= GREY && count(days, from) == days.len();
    let ends = before.last().is_none_or(|(day, _)| *day >= 28);
    if !ends || !whole(before, before.first().map_or(1, |b| b.0)) || !whole(after, 1) {
        return;
    }
    let start = seen[0].1[0];
    let mut head = elements[..start].iter().enumerate().rev().take(HEAD);
    let page = head.find_map(|(i, e)| shown_on(&e.label).map(|(m, y)| (m, y, i)));
    let Some(page @ (month, year, _)) = page else {
        return;
    };
    // One of a leap year, and one of another.
    let years = year.map_or([2027, 2028], |y| [y, y]);
    if !years
        .map(|y| length(month, y) as usize)
        .contains(&own.len())
    {
        return;
    }
    for (days, month) in [
        (before, (month + 11) % 12),
        (own, month),
        (after, (month + 1) % 12),
    ] {
        for (day, all) in days {
            let shown = Shown {
                month,
                day: *day,
                page,
            };
            out.extend(all.iter().map(|i| (*i, shown)));
        }
    }
}

/// The month that "December" or "December 2026" is the name of, and the year.
fn shown_on(label: &str) -> Option<(usize, Option<u32>)> {
    let words = label.split(|c: char| !c.is_alphanumeric());
    let words: Vec<&str> = words.filter(|w| !w.is_empty()).collect();
    let year = |w: &str| w.parse().ok().filter(|_| w.len() == 4);
    match words.as_slice() {
        [month] => Some((month_of(month)?, None)),
        [month, y] if year(y).is_some() => Some((month_of(month)?, year(y))),
        [y, month] if year(y).is_some() => Some((month_of(month)?, year(y))),
        _ => None,
    }
}

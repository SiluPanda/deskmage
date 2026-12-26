//! The days of a little month, by the month they are in.
//!
//! The first line of such a month begins with days of the one before, and its
//! last one ends with days of the one after. They are grey, which a list of
//! names does not tell: it has two buttons called "2". So the model is given
//! the grey ones with their month, "January 2".

use std::collections::HashMap;

use deskmage_core::snapshot::{Element, Role};

use super::{interactive, upward};
use crate::task::days::{MONTHS, length, month_of};

/// How many elements before the first day the month's own name may be. The
/// weekdays are in between, and the numbers of the weeks.
const HEAD: usize = 60;
/// So many days of another month are shown at most.
const GREY: usize = 14;

/// A day, as the element says it.
pub struct Day {
    /// "January 2".
    pub name: String,
    /// It is of another month than the one that is shown.
    pub grey: bool,
}

/// A number, and the elements that are called so: a button in a cell is one
/// day.
type Seen = (u32, Vec<usize>);

/// The days of each month that is shown, by their place in `elements`.
pub fn days(elements: &[Element]) -> HashMap<usize, Day> {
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
fn name(elements: &[Element], seen: &[Seen], out: &mut HashMap<usize, Day>) {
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
    let head = elements[..start].iter().rev().take(HEAD);
    let Some(month) = head.into_iter().find_map(|e| shown(&e.label)) else {
        return;
    };
    // One of a leap year, and one of another.
    if ![2027, 2028]
        .map(|y| length(month, y) as usize)
        .contains(&own.len())
    {
        return;
    }
    for (days, month, grey) in [
        (before, (month + 11) % 12, true),
        (own, month, false),
        (after, (month + 1) % 12, true),
    ] {
        for (day, all) in days {
            for i in all {
                let name = format!("{} {day}", MONTHS[month]);
                out.insert(*i, Day { name, grey });
            }
        }
    }
}

/// The month that "December" or "December 2026" is the name of.
fn shown(label: &str) -> Option<usize> {
    let words = label.split(|c: char| !c.is_alphanumeric());
    let words: Vec<&str> = words.filter(|w| !w.is_empty()).collect();
    let year = |w: &str| w.len() == 4 && w.parse::<u32>().is_ok();
    match words.as_slice() {
        [month] => month_of(month),
        [month, y] | [y, month] if year(y) => month_of(month),
        _ => None,
    }
}

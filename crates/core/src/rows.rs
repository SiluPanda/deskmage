//! Which one of several it is.
//!
//! Each row of a list may have a “Delete”, and they are all called the same. What
//! tells one from the others is what its row says. A list may change while a step
//! is planned or approved. And many a list makes only as many rows as there is
//! room for: these stay where they are then, the same objects as before, and show
//! other things. So a button is the one that was meant only as long as its row
//! says what it did.

use std::collections::HashMap;

use crate::firewall::normalize::label_key;
use crate::menus::InTree;
use crate::snapshot::Role;
use crate::under::{is_a_window, takes_clicks};

/// So much of what is beside something tells well enough which one it is.
const ENOUGH: usize = 6;

/// What is beside something that is not the only one of its name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Beside {
    /// All that has a name in its row. Where the app tells of no rows, all that
    /// comes between the one before it and the one after it.
    pub row: Vec<usize>,
    /// Some of that, which not each row has: first what is next to it.
    pub telling: Vec<usize>,
}

/// How well does the name of something of this role tell whose row it is in? That
/// of a button tells what it does, and that of a row may be all that is in it.
fn tells(role: &Role) -> u8 {
    match role {
        Role::StaticText | Role::Heading | Role::Link | Role::Image | Role::Cell => 0,
        r if !takes_clicks(r) => 1,
        _ => 2,
    }
}

/// What is beside the element at `i`, if there are others with its role and name
/// in the same list, one in each row of it. Only what is `here` counts.
pub fn beside(all: &[impl InTree], i: usize, here: impl Fn(usize) -> bool) -> Option<Beside> {
    let up = |k: usize| all[k].parent().map(|p| p as usize).filter(|p| *p < k);
    let name = label_key(all[i].label());
    let like = |k: &usize| {
        let (k, e) = (*k, &all[*k]);
        k != i && e.role() == all[i].role() && here(k) && label_key(e.label()) == name
    };
    // What both are in. The rows of a list are all made the same way.
    let list_with = |k: usize| {
        let (mut a, mut b) = (i, k);
        loop {
            match (up(a), up(b)) {
                (a, b) if a == b => return Some(a),
                (Some(x), Some(y)) if all[x].role() == all[y].role() => (a, b) = (x, y),
                _ => return None,
            }
        }
    };
    let like = (0..all.len()).filter(like);
    let others: Vec<_> = like.filter_map(|k| Some((k, list_with(k)?))).collect();
    let list = others.iter().map(|(_, list)| *list).max()?;
    // What each one is in, of all that is right in the list.
    let mut tops: Vec<Option<usize>> = Vec::with_capacity(all.len());
    for k in 0..all.len() {
        tops.push(match up(k) {
            at if at == list => Some(k),
            at => at.and_then(|p| tops[p]),
        });
    }
    let own = tops[i]?;
    let others: Vec<usize> = others
        .iter()
        .filter(|(_, l)| *l == list)
        .filter_map(|(k, _)| tops[*k])
        .collect();

    let name_of = |k: usize| Some((all[k].role(), label_key(all[k].label())));
    let names: Vec<Option<(&Role, String)>> = (0..all.len())
        .map(|k| name_of(k).filter(|(_, name)| here(k) && !name.is_empty()))
        .collect();
    let mut times: HashMap<&(&Role, String), usize> = HashMap::new();
    for name in names.iter().flatten() {
        *times.entry(name).or_default() += 1;
    }
    let in_it = |is_its: &dyn Fn(usize) -> bool| -> Beside {
        let its = |k: &usize| *k != i && names[*k].is_some() && tops[*k].is_some_and(is_its);
        let row: Vec<usize> = (0..all.len()).filter(its).collect();
        let not_in_each = |k: &usize| {
            let times = names[*k].as_ref().and_then(|name| times.get(name));
            times.is_some_and(|n| *n <= others.len())
        };
        let mut telling: Vec<usize> = row.iter().copied().filter(not_in_each).collect();
        let texts = telling.iter().any(|k| tells(all[*k].role()) == 0);
        telling.retain(|k| !texts || tells(all[*k].role()) == 0);
        let far = |k: &usize| (tops[*k].unwrap_or(own).abs_diff(own), k.abs_diff(i));
        telling.sort_by_key(far);
        // The first before it and the first after it, then the second ones.
        let (mut before, mut after) = (0, 0);
        let mut telling: Vec<(usize, usize)> = telling
            .into_iter()
            .map(|k| {
                let nth = if k < i { &mut before } else { &mut after };
                *nth += 1;
                (*nth, k)
            })
            .collect();
        telling.sort_by_key(|(nth, _)| *nth);
        telling.truncate(ENOUGH);
        Beside {
            row,
            telling: telling.into_iter().map(|(_, k)| k).collect(),
        }
    };
    let its = in_it(&|top| top == own);
    if !its.telling.is_empty() {
        return Some(its);
    }
    let last = others.iter().filter(|o| **o < own).max().copied();
    let next = others.iter().filter(|o| **o > own).min().copied();
    Some(in_it(&|top| {
        last.is_none_or(|o| top > o) && next.is_none_or(|o| top < o)
    }))
}

/// The last heading before the element at `i`, in the same page or else window:
/// what a button that is the only one of its name may be about.
pub fn heading_over(all: &[impl InTree], i: usize) -> Option<usize> {
    let up = |k: usize| all[k].parent().map(|p| p as usize).filter(|p| *p < k);
    let top_of = |k: usize| {
        let around = || std::iter::successors(up(k), |k| up(*k));
        let first = |is: fn(&Role) -> bool| around().find(|k| is(all[*k].role()));
        first(|r| *r == Role::WebArea).or_else(|| first(is_a_window))
    };
    let top = top_of(i)?;
    (0..i).rev().find(|k| {
        let named = || !label_key(all[*k].label()).is_empty();
        *all[*k].role() == Role::Heading && named() && top_of(*k) == Some(top)
    })
}

/// A name without the numbers in it.
fn but_for_numbers(name: &str) -> String {
    let letters: String = label_key(name)
        .chars()
        .filter(|c| !c.is_numeric())
        .collect();
    let words: Vec<&str> = letters.split_whitespace().collect();
    words.join(" ")
}

/// What stands with a number that goes on by itself.
const RUNS: &str = "s sec secs second seconds sek sekunden seg segundos min mins minute minutes \
                    minuten minutos h hr hrs hour hours ago left remaining b bytes kb mb gb tb kib \
                    mib gib";

/// How far a clock may have gone on while a step was planned.
const SOON: u64 = 5;

/// Does a name have a number that goes on by itself, as that of a download or of
/// a clock? That of an order or of a day does not.
pub fn may_go_on(name: &str) -> bool {
    let low = name.to_lowercase();
    let is_unit = |w: &str| RUNS.split_whitespace().any(|unit| unit == w);
    let has_unit = low.split(|c: char| !c.is_alphabetic()).any(is_unit);
    name.contains(|c: char| c.is_ascii_digit())
        && (has_unit || name.contains('%') || is_clock(name))
}

fn is_clock(name: &str) -> bool {
    let around = |(i, _): (usize, &str)| {
        name[..i].ends_with(|c: char| c.is_ascii_digit())
            && name[i + 1..].starts_with(|c: char| c.is_ascii_digit())
    };
    name.match_indices(':').any(around)
}

/// Is it only such a number that went on?
pub fn went_on(was: &str, is: &str) -> bool {
    if !may_go_on(was) || !may_go_on(is) || but_for_numbers(was) != but_for_numbers(is) {
        return false;
    }
    if !is_clock(was) {
        return true;
    }
    // "0:59" goes on to "1:01", and "11:40" is no later "12:03".
    let all = |name: &str| {
        let numbers = name.split(|c: char| !c.is_ascii_digit());
        let numbers = numbers.filter_map(|n| n.parse::<u64>().ok());
        numbers.fold(0u64, |all, n| all.wrapping_mul(60).wrapping_add(n))
    };
    all(was).abs_diff(all(is)) <= SOON
}

/// Does a name say something by its letters, and not only by a number?
pub fn has_letters(name: &str) -> bool {
    !but_for_numbers(name).is_empty()
}

#[cfg(test)]
mod tests;

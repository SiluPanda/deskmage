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
//!
//! On a page with all weeks of a month, GNOME's Calendar up to 47 lists the
//! days of a week and then its events, with no word on which day each of them
//! is. That is to be seen only. [`events`] tells it.

use std::collections::{HashMap, HashSet};

use deskmage_core::geometry::Rect;
use deskmage_core::snapshot::{Element, Role};

use super::{interactive, upward};
use crate::task::days::{Day, MONTHS, begins_a_weekday, length, month_of};
use crate::task::hours;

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

/// How far from the edge of its days an event begins or ends that goes on in
/// another week: its box is cut off there at a slant.
const SLANT: std::ops::Range<f64> = 16.0..32.0;
/// An event for whole days is no higher than this. What holds all events is.
const HIGH: f64 = 48.0;

/// The days of one line of a page of weeks.
struct Week {
    days: [(usize, u32); 7],
    /// Where each of them is.
    columns: [Rect; 7],
}

/// An event, or the part of one that is in one week.
struct Part {
    /// The element with its name.
    i: usize,
    /// The week, and the first and the last day in it.
    week: usize,
    from: usize,
    to: usize,
    /// Whether it began before, and whether it goes on.
    began: bool,
    goes_on: bool,
}

/// On which day each event is, by the element with its name: "Tuesday January
/// 5", as the list beside it would say. Of GNOME's Calendar up to 47, whose
/// events since then say it themselves.
pub fn events(elements: &[Element]) -> HashMap<usize, String> {
    if !is_its_own_app(elements) {
        return HashMap::new();
    }
    let weeks = weeks(elements);
    let Some(named) = months_of(elements, &weeks) else {
        return HashMap::new();
    };
    let day = |week: usize, n: usize| {
        let month = MONTHS[named[week][n]];
        let weekday = weekday(elements, &weeks[week].columns[n]);
        let weekday = weekday.map_or(String::new(), |w| format!("{w} "));
        format!("{weekday}{month} {}", weeks[week].days[n].1)
    };
    let parts = parts(elements, &weeks);
    let follows = |a: &Part, b: &Part| {
        let name = |p: &Part| elements[p.i].label.trim();
        a.goes_on && b.began && b.week == a.week + 1 && name(a) == name(b)
    };
    let tell = |p: &Part| {
        let (mut first, mut last) = (p, p);
        while let Some(before) = parts.iter().find(|b| follows(b, first)) {
            first = before;
        }
        while let Some(after) = parts.iter().find(|a| follows(last, a)) {
            last = after;
        }
        let (from, to) = (day(first.week, first.from), day(last.week, last.to));
        match (first.began, last.goes_on) {
            (false, false) if from == to => from,
            (false, false) => format!("{from} – {to}"),
            (true, false) => format!("until {to}"),
            (false, true) => format!("from {from} on"),
            (true, true) => format!("before {from} until after {to}"),
        }
    };
    parts.iter().map(|p| (p.i, tell(p))).collect()
}

/// Whether this is GNOME's Calendar. A calendar in a web page can have such a
/// button, too, and has its days in another way.
fn is_its_own_app(elements: &[Element]) -> bool {
    let add = |e: &Element| e.role == Role::Button && e.label.trim() == "Add Event";
    let is_a_page = |e: &Element| e.role == Role::WebArea;
    elements.iter().any(add) && !elements.iter().any(is_a_page)
}

/// What lies behind the head of that page. Once it was turned, one more week is
/// kept there, and what is on it still says that it is on the screen: without a
/// day, and where nothing of it can be pressed.
pub fn behind_the_head(elements: &[Element]) -> HashSet<usize> {
    let weeks = match is_its_own_app(elements) {
        true => weeks(elements),
        false => Vec::new(),
    };
    let way = |i: usize| upward(elements, i).collect::<Vec<usize>>();
    let [first, second, ..] = weeks.as_slice() else {
        return HashSet::new();
    };
    let other = way(second.days[0].0);
    let around_both = way(first.days[0].0).into_iter().find(|a| other.contains(a));
    let Some(page) = around_both else {
        return HashSet::new();
    };
    // The line of the page that something is in.
    let line = |i: usize| {
        let way = way(i);
        let n = way.iter().position(|a| *a == page)?;
        Some(way[n.checked_sub(1)?])
    };
    let shown: Vec<usize> = weeks.iter().filter_map(|w| line(w.days[0].0)).collect();
    let size = |i: usize| (elements[i].frame.w, elements[i].frame.h);
    let is_a_week = |l: usize| {
        let ((w, h), (wide, high)) = (size(l), size(shown[0]));
        (w - wide).abs() <= 3.0 && (h - high).abs() <= 3.0
    };
    let hidden = |i: &usize| line(*i).is_some_and(|l| !shown.contains(&l) && is_a_week(l));
    (0..elements.len()).filter(hidden).collect()
}

/// The texts with the numbers of seven days, side by side.
fn weeks(elements: &[Element]) -> Vec<Week> {
    let number = |e: &Element| {
        let label = e.label.trim();
        let day = label.parse().ok().filter(|_| label.len() <= 2);
        day.filter(|d| e.role == Role::StaticText && (1..=31).contains(d))
    };
    let pressed = |i: usize| upward(elements, i).any(|a| interactive(&elements[a].role));
    let days = elements.iter().enumerate();
    let days: Vec<(usize, u32)> = days
        .filter_map(|(i, e)| Some((i, number(e)?)))
        .filter(|(i, _)| !pressed(*i))
        .collect();
    let in_line = |a: usize, b: usize| {
        let (a, b) = (elements[a].frame, elements[b].frame);
        (a.y - b.y).abs() <= 2.0 && a.max_x() <= b.x
    };
    let after = |a: u32, b: u32| b == a + 1 || a >= 28 && b == 1;
    let mut out: Vec<Week> = Vec::new();
    let mut at = 0;
    while let Some(Ok(seven)) = days.get(at..at + 7).map(<[(usize, u32); 7]>::try_from) {
        let whole = seven
            .windows(2)
            .all(|w| in_line(w[0].0, w[1].0) && after(w[0].1, w[1].1));
        let goes_on = out.last().is_none_or(|w| after(w.days[6].1, seven[0].1));
        if whole && goes_on {
            let columns = columns(elements, &seven.map(|(i, _)| i));
            out.push(Week {
                days: seven,
                columns,
            });
            at += 7;
        } else {
            // The numbers of the weeks may stand before them, and an event can
            // be called "30".
            at += 1;
        }
    }
    out
}

/// The part of a line that each of seven numbers in it has for itself: what is
/// around it, and not around the others.
fn columns(elements: &[Element], seven: &[usize; 7]) -> [Rect; 7] {
    seven.map(|i| {
        let others = || seven.iter().filter(move |o| **o != i);
        let shared = |a: usize| others().any(|o| upward(elements, *o).any(|b| b == a));
        let own = upward(elements, i).take_while(|a| !shared(*a)).last();
        elements[own.unwrap_or(i)].frame
    })
}

/// The month of each day. Beside the first of a month stands its name, and over
/// a single week those that it is in.
fn months_of(elements: &[Element], weeks: &[Week]) -> Option<Vec<[usize; 7]>> {
    let all: Vec<(usize, u32)> = weeks.iter().flat_map(|w| w.days).collect();
    let beside = |i: usize| {
        let same = |e: &&Element| e.parent.is_some() && e.parent == elements[i].parent;
        elements
            .iter()
            .filter(same)
            .find_map(|e| month_of(e.label.trim()))
    };
    let over = || {
        let months = |e: &Element| {
            let words = e.label.split(|c: char| !c.is_alphanumeric());
            let words: Option<Vec<usize>> = words.filter(|w| !w.is_empty()).map(month_of).collect();
            words?.first().copied()
        };
        // Not the one of the little month, which is a button.
        let free = |i: usize| !upward(elements, i).any(|a| interactive(&elements[a].role));
        let text =
            |(i, e): (usize, &Element)| months(e).filter(|_| e.role == Role::StaticText && free(i));
        elements.iter().enumerate().find_map(text)
    };
    let named = all
        .iter()
        .enumerate()
        .find_map(|(n, (i, day))| Some((n, beside(*i).filter(|_| *day == 1)?)));
    let begins = |upto: usize| all[1..=upto].iter().filter(|(_, d)| *d == 1).count();
    let first = match named {
        Some((n, month)) => month + 12 - begins(n).min(12),
        None if weeks.len() == 1 => over()?,
        None => return None,
    };
    let mut month = first % 12;
    let mut out = Vec::new();
    for (w, week) in weeks.iter().enumerate() {
        out.push([0; 7]);
        for (n, (_, day)) in week.days.iter().enumerate() {
            if *day == 1 && (w, n) != (0, 0) {
                month = (month + 1) % 12;
            }
            out[w][n] = month;
        }
    }
    Some(out)
}

/// The weekday over a column: "TUE".
fn weekday(elements: &[Element], column: &Rect) -> Option<&'static str> {
    let over = |e: &&Element| e.role == Role::StaticText && e.frame.y < column.y + column.h;
    let heads = elements.iter().filter(over).filter_map(|e| {
        let day = begins_a_weekday(e.label.trim())?;
        covers(&e.frame, column).then_some((e.frame.y, day))
    });
    heads.max_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, day)| day)
}

/// Whether `a` is over `column` from left to right, by half of the narrower one.
fn covers(a: &Rect, column: &Rect) -> bool {
    let shared = a.max_x().min(column.max_x()) - a.x.max(column.x);
    shared > 0.0 && shared >= 0.5 * a.w.min(column.w)
}

/// The events below the days of each week.
fn parts(elements: &[Element], weeks: &[Week]) -> Vec<Part> {
    let of_a_day = |i: usize| {
        let days = weeks.iter().flat_map(|w| w.days);
        let mut boxes = days.map(|(d, _)| elements[d].parent);
        elements[i].parent.is_some() && boxes.any(|b| b == elements[i].parent)
    };
    let part = |(i, e): (usize, &Element)| {
        let text = e.label.trim();
        if e.role != Role::StaticText || text.is_empty() || hours::shown(text).is_some() {
            return None;
        }
        let around = &elements[e.parent? as usize].frame;
        let below = |w: &Week| elements[w.days[0].0].frame.max_y() <= around.y + 1.0;
        let week = weeks.iter().rposition(below)?;
        let columns = &weeks[week].columns;
        let mut on = (0..7).filter(|n| covers(around, &columns[*n]));
        let from = on.next()?;
        let to = on.next_back().unwrap_or(from);
        if of_a_day(i) || !is_its_own(elements, i, columns) {
            return None;
        }
        let (left, right) = (columns[from].x, columns[to].max_x());
        Some(Part {
            i,
            week,
            from,
            to,
            began: from == 0 && SLANT.contains(&(around.x - left)),
            goes_on: to == 6 && SLANT.contains(&(right - around.max_x())),
        })
    };
    elements.iter().enumerate().filter_map(part).collect()
}

/// Whether the text `i` is written on an event itself, and not on a button, in
/// a form over the page or in the small window that a press on an event opens.
fn is_its_own(elements: &[Element], i: usize, columns: &[Rect; 7]) -> bool {
    let all = columns[6].max_x() - columns[0].x;
    let mut inner = &elements[i];
    for (n, a) in upward(elements, i).skip(1).enumerate() {
        let outer = &elements[a];
        if interactive(&outer.role) || outer.role == Role::Dialog {
            return false;
        }
        if outer.frame.w > all - 2.0 * SLANT.end && outer.frame.h > HIGH {
            return n > 0;
        }
        let (around, own) = (&outer.frame, &inner.frame);
        let beside = own.x < around.x - 2.0 || own.max_x() > around.max_x() + 2.0;
        if beside || own.y < around.y - 2.0 || own.max_y() > around.max_y() + 2.0 {
            return false;
        }
        inner = outer;
    }
    false
}

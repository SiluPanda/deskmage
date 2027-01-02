//! Controls that hold a value and are no text field: a box to tick, a list to
//! choose from, a date that is written in parts, a slider. Apps offer to set a
//! value there and say that they did, and nothing of it arrives. So it is done
//! as a person does it: the box is pressed, the list opened and its entry
//! pressed, each part of a date typed, the slider moved with the arrow keys.
//! Then it is read again.

use std::collections::HashSet;

use super::*;
use crate::texts;

/// How long an app may take to open a list, to close it, and to show what was
/// chosen or typed.
const OPENS_WITHIN: Duration = Duration::from_secs(2);
const CLOSES_WITHIN: Duration = Duration::from_millis(500);
/// A menu closes by itself, but on a Mac that takes more than half a second.
/// Pressed again by then, it would open anew and take the next click.
const MENU_CLOSES_WITHIN: Duration = Duration::from_secs(2);
pub(super) const SHOWS_WITHIN: Duration = Duration::from_secs(1);
/// The same for a box with a text in it, if it said that it took one.
const TAKES_WITHIN: Duration = Duration::from_millis(500);
/// And for the half of the day by its number, before its letter is tried.
const HALF_WITHIN: Duration = Duration::from_millis(300);
/// For the effect of arrow keys on a slider, which a busy page tells late.
const MOVES_WITHIN: Duration = Duration::from_secs(2);
/// For that of the first of them. A page may be busy with the focus till then.
const STARTS_WITHIN: Duration = Duration::from_secs(5);
/// For a look at all of an app, with what one has to scroll to.
const LOOKS_WITHIN: Duration = Duration::from_secs(5);

fn not_taken(why: &str) -> StepError {
    PlatformError::NotTaken(why.into()).into()
}

/// A stand-in for what the engine found by itself.
pub(super) fn found(source: ElementSource, live: LiveElement) -> Resolved {
    Resolved {
        source,
        point: live.frame.center(),
        live: Some(live),
        recognized: None,
        described: None,
        blind: false,
    }
}

// ------------------------------------------------------------------ boxes

/// Is it ticked, chosen, or down? `None`: it does not tell, or stands for
/// several things of which only some are.
fn is_on(l: &LiveElement) -> Option<bool> {
    match l.value.as_deref()?.trim() {
        "1" | "true" => Some(true),
        "0" | "false" => Some(false),
        _ => None,
    }
}

/// Is `l` a thing that is on or off? A button is one if it says which.
fn is_a_box(l: &LiveElement) -> bool {
    match l.role {
        Role::CheckBox | Role::RadioButton => true,
        Role::Button | Role::MenuItem => is_on(l).is_some(),
        _ => false,
    }
}

/// Whether the box `l` is to be on, in the words of whoever sets it.
fn to_be_on(l: &LiveElement, value: &str) -> Option<bool> {
    // “No” is what one of two radio buttons is called.
    if !value.trim().is_empty() && same_name(value, &l.label) {
        return Some(true);
    }
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "on" | "yes" | "checked" | "ticked" | "selected" => Some(true),
        "0" | "false" | "off" | "no" | "unchecked" | "unticked" | "" => Some(false),
        _ => None,
    }
}

/// A box is set by pressing it, if it is the other way: what is to be done,
/// and how the box is then.
pub(super) fn ticks(run: &Run, action: &Action, t: &Resolved) -> Option<(Action, bool)> {
    let Action::SetValue { target, value } = action else {
        return None;
    };
    let l = t.live.as_ref().filter(|l| is_a_box(l))?;
    let on = to_be_on(l, value)?;
    let one_of_several = l.role == Role::RadioButton;
    let presses = match is_on(l) {
        // It goes off when another one is pressed.
        Some(now) => on != now && (on || !one_of_several),
        // A press chooses it, whatever it was before.
        None => on && one_of_several,
    };
    let press = Action::Press {
        target: target.clone(),
    };
    let press = match run.pointed {
        true => press.with_pointer(),
        false => press,
    };
    presses.then_some((press, on))
}

/// The box `l` is not pressed: it is as it is to be, or nobody can tell.
fn stays(l: &LiveElement, value: &str) -> Result<(), StepError> {
    let Some(on) = to_be_on(l, value) else {
        return Err(not_taken("this is on or off: it takes 1 or 0"));
    };
    match is_on(l) {
        Some(now) if now == on => Ok(()),
        Some(_) => Err(not_taken(
            "this goes off when another one is chosen: press that one",
        )),
        None => Err(not_taken(
            "this does not tell whether it is on: press it instead",
        )),
    }
}

// ---------------------------------------------------------------- numbers

/// The number in `text`, if there is exactly one: "6" in "6 years", "1200" in
/// "$1,200". Not in "B12", and not where a word makes another number of it, as
/// in "1.5 million".
fn only_number(text: &str) -> Option<String> {
    const MAKE_ANOTHER: [&str; 10] = [
        "minus", "half", "am", "pm", "k", "dozen", "hundred", "thousand", "million", "billion",
    ];
    let digit = |c: char| c.is_ascii_digit();
    let (from, to) = (text.find(digit)?, text.rfind(digit)? + 1);
    let (before, number, after) = (&text[..from], &text[from..to], &text[to..]);
    let rest = format!("{before} {after}").replace('.', "").to_lowercase();
    let mut words = rest.split(|c: char| !c.is_alphabetic());
    let makes_another =
        |w: &str| MAKE_ANOTHER.contains(&w) || MAKE_ANOTHER.contains(&w.trim_end_matches('s'));
    // "6½", but "30 m²".
    let more = |c: char| c.is_numeric() && !"²³".contains(c);
    let another = words.any(makes_another) || rest.contains(more);
    if another || before.ends_with(|c: char| c.is_ascii_alphabetic() || ".,".contains(c)) {
        return None;
    }
    let dash = ['-', '−'];
    let mut dashes = before.split_whitespace();
    let sign = match dashes.any(|w| w.starts_with(dash) || w.ends_with(dash)) {
        false => "",
        true if before.trim_start().strip_prefix(dash) == Some("") => "-",
        true => return None,
    };
    // "1,200", and "1,5" as many people write it.
    let in_threes = || {
        let long = |group: &str| group.split('.').next().map_or(0, str::len);
        let first = number.find(',').is_some_and(|at| at <= 3) && !number.starts_with('0');
        first && number.split(',').skip(1).all(|group| long(group) == 3)
    };
    let number = match in_threes() {
        true => number.replace(',', ""),
        false => number.replacen(',', ".", 1),
    };
    let plain = number.chars().all(|c| digit(c) || c == '.') && number.parse::<f64>().is_ok();
    plain.then(|| sign.to_string() + &number)
}

/// A box that takes only a number gets that of a longer text.
pub(super) fn numbered(action: &Action, t: &Resolved) -> Option<Action> {
    let Action::SetValue { target, value } = action else {
        return None;
    };
    t.live.as_ref().filter(|l| l.takes_a_number())?;
    Some(Action::SetValue {
        target: target.clone(),
        value: only_number(value).filter(|n| n != value)?,
    })
}

/// What such a box shows. One in a page tells of nothing by telling nothing.
/// Others may never tell.
pub(super) fn number_shown(l: &LiveElement) -> Option<&str> {
    l.value.as_deref().or(l.input_type.as_ref().map(|_| ""))
}

/// Does such a box show `value` as `shown`? It may have a unit next to it, and
/// fewer digits after the point.
pub(super) fn is_the_number(value: &str, shown: &str) -> bool {
    let number = |s: &str| s.trim().parse::<f64>().ok();
    let plain = |s: &str| number(s).map(|_| s.trim().to_string());
    let is = || {
        let (n, has) = (number(value)?, plain(shown).or_else(|| only_number(shown))?);
        let off = (tidy(number(&has)?) - tidy(n)).abs();
        let digits = has.split_once('.').map_or(0, |(_, after)| after.len());
        let half = 0.5 / 10_f64.powi(digits.min(6) as i32);
        Some(off < 1e-9 || digits > 0 && off <= half * 1.001)
    };
    shows_as(value, shown) || is() == Some(true)
}

/// Is `text` a word that a part of a date or of a time has a number for?
pub(super) fn is_a_part_in_words(text: &str) -> bool {
    let is = |part| typed_alone(part, text, true).is_some();
    is(Part::Month) || is(Part::Half)
}

// ---------------------------------------------------------------- sliders

/// Where a slider stands, if it tells that as a number.
fn level(l: &LiveElement) -> Option<f64> {
    told(l).parse().ok().filter(|n: &f64| n.is_finite())
}

/// A browser has its numbers in 32 bits: its 0.1 is 0.10000000149.
fn tidy(n: f64) -> f64 {
    (n * 1e6).round() / 1e6
}

/// The number that `value` says: itself, or a share of all that there is in
/// `range`, as in "25%".
fn number_in(value: &str, range: Option<(f64, f64)>) -> Option<f64> {
    let number = |s: &str| s.trim().parse().ok().filter(|n: &f64| n.is_finite());
    let value = value.trim();
    let n = match (value.strip_suffix('%'), range) {
        (Some(share), Some((from, to))) => from + (to - from) * number(share)? / 100.0,
        (Some(_), None) => return None,
        (None, _) => number(value)?,
    };
    range
        .is_none_or(|(from, to)| (from..=to).contains(&n))
        .then_some(tidy(n))
}

// ------------------------------------------------------------------ lists

/// Are the two one name, but for capitals and spaces? “C” and “C++” are not.
fn same_name(a: &str, b: &str) -> bool {
    let plain = |s: &str| -> String {
        let words: Vec<&str> = s.split_whitespace().collect();
        words.join(" ").to_lowercase()
    };
    plain(a) == plain(b)
}

/// Does a list that is closed show `entry`? In some toolkits its name is what
/// it shows.
fn shows(l: &LiveElement, entry: &str) -> bool {
    same_name(l.value.as_deref().unwrap_or(&l.label), entry)
}

/// Tells one thing on the screen from another.
type Mark = (ElementSource, u64, String);
/// And one list.
type ListMark = (ElementSource, u64);

fn mark(source: ElementSource, e: &RawElement) -> Mark {
    let looks = match e.identity {
        0 => format!("{} {:?} {:?}", e.role, e.label, e.frame),
        _ => String::new(),
    };
    (source, e.identity, looks)
}

/// Something that came when a list was opened.
#[derive(Clone, Copy)]
struct Entry<'a> {
    of: &'a RawSnapshot,
    e: &'a RawElement,
}

impl<'a> Entry<'a> {
    fn all(looks: &'a [RawSnapshot]) -> impl Iterator<Item = Entry<'a>> {
        let its = |of: &'a RawSnapshot| of.elements.iter().map(move |e| Entry { of, e });
        looks.iter().flat_map(its)
    }

    fn mark(&self) -> Mark {
        mark(self.of.source, self.e)
    }

    /// What it is in, from the inside out.
    fn above(&self) -> impl Iterator<Item = &'a RawElement> + use<'a> {
        /// Deeper than any tree that does not lead back into itself.
        const DEEP: usize = 64;
        let of = self.of;
        let up = move |e: &&'a RawElement| of.elements.get(e.parent? as usize);
        std::iter::successors(up(&self.e), up).take(DEEP)
    }

    /// How sure it is that one can choose it: the less, the surer.
    fn sure(&self) -> Option<u8> {
        let sure = match self.e.role {
            Role::MenuItem | Role::Row => 0,
            Role::Button | Role::RadioButton | Role::CheckBox | Role::Link | Role::Cell => 1,
            Role::StaticText | Role::Group | Role::Other(_) => 2,
            _ => return None,
        };
        (!label_key(&self.e.label).is_empty()).then_some(sure)
    }

    /// The list that it is in.
    fn list(&self) -> Option<ListMark> {
        let list = self.above().next()?;
        (list.identity != 0).then_some((self.of.source, list.identity))
    }
}

/// What `now` has and `before` had not, as far as it may be an entry.
fn come<'a>(now: &'a [RawSnapshot], before: &[RawSnapshot]) -> Vec<Entry<'a>> {
    let known: HashSet<Mark> = Entry::all(before).map(|x| x.mark()).collect();
    Entry::all(now)
        .filter(|x| x.sure().is_some() && !known.contains(&x.mark()))
        .collect()
}

/// Is the entry `value` of a list somewhere in `all`, and not in view as `now`
/// is? What is inside another box is there while that is closed, too.
fn has_away(all: &[RawSnapshot], now: &[RawSnapshot], value: &str) -> bool {
    let of_a_box = |e: &RawElement| matches!(e.role, Role::ComboBox | Role::PopUpButton);
    let mut away = come(all, now);
    away.retain(|x| x.sure() == Some(0) && !x.e.frame.is_empty() && !x.above().any(of_a_box));
    !matches!(called_so(&away, value), Ok(None))
}

/// Is there a list among these? A text may come and go by itself.
fn is_a_list(entries: &[Entry<'_>]) -> bool {
    entries.iter().any(|x| x.sure() == Some(0))
}

/// A list that is open.
struct Opened {
    is_a_menu: bool,
    /// The entries of it that were in view, and what they are in.
    entries: HashSet<Mark>,
    list: Option<ListMark>,
    /// Each group of entries is a list of its own.
    lists: HashSet<ListMark>,
}

impl Opened {
    /// With a list something else may come, and stay: a hint, or the rows of a
    /// table. So of `shown` its entries are those that are surest to be any,
    /// where most of them are.
    fn by(shown: &[Entry<'_>]) -> Self {
        let surest = shown.iter().filter_map(Entry::sure).min();
        let sure = || shown.iter().filter(|x| x.sure() == surest);
        let mut many: HashMap<_, usize> = HashMap::new();
        for x in sure() {
            *many.entry(x.list()).or_default() += 1;
        }
        // (Of as many, the first.)
        let most = sure().rev().max_by_key(|x| many[&x.list()]);
        let list = most.and_then(Entry::list);
        Self {
            is_a_menu: shown.iter().any(|x| x.e.role == Role::MenuItem),
            entries: Self::within(list, sure()),
            list,
            lists: match surest {
                Some(0) => sure().filter_map(Entry::list).collect(),
                _ => HashSet::new(),
            },
        }
    }

    /// The same, now that an `entry` of it is known.
    fn around(self, entry: &Entry<'_>, shown: &[Entry<'_>]) -> Self {
        let list = entry.list();
        let entries = Self::within(list, shown.iter());
        match list.is_some() && !entries.is_empty() {
            true => Self {
                entries,
                list,
                ..self
            },
            false => self,
        }
    }

    fn within<'a>(
        list: Option<ListMark>,
        entries: impl Iterator<Item = &'a Entry<'a>>,
    ) -> HashSet<Mark> {
        let its = entries.filter(|x| x.list() == list);
        its.map(Entry::mark).collect()
    }

    /// Is this one of its entries, wherever it is in it?
    fn has(&self, x: &Entry<'_>) -> bool {
        x.sure() == Some(0) && x.list().is_some_and(|l| self.lists.contains(&l))
    }

    /// Is it still there?
    fn is_in(&self, now: &[RawSnapshot]) -> bool {
        let is_new = |x: &Entry<'_>| {
            let same = self.list.is_some() && x.list() == self.list;
            same && !self.lists.is_empty() && x.sure() == Some(0)
        };
        Entry::all(now).any(|x| is_new(&x) || self.entries.contains(&x.mark()))
    }
}

/// Does `have` have the signs that `want` has? "C++" is not "C", nor is "GMT+2"
/// "GMT-2". It may have a unit or a mark that nobody asked for, as in "50 %" and
/// "Large*". A dash is no sign between two letters, nor around a name.
fn same_signs(have: &str, want: &str) -> bool {
    let signs = |name: &str| {
        let dash = |c: char| matches!(c, '-' | '\u{2010}'..='\u{2015}' | '\u{2212}');
        let name: Vec<char> = name.chars().filter(|c| !c.is_whitespace()).collect();
        let name = match (name.first(), name.last()) {
            (Some(a), Some(b)) if name.len() > 1 && dash(*a) && dash(*b) => {
                let inside = |c: &&[char]| c.iter().all(|c| !dash(*c));
                let parts = name.split(|c| dash(*c)).filter(|p| !p.is_empty());
                parts.filter(inside).collect::<Vec<_>>().join(&'-')
            }
            _ => name,
        };
        let letter = |i: usize| name.get(i).is_some_and(|c| c.is_alphabetic());
        let (mut kept, mut marks) = (String::new(), String::new());
        for (i, c) in name.iter().enumerate() {
            match c {
                c if dash(*c) => {
                    if !(i > 0 && letter(i - 1) && letter(i + 1)) {
                        kept.push('-');
                    }
                }
                '+' | '#' | '<' | '>' | '=' | '≤' | '≥' => kept.push(*c),
                '%' | '*' | '°' | '$' | '€' | '£' | '¥' => marks.push(*c),
                _ => {}
            }
        }
        (kept, marks)
    };
    let (has, wants) = (signs(have), signs(want));
    has.0 == wants.0 && wants.1.chars().all(|c| has.1.contains(c))
}

/// The entry that is called `want`: exactly so, or else but for capitals and
/// spaces, or for all that is no letter and no sign ([`same_signs`]).
fn called_so<'a>(entries: &[Entry<'a>], want: &str) -> Result<Option<Entry<'a>>, StepError> {
    let ways: [fn(&str, &str) -> bool; 3] = [
        |have, want| have.trim() == want.trim(),
        same_name,
        |have, want| label_key(have) == label_key(want) && same_signs(have, want),
    ];
    let by = |is: fn(&str, &str) -> bool| -> Vec<Entry<'a>> {
        let its = entries.iter().filter(|x| is(&x.e.label, want));
        its.copied().collect()
    };
    let mut named = ways.into_iter().map(by).find(|n| !n.is_empty());
    let Some(named) = &mut named else {
        return Ok(None);
    };
    let surest = named.iter().filter_map(Entry::sure).min();
    named.retain(|x| x.sure() == surest);
    // The text in an entry has its name.
    let marks: HashSet<Mark> = named.iter().map(Entry::mark).collect();
    named.retain(|x| !x.above().any(|e| marks.contains(&mark(x.of.source, e))));
    match named.as_slice() {
        [one] => Ok(Some(*one)),
        all => Err(StepError::Ambiguous {
            label: want.into(),
            count: all.len(),
        }),
    }
}

fn names(entries: &[Entry<'_>]) -> Vec<String> {
    let surest = entries.iter().filter_map(Entry::sure).min();
    let mut names: Vec<String> = Vec::new();
    for x in entries.iter().filter(|x| x.sure() == surest) {
        let name = x.e.label.trim();
        if !names.iter().any(|n| n == name) {
            names.push(name.into());
        }
    }
    names
}

/// `t` with its handle from the last look: those of older ones are let go at
/// some time.
fn renewed(t: &Resolved, looks: &[RawSnapshot]) -> Resolved {
    let mut t = t.clone();
    if let Some(l) = t.live.as_mut().filter(|l| l.identity != 0) {
        let is_it = |x: &Entry<'_>| x.of.source == t.source && x.e.identity == l.identity;
        if let Some(x) = Entry::all(looks).find(is_it) {
            l.handle = x.e.handle;
        }
    }
    t
}

// ------------------------------------------------------------------ dates

/// A part of a date or a time that has a field of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    Year,
    Month,
    Week,
    Day,
    Hour,
    Minute,
    /// Before or after noon.
    Half,
}

impl Part {
    /// Browsers call these fields so. Some add the name of the whole.
    fn called(label: &str) -> Option<Part> {
        let ends = |rest: &str| !rest.starts_with(char::is_alphanumeric);
        Self::named(label, ends)
    }

    /// Is it called so, and the name of the whole is not added? Then it is
    /// Firefox, or Safari.
    fn is_all_of(label: &str) -> bool {
        Self::named(label, str::is_empty).is_some()
    }

    /// The part whose name `label` begins with, if the `rest` is right.
    fn named(label: &str, rest: impl Fn(&str) -> bool) -> Option<Part> {
        let label = label.trim_start_matches(|c: char| !c.is_alphanumeric());
        let label = label.to_lowercase();
        let is = |name: &str| label.strip_prefix(name).is_some_and(&rest);
        let mut all = names::NAMES.iter();
        all.find(|(_, names)| names.split('|').any(is))
            .map(|(part, _)| *part)
    }
}

/// Are the numbers with these names, which stand side by side and take only
/// keys, a date or a time? Some browsers say no more of it than that it is a
/// group.
pub fn are_a_date<'a>(names: impl IntoIterator<Item = &'a str>) -> bool {
    let mut parts: Vec<Option<Part>> = names.into_iter().map(Part::called).collect();
    let all = parts.len();
    parts.sort();
    parts.dedup();
    all > 1 && parts.len() == all && parts.iter().all(Option::is_some)
}

/// May there be such parts in it? In Windows a date is a text field that has
/// text fields in it.
pub(super) fn of_a_date(role: &Role) -> bool {
    match role {
        Role::TextField => true,
        Role::Other(r) => r.contains("date") || r.contains("time"),
        _ => false,
    }
}

/// How many days `month` has.
fn days_in(year: u32, month: u32) -> u32 {
    let by = |n| year.is_multiple_of(n);
    match month {
        2 if by(4) && !by(100) || by(400) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// How many weeks `year` has: one more if it begins or ends on a Thursday.
fn weeks_in(year: u32) -> u32 {
    let ends_on = |y: u32| (y + y / 4 - y / 100 + y / 400) % 7;
    52 + u32::from(ends_on(year) == 4 || ends_on(year - 1) == 3)
}

/// What a date or a time says: `2027-01-18`, `2027-01`, `2027-W03`, `14:30`,
/// `2:30 PM`, or a day and a time.
fn written(value: &str) -> Option<Vec<(Part, u32)>> {
    let value = value.trim().to_ascii_lowercase();
    let halves = [("a.m.", 0), ("am", 0), ("p.m.", 12), ("pm", 12)];
    let mut halves = halves.iter();
    let half = halves.find_map(|(h, from)| Some((value.strip_suffix(h)?.trim_end(), *from)));
    let (value, half) = half.map_or((&*value, None), |(v, from)| (v, Some(from)));
    let (day, time) = match value.split_once([' ', 't']) {
        Some((day, time)) => (Some(day), Some(time)),
        None if value.contains(':') || half.is_some() => (None, Some(value)),
        None => (Some(value), None),
    };
    let number = |s: &str, long: usize, from: u32, to: u32| {
        let digits = s.len() == long && s.bytes().all(|b| b.is_ascii_digit());
        s.parse().ok().filter(|n| digits && (from..=to).contains(n))
    };
    let mut all = Vec::new();
    if let Some(day) = day {
        let parts: Vec<&str> = day.split('-').collect();
        let (year, rest) = parts.split_first()?;
        let year = number(year, 4, 1, 9999)?;
        all.push((Part::Year, year));
        match rest {
            [week] if week.starts_with('w') => {
                all.push((Part::Week, number(&week[1..], 2, 1, weeks_in(year))?));
            }
            [month, day @ ..] if day.len() < 2 => {
                let month = number(month, 2, 1, 12)?;
                all.push((Part::Month, month));
                if let [day] = day {
                    all.push((Part::Day, number(day, 2, 1, days_in(year, month))?));
                }
            }
            _ => return None,
        }
    }
    if let Some(time) = time {
        // The seconds have no field.
        let mut parts = time.split(':');
        let hour = parts.next()?;
        let (long, minute) = (hour.len().clamp(1, 2), parts.next());
        let hour = match half {
            Some(from) => number(hour, long, 1, 12)? % 12 + from,
            None => number(hour, long, 0, 23)?,
        };
        // "2 PM" says enough, and "14" does not.
        let minute = minute.or(half.map(|_| "00"))?;
        all.extend([
            (Part::Hour, hour),
            (Part::Minute, number(minute, 2, 0, 59)?),
        ]);
    }
    Some(all)
}

/// May `value` be meant for a date or a time, however it is written? The number
/// of a telephone is none.
fn may_be_a_date(value: &str) -> bool {
    let numbers = value.split(|c: char| !c.is_ascii_digit());
    let mut numbers = numbers.map(str::len).filter(|long| *long > 0);
    let many = numbers.clone().count();
    value.len() <= 40 && many >= 2 && numbers.all(|long| matches!(long, 1 | 2 | 4))
}

/// What a box with these parts takes, and how that is written.
fn example(parts: &[Part]) -> (&'static str, &'static str) {
    let has = |p| parts.contains(&p);
    match (has(Part::Day), has(Part::Month), has(Part::Hour)) {
        (true, _, true) => ("a day and a time", "2027-01-31 14:30"),
        (true, _, false) => ("a date", "2027-01-31"),
        (false, true, _) => ("a month", "2027-01"),
        _ if has(Part::Week) => ("a week", "2027-W03"),
        _ => ("a time", "14:30"),
    }
}

/// `part` of the box `whole`, which has these `parts`, takes no such value. Who
/// has one for all of the box is told where that goes.
fn not_for(part: Part, whole: &str, parts: &[Part]) -> StepError {
    let takes = match part {
        Part::Year => "this takes a year, as in 2027",
        Part::Month => "this takes a month, as in 01",
        Part::Week => "this takes a week, as in 03",
        Part::Day => "this takes a day, as in 31",
        Part::Hour => "this takes an hour, as in 14",
        Part::Minute => "this takes the minutes, as in 30",
        Part::Half => "this takes AM or PM",
    };
    let whole: Vec<&str> = whole.split_whitespace().collect();
    match whole.is_empty() {
        true => not_taken(takes),
        false => StepError::OnlyAPart {
            takes,
            whole: whole.join(" "),
            example: example(parts).1,
        },
    }
}

/// What to type for a value that is for `part` alone.
fn typed_alone(part: Part, value: &str, halves: bool) -> Option<String> {
    const MONTHS: [&str; 12] = [
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
    ];
    let value = value.trim().to_ascii_lowercase();
    if let Some(all) = written(&value) {
        return typed_as(part, &all, halves);
    }
    if part == Part::Half {
        let half = value.replace('.', "");
        return ["am", "pm"]
            .contains(&half.as_str())
            .then(|| half[..1].into());
    }
    let named = || {
        let is = |m: &&str| value.len() >= 3 && m.starts_with(&value);
        let at = MONTHS.iter().position(is);
        at.filter(|_| part == Part::Month).map(|i| i as u32 + 1)
    };
    let n = value.parse().ok().or_else(named)?;
    let (from, to) = match part {
        Part::Year => (1000, 9999),
        Part::Month => (1, 12),
        Part::Week => (1, 53),
        Part::Day => (1, 31),
        Part::Hour => (0, 23),
        _ => (0, 59),
    };
    typed_as(part, &[(part, n)], halves).filter(|_| (from..=to).contains(&n))
}

/// What to type into `part` for `value`, if that has it.
fn typed_as(part: Part, value: &[(Part, u32)], halves: bool) -> Option<String> {
    let of = |part| value.iter().find(|(p, _)| *p == part).map(|(_, n)| *n);
    Some(match part {
        Part::Year => format!("{:04}", of(part)?),
        Part::Hour if halves => format!("{:02}", (of(part)? + 11) % 12 + 1),
        Part::Half => String::from(if of(Part::Hour)? < 12 { "a" } else { "p" }),
        _ => format!("{:02}", of(part)?),
    })
}

/// What to type for the half of the day that an hour is in, written alone or
/// with its minutes. An hour from 1 to 12 alone may be in either.
fn half_of(hour: &str) -> Option<String> {
    let alone = || {
        let hour = hour.trim().parse().ok()?;
        (!(1..=12).contains(&hour)).then(|| vec![(Part::Hour, hour)])
    };
    typed_as(Part::Half, &written(hour).or_else(alone)?, true)
}

/// What the field of a part shows: nothing, if it does not tell.
pub(super) fn told(l: &LiveElement) -> &str {
    l.value.as_deref().unwrap_or_default().trim()
}

/// The number that the field of a part shows, in the digits of any language.
fn number_told(l: &LiveElement) -> Option<i64> {
    // Arabic, Persian, Hindi, Bengali, Burmese: Firefox writes them so.
    const ZEROS: [char; 6] = ['0', '\u{660}', '\u{6f0}', '\u{966}', '\u{9e6}', '\u{1040}'];
    let digit = |c: char| {
        let from = |zero: &char| (c as u32).checked_sub(*zero as u32);
        let n = ZEROS.iter().filter_map(from).find(|n| *n < 10);
        n.and_then(|n| char::from_digit(n, 10)).unwrap_or(c)
    };
    told(l).chars().map(digit).collect::<String>().parse().ok()
}

/// The letters of `s`, as small ones.
fn bare(s: &str) -> String {
    let all = s.chars().filter(|c| c.is_alphanumeric());
    all.flat_map(char::to_lowercase).collect()
}

/// The half of the day that its field shows, as it is typed: "a" or "p".
fn half_told(l: &LiveElement) -> Option<&'static str> {
    // Chrome counts them from 1. Safari counts them from 0, and has no name
    // for the field.
    if let Some(n) = number_told(l) {
        let n = n + i64::from(l.label.is_empty());
        return [(1, "a"), (2, "p")].iter().find(|h| h.0 == n).map(|h| h.1);
    }
    let shown = bare(told(l));
    match &*shown {
        "" => return None,
        "am" => return Some("a"),
        "pm" => return Some("p"),
        _ => {}
    }
    let which = |am: bool, pm: bool| match (am, pm) {
        (true, false) => Some("a"),
        (false, true) => Some("p"),
        _ => None,
    };
    // Most name the field after both, as in "오전/오후".
    let both = |s: &'_ str| -> Option<[String; 2]> {
        let (am, pm) = s.split_once(['/', '\\'])?;
        Some([bare(am), bare(pm)]).filter(|b| b.iter().all(|half| !half.is_empty()))
    };
    let by_name = both(&l.label).and_then(|[am, pm]| {
        let is = |half: &str| half.starts_with(&shown) || shown.starts_with(half);
        which(is(&am), is(&pm))
    });
    let known = || {
        let all = names::NAMES.iter().filter(|(p, _)| *p == Part::Half);
        let mut all = all.flat_map(|(_, all)| all.split('|')).filter_map(both);
        all.find_map(|[am, pm]| which(am == shown, pm == shown))
    };
    by_name.or_else(known)
}

/// Does the field of a part show `typed`?
fn has_typed(l: &LiveElement, typed: &str) -> bool {
    match typed.parse::<i64>() {
        Ok(n) => number_told(l) == Some(n),
        Err(_) => half_told(l) == Some(typed),
    }
}

/// Does the field of a part show `now` what it `was` left with? A number may
/// get a zero in front of it.
fn shows_the_same(now: &LiveElement, was: &LiveElement) -> bool {
    let number = number_told(was);
    told(now) == told(was) || number.is_some() && number_told(now) == number
}

/// The keys for `typed` in the field `l`, and others for where these do
/// nothing. Firefox takes "a" and "p" for the halves of the day in every
/// language. The others take the first letter of what they are called there,
/// or "1" and "2", which are nothing to Firefox. On Windows they too show a
/// word once there is one.
fn keys_for<'a>(l: &LiveElement, typed: &'a str) -> (&'a str, Option<&'a str>) {
    let counted = match typed {
        "a" => "1",
        "p" => "2",
        _ => return (typed, None),
    };
    match (number_told(l), &*bare(told(l))) {
        (Some(_), _) => (counted, None),
        (None, "" | "am" | "pm") => (typed, None),
        (None, _) => (counted, Some(typed)),
    }
}

// ------------------------------------------------------------------ engine

/// What came of a value for a control.
pub(super) enum Set {
    /// It is none of these.
    AsUsual,
    Done(Option<String>),
}

/// The fields that a date or a time is written into, as they come one after the
/// other, and which of them was asked for, with the name of the date.
type DateParts = (Vec<(Part, NativeHandle)>, Option<(usize, String)>);

/// The fields that are in `t`, or, if it is one of them, all that its date has.
/// None, if `t` has nothing to do with one, or `now` does not show them.
fn parts_among(now: &[RawSnapshot], t: &Resolved) -> DateParts {
    let nothing = || (Vec::new(), None);
    let same = |e: &RawElement, l: &LiveElement| match l.identity {
        0 => e.handle == l.handle,
        identity => e.identity == identity,
    };
    let its = |x: &Entry<'_>| x.of.source == t.source;
    let is_it = |x: &Entry<'_>| its(x) && t.live.as_ref().is_some_and(|l| same(x.e, l));
    let Some(this) = Entry::all(now).find(is_it) else {
        return nothing();
    };
    let field = |e: &RawElement| e.role.is_text_input() || matches!(e.role, Role::Other(_));
    let parts_in = |whole: &RawElement| -> Vec<(Part, NativeHandle)> {
        let within = |x: &Entry<'_>| x.above().any(|e| std::ptr::eq(e, whole));
        let fields = Entry::all(now).filter(|x| its(x) && field(x.e) && within(x));
        let fields: Vec<&RawElement> = fields.map(|x| x.e).collect();
        let named = |e: &&RawElement| Part::called(&e.label);
        let part = |(i, e): (usize, &&RawElement)| {
            // Safari has no name for the half of the day. It comes after the
            // minutes, or, as in Korean, before the hour.
            let nameless = e.label.is_empty() && e.role.is_number_box();
            let before = fields[..i].iter().rev().find_map(named);
            let after = fields[i..].iter().find_map(named);
            let half = before == Some(Part::Minute) || after == Some(Part::Hour);
            let half = (nameless && half).then_some(Part::Half);
            Some((named(e).or(half)?, e.handle))
        };
        let mut parts: Vec<_> = fields.iter().enumerate().filter_map(part).collect();
        // It is written last: in Firefox, an hour of 12 makes it PM.
        parts.sort_by_key(|(p, _)| *p == Part::Half);
        let mut kinds: Vec<Part> = parts.iter().map(|(p, _)| *p).collect();
        kinds.sort();
        kinds.dedup();
        let one_each = kinds.len() == parts.len() && parts.len() > 1;
        if one_each { parts } else { Vec::new() }
    };
    let parts = parts_in(this.e);
    if !parts.is_empty() {
        return (parts, None);
    }
    let Some(whole) = this.above().find(|e| of_a_date(&e.role)) else {
        return nothing();
    };
    let parts = parts_in(whole);
    match parts.iter().position(|(_, h)| *h == this.e.handle) {
        Some(i) => (parts, Some((i, whole.label.clone()))),
        None => nothing(),
    }
}

impl Engine {
    /// Set `t` to `value`, if it is one of the controls that are no text.
    pub(super) async fn set_control(
        &self,
        run: &mut Run,
        index: usize,
        t: &Resolved,
        value: &str,
        app: &AppContext,
        judged: &mut Judged<'_>,
    ) -> Result<Set, StepEnd> {
        let fail = |e| refused(index, e);
        let Some(live) = &t.live else {
            return Ok(Set::AsUsual);
        };
        let already = || Ok(Set::Done(Some("already so".into())));
        if self.entry_unseen(t, value).await.map_err(fail)? != run.entry {
            run.again = true;
            return Err(fail(StepError::Shifted("the list has changed".into())));
        }
        if is_a_box(live) {
            stays(live, value).map_err(fail)?;
            return already();
        }
        match live.role {
            Role::PopUpButton | Role::ComboBox => {
                if !live.enabled {
                    return Err(fail(StepError::Disabled));
                }
                if shows(live, value) {
                    return already();
                }
                // A page has the lists of a browser by their entries.
                let writes = live.role == Role::ComboBox || t.source == ElementSource::Cdp;
                if !writes || !self.takes_text(run, index, t, value).await? {
                    self.choose(run, index, t, value, app, judged).await?;
                }
                Ok(Set::Done(None))
            }
            Role::Slider => {
                if !live.enabled {
                    return Err(fail(StepError::Disabled));
                }
                self.slide(run, index, t, value, app, judged).await
            }
            // The page of a browser that is asked over DevTools does it.
            _ if t.source != ElementSource::Ax => Ok(Set::AsUsual),
            Role::List => Err(fail(not_taken(
                "this list is open: press one of its entries instead",
            ))),
            Role::Button | Role::MenuButton | Role::Link => {
                Err(fail(not_taken("this takes no value: press it instead")))
            }
            // A browser may have a color as one of these.
            Role::Other(ref r) if r == "colorwell" => {
                Err(fail(not_taken("this takes no value: press it instead")))
            }
            Role::TextField | Role::Other(_) => {
                let nameless = live.role.is_number_box() && live.label.is_empty();
                let is_part = nameless || Part::called(&live.label).is_some();
                let is_whole = match live.role {
                    Role::TextField => may_be_a_date(value),
                    _ => of_a_date(&live.role),
                };
                if !is_part && !is_whole {
                    return Ok(Set::AsUsual);
                }
                let (parts, only) = match self.parts_of(run, t, app).await {
                    // It is hardly a date, and nobody can tell now.
                    Err(_) if !is_part && live.role == Role::TextField => {
                        return Ok(Set::AsUsual);
                    }
                    all => all.map_err(fail)?,
                };
                let kinds: Vec<Part> = parts.iter().map(|(p, _)| *p).collect();
                let halves = kinds.contains(&Part::Half);
                let typed: Vec<(NativeHandle, String)> = match only {
                    _ if parts.is_empty() => return Ok(Set::AsUsual),
                    Some((i, whole)) => {
                        let part = kinds[i];
                        let typed = typed_alone(part, value, halves);
                        let typed = typed.ok_or_else(|| fail(not_for(part, &whole, &kinds)))?;
                        // "7:30 PM" for one of them is for all that it has.
                        // Only an hour may be "4 PM" by itself.
                        let all = written(value).unwrap_or_default();
                        let alone = part == Part::Hour && !value.contains(':');
                        let of = |p: Part| match p {
                            p if p == part => Some(typed.clone()),
                            // 16 is 4, and in the afternoon.
                            Part::Half if alone => half_of(value),
                            _ if alone => None,
                            p => typed_as(p, &all, halves),
                        };
                        let its = |(p, h): &(Part, NativeHandle)| Some((*h, of(*p)?));
                        parts.iter().filter_map(its).collect()
                    }
                    None => {
                        let value = written(value).unwrap_or_default();
                        let fits = value.iter().all(|(p, _)| kinds.contains(p));
                        let typed = kinds.iter().map(|p| typed_as(*p, &value, halves));
                        let typed: Option<Vec<String>> = typed.collect();
                        let typed = typed.filter(|_| fits);
                        let (takes, as_in) = example(&kinds);
                        let takes = format!("this takes {takes}, as in {as_in}");
                        let typed = typed.ok_or_else(|| fail(not_taken(&takes)))?;
                        parts.iter().map(|(_, h)| *h).zip(typed).collect()
                    }
                };
                let last = typed.last().map(|(part, _)| *part);
                let mut left = Vec::new();
                for (part, typed) in typed {
                    let part = (t.source, part);
                    let shows = self.write_part(run, index, part, &typed, app, judged);
                    left.extend(shows.await?);
                }
                let mut others = parts.iter().map(|(_, part)| *part);
                if let Some(last) = last
                    && let Some(other) = others.find(|part| *part != last)
                {
                    self.leave_part(run, index, t.source, last, other, judged)
                        .await?;
                }
                // The page may have its own idea of it.
                for was in &left {
                    let now = self.backend(t.source).map(|b| b.read_live(was.handle));
                    let now = match now {
                        Some(now) => now.await.ok(),
                        None => None,
                    };
                    if now.is_some_and(|now| !shows_the_same(&now, was)) {
                        let e = "this was typed into the date, and the page changed it again";
                        return Err(fail(not_taken(e)));
                    }
                }
                Ok(Set::Done(None))
            }
            _ => Ok(Set::AsUsual),
        }
    }

    /// The entry that `t` chooses for `value` without being opened, by its
    /// name. (Of a text field nobody has to ask.)
    pub(super) async fn entry_unseen(
        &self,
        t: &Resolved,
        value: &str,
    ) -> Result<Option<String>, StepError> {
        let text = |l: &LiveElement| l.role.is_text_input() && l.role != Role::ComboBox;
        let is_text = t.live.as_ref().is_none_or(text);
        match (t.backend_handle(), self.backend(t.source)) {
            (Some(handle), Some(b)) if !is_text => Ok(b.entry_for(handle, value).await?),
            _ => Ok(None),
        }
    }

    /// Keys of the Drive mode go to the app in front: wait until that is
    /// `app`, which they are for.
    async fn comes_first(&self, run: &Run, index: usize, app: &AppContext) -> Result<(), StepEnd> {
        if run.mode != ExecMode::Drive {
            return Ok(());
        }
        let front = self.wait_frontmost(run, app).await?;
        front.map(drop).map_err(|other| {
            let e = StepError::NotFrontmost {
                app: app.name.clone(),
                front: other.name,
            };
            refused(index, e)
        })
    }

    /// Put the focus in `t`, for `keys`. A person may click somewhere else
    /// meanwhile.
    async fn ready_for(
        &self,
        run: &mut Run,
        index: usize,
        keys: &Action,
        t: &Resolved,
        judged: &mut Judged<'_>,
    ) -> Result<(), StepEnd> {
        loop {
            if let Some(l) = &t.live {
                self.comes_first(run, index, &l.app).await?;
            }
            self.focus_in(run, index, keys, t, judged).await?;
            if run.mode != ExecMode::Drive || self.has_the_mouse(judged) {
                return Ok(());
            }
            self.take_the_mouse(run, index, Some(t), judged).await?;
        }
    }

    /// The field `t` said that it took `value`. There are some that say so
    /// and take nothing. And there are editors in pages that take it and show
    /// nothing from then on: a person would not see what they send.
    pub(super) async fn is_set(
        &self,
        run: &Run,
        t: &Resolved,
        value: &str,
    ) -> Result<(), StepError> {
        /// Of a longer one the middle may not be told.
        const SHORT: usize = 200;
        let Some(l) = t.live.as_ref() else {
            return Ok(());
        };
        if l.takes_a_number() {
            // It may take another one for this: the most that it goes up to, say.
            let Some(was) = number_shown(l) else {
                return Ok(());
            };
            let wrong = |l: &LiveElement| not_the_number(value, was, number_shown(l)?);
            let is = |l: &LiveElement| wrong(l).is_none();
            let now = self.read_until(run, t, SHOWS_WITHIN, is).await;
            let why = now.as_ref().and_then(wrong);
            return why.map_or(Ok(()), |why| Err(not_taken(why)));
        }
        let Some(was) = l.value.as_deref() else {
            return Ok(());
        };
        // One that is empty may never tell what is in it, and one that shows it
        // in its own way shows no other text now.
        let short = !was.trim().is_empty() && was.len() <= SHORT;
        let tells = l.role.is_text_input() && short && !shows_as(value, was);
        let edits = l.role == Role::TextArea && l.app.url.is_some() && !told(l).is_empty();
        let edits = edits && !value.trim().is_empty();
        if !tells && !edits {
            return Ok(());
        }
        let old = |l: &LiveElement| tells && l.value.as_deref() == Some(was);
        let gone = |l: &LiveElement| edits && told(l).is_empty();
        let is = |l: &LiveElement| !old(l) && !gone(l);
        let now = self.read_until(run, t, SHOWS_WITHIN, is).await;
        match now {
            Some(l) if gone(&l) => Err(not_taken(NOT_SHOWN)),
            Some(l) if old(&l) => Err(not_taken(OLD_VALUE)),
            _ => Ok(()),
        }
    }

    /// `t`, and for a box that is to be set, whether it is on, if the app can
    /// be brought to tell. `None`: it is another one now, to be looked for.
    pub(super) async fn told_if_on(
        &self,
        run: &Run,
        action: &Action,
        mut t: Resolved,
    ) -> Option<Resolved> {
        let silent = |l: &LiveElement| {
            let is_none = l.value.as_deref().is_none_or(|v| v.trim().is_empty());
            matches!(l.role, Role::CheckBox | Role::RadioButton) && is_none
        };
        if matches!(action, Action::SetValue { .. })
            && run.mode != ExecMode::DryRun
            && t.live.as_ref().is_some_and(silent)
            && let (Some(handle), Some(backend)) = (t.backend_handle(), self.backend(t.source))
        {
            let told = tokio::select! {
                biased;
                () = run.cancel.cancelled() => return Some(t),
                told = backend.read_box(handle) => told,
            };
            match told {
                Ok(now) => t.live = Some(now),
                Err(PlatformError::ElementGone) => return None,
                Err(_) => {}
            }
        }
        Some(t)
    }

    /// The box `t` was pressed: wait until it is as it was to be.
    pub(super) async fn is_ticked(
        &self,
        run: &Run,
        t: &Resolved,
        on: bool,
    ) -> Result<(), StepError> {
        if t.live.as_ref().and_then(is_on).is_none() {
            return Ok(());
        }
        let is = |l: &LiveElement| is_on(l) == Some(on);
        let now = self.read_until(run, t, SHOWS_WITHIN, is).await;
        match now.as_ref().and_then(is_on) {
            Some(now) if now != on => Err(not_taken("this was pressed, and stays as it was")),
            // It is gone, or does not tell any more.
            _ => Ok(()),
        }
    }

    /// Read `t` until it `is` what is waited for, and for no longer than
    /// `within`. `None`: it cannot be read any more.
    pub(super) async fn read_until(
        &self,
        run: &Run,
        t: &Resolved,
        within: Duration,
        is: impl Fn(&LiveElement) -> bool,
    ) -> Option<LiveElement> {
        let (handle, backend) = (t.backend_handle()?, self.backend(t.source)?);
        let mut news = self.router.bus().subscribe();
        let end = Instant::now() + within;
        loop {
            let over = Instant::now() >= end || run.cancel.is_cancelled();
            let now = backend.read_live(handle).await.ok();
            if over || now.as_ref().is_none_or(&is) {
                return now;
            }
            heard(run, &mut news, end.min(Instant::now() + LOOK_AGAIN)).await;
        }
    }

    /// Does the box `t`, which has a list and may have a text, take `value` as
    /// that? One that has only the list may say so all the same.
    async fn takes_text(
        &self,
        run: &Run,
        index: usize,
        t: &Resolved,
        value: &str,
    ) -> Result<bool, StepEnd> {
        let fail = |e| refused(index, e);
        self.keys_first(run).await.map_err(fail)?;
        match self.perform(t, ElementOp::SetValue(value.into())).await {
            Err(StepError::Platform(
                PlatformError::Unsupported(_) | PlatformError::NotTaken(_),
            )) => {
                return Ok(false);
            }
            r => r.map_err(fail)?,
        }
        let was = t.live.as_ref().and_then(|l| l.value.clone());
        let is = |l: &LiveElement| l.value != was;
        let now = self.read_until(run, t, TAKES_WITHIN, is).await;
        // One that never tells its text is taken at its word.
        Ok(was.is_none() || now.is_none_or(|l| l.value != was))
    }

    /// Press `t`, or click it where it offers no press and the pointer may be
    /// used.
    async fn push(
        &self,
        run: &mut Run,
        index: usize,
        t: &Resolved,
        judged: &mut Judged<'_>,
    ) -> Result<(), StepEnd> {
        let press = Action::Press {
            target: Target::default(),
        };
        self.change_rests(run, &press).await;
        let refusal = match self.press(run, t, ElementOp::Press).await {
            Err(e @ StepError::Platform(PlatformError::Unsupported(_))) => e,
            r => return r.map_err(|e| refused(index, e)),
        };
        if !may_point(run, t) {
            let lost = would_point(run) && t.lost();
            return Err(refused(index, if lost { t.nowhere() } else { refusal }));
        }
        self.by_click(run, index, t, judged).await
    }

    /// Click `t`, whatever the mode of the step.
    async fn by_click(
        &self,
        run: &mut Run,
        index: usize,
        t: &Resolved,
        judged: &mut Judged<'_>,
    ) -> Result<(), StepEnd> {
        let mode = run.mode;
        self.step_in(run, ExecMode::Drive);
        let clicked = self.click_in(run, index, t, judged).await;
        self.step_in(run, mode);
        clicked
    }

    fn stopped(&self, run: &Run) -> StepEnd {
        let cause = self.abort_cause(run);
        StepEnd::Stop(BatchStatus::Aborted { cause })
    }

    async fn rest_unless_stopped(&self, run: &Run, since: u64) {
        tokio::select! {
            biased;
            () = run.cancel.cancelled() => {}
            () = self.rest_since(since) => {}
        }
    }

    // ------------------------------------------------------------- sliders

    /// Move the slider `t` to a number, or to a share of its range. Some say
    /// that they took it, and stay where they are.
    async fn slide(
        &self,
        run: &mut Run,
        index: usize,
        t: &Resolved,
        value: &str,
        app: &AppContext,
        judged: &mut Judged<'_>,
    ) -> Result<Set, StepEnd> {
        let fail = |e| refused(index, e);
        let told_range = self.range_of(t).await;
        let range = told_range.map(|r| (r.from, r.to)).filter(|(a, b)| a < b);
        let Some(n) = number_in(value, range) else {
            return Err(fail(not_taken(&match range {
                Some((from, to)) => format!(
                    "this takes a number from {} to {}, or a share of that, as in 50%",
                    tidy(from),
                    tidy(to)
                ),
                None => "this takes a number".into(),
            })));
        };
        let live = || t.live.as_ref();
        let at = told_range
            .and_then(|r| r.at)
            .or_else(|| live().and_then(level));
        if at.map(tidy) == Some(n) {
            return Ok(Set::Done(Some("already so".into())));
        }
        self.keys_first(run).await.map_err(fail)?;
        let takes = match self.perform(t, ElementOp::SetValue(n.to_string())).await {
            Err(StepError::Platform(
                PlatformError::Unsupported(_) | PlatformError::NotTaken(_),
            )) if at.is_some() => false,
            r => r.map(|()| true).map_err(fail)?,
        };
        let now = if let Some(was) = at {
            let now = match takes {
                true => self.stands(run, t, TAKES_WITHIN, |now| now != was).await,
                false => Some(was),
            };
            match now {
                Some(now) if now == was => Some(
                    self.push_along(run, index, t, (was, n), app, judged)
                        .await?,
                ),
                now => now,
            }
        } else {
            // It tells that in words, or never. Then it is taken at its word.
            let was = live().map(told).unwrap_or_default();
            let stays = |l: &LiveElement| told(l) == was;
            let now = self.read_until(run, t, TAKES_WITHIN, |l| !stays(l)).await;
            if now.as_ref().is_some_and(stays) && !was.is_empty() {
                return Err(fail(not_taken(OLD_VALUE)));
            }
            now.as_ref().and_then(level)
        };
        let near = now.map(tidy).filter(|now| *now != n);
        Ok(Set::Done(near.map(|now| format!("it is at {now}"))))
    }

    async fn range_of(&self, t: &Resolved) -> Option<SliderRange> {
        let (handle, backend) = (t.backend_handle()?, self.backend(t.source)?);
        backend.range(handle).await.ok().flatten()
    }

    /// Where the slider `t` stands, once it `is` where it was to go or after
    /// `within`. `None`: that cannot be told.
    async fn stands(
        &self,
        run: &Run,
        t: &Resolved,
        within: Duration,
        is: impl Fn(f64) -> bool,
    ) -> Option<f64> {
        let (handle, backend) = (t.backend_handle()?, self.backend(t.source)?);
        let mut news = self.router.bus().subscribe();
        let end = Instant::now() + within;
        loop {
            let over = Instant::now() >= end || run.cancel.is_cancelled();
            let now = match self.range_of(t).await.and_then(|r| r.at) {
                None => level(&backend.read_live(handle).await.ok()?),
                at => at,
            };
            if over || now.is_none_or(&is) {
                return now;
            }
            heard(run, &mut news, end.min(Instant::now() + LOOK_AGAIN)).await;
        }
    }

    /// Move the slider `t` from where it is to `n`, or as near as it goes, with
    /// the arrow keys. Where it is then.
    async fn push_along(
        &self,
        run: &mut Run,
        index: usize,
        t: &Resolved,
        (mut at, n): (f64, f64),
        app: &AppContext,
        judged: &mut Judged<'_>,
    ) -> Result<f64, StepEnd> {
        /// A page has something to do for each of them.
        const MOST_KEYS: f64 = 300.0;
        const ROUNDS: usize = 4;
        let fail = |e| refused(index, e);
        let arrow = |up| KeyCombo::named(if up { NamedKey::Up } else { NamedKey::Down });
        let first = Action::Key {
            combo: arrow(true),
            target: None,
        };
        self.ready_for(run, index, &first, t, judged).await?;
        // The first key shows how far one goes.
        let mut step = None;
        for _ in 0..ROUNDS {
            // Half a step more is no nearer.
            let keys = step.map_or(1.0, |step: f64| ((n - at).abs() / step - 0.5).ceil());
            if keys < 1.0 {
                break;
            }
            if keys > MOST_KEYS {
                let e = "the arrow keys move this by too little to get there";
                return Err(fail(not_taken(e)));
            }
            let (from, up) = (at, n > at);
            self.comes_first(run, index, app).await?;
            for _ in 0..keys as usize {
                let dest = || self.key_dest(run, app);
                let sent = self.key(run, t.source, Some(t), &arrow(up), dest).await;
                sent.map_err(fail)?;
            }
            let goal = step.map(|step| {
                tidy(if up {
                    at + keys * step
                } else {
                    at - keys * step
                })
            });
            let is = |at: f64| match goal {
                Some(goal) => tidy(at) == goal,
                None => at != from,
            };
            let within = step.map_or(STARTS_WITHIN, |_| MOVES_WITHIN);
            let now = self.stands(run, t, within, is).await;
            if run.cancel.is_cancelled() {
                return Err(self.stopped(run));
            }
            at = now.unwrap_or(from);
            if at == from {
                let e = "this takes no value, and the arrow keys do not move it";
                return Err(fail(not_taken(e)));
            }
            step = step.or(Some((at - from).abs()));
        }
        match step.is_some_and(|step| (n - at).abs() > step) {
            true => Err(fail(not_taken("the arrow keys move this somewhere else"))),
            false => Ok(at),
        }
    }

    // --------------------------------------------------------------- lists

    /// Choose the entry `value` in the list `t`.
    async fn choose(
        &self,
        run: &mut Run,
        index: usize,
        t: &Resolved,
        value: &str,
        app: &AppContext,
        judged: &mut Judged<'_>,
    ) -> Result<(), StepEnd> {
        let fail = |e| refused(index, e);
        if label_key(value).is_empty() {
            let e = "this is a list: it takes the name of one of its entries";
            return Err(fail(not_taken(e)));
        }
        let opened = self.open_list(run, index, t, value, app, judged);
        let (before, now) = opened.await?;
        let t = &renewed(t, &now);
        let shown = come(&now, &before);
        let list = Opened::by(&shown);
        let whole;
        let mut all = shown.clone();
        let mut entry = called_so(&all, value);
        let in_view = !matches!(entry, Ok(None));
        if !in_view && is_a_list(&shown) {
            whole = self.whole(run, t.source, app).await;
            all = Entry::all(&whole).filter(|x| list.has(x)).collect();
            entry = called_so(&all, value);
        }
        let entry = match entry {
            Ok(Some(entry)) => entry,
            other => {
                let choices = names(if all.is_empty() { &shown } else { &all });
                let none = PlatformError::NoSuchChoice {
                    value: value.into(),
                    choices,
                };
                self.leave_list(run, index, t, &list, app, judged).await;
                return Err(fail(other.err().unwrap_or(none.into())));
            }
        };
        let chosen = self.entry(run, &entry, app).await.map_err(fail)?;
        if in_view {
            if let Some(at) = chosen.place() {
                self.overlay(run, OverlayCommand::Cursor { at, visible: true });
            }
            self.push(run, index, &chosen, judged).await?;
        } else {
            match self.press(run, &chosen, ElementOp::Press).await {
                Err(StepError::Platform(PlatformError::Unsupported(_))) => {
                    let e = "this entry is further down in the list, which is open: scroll to it";
                    return Err(fail(not_taken(e)));
                }
                r => r.map_err(fail)?,
            }
        }
        let list = list.around(&entry, &shown);
        self.close_list(run, index, t, &list, judged).await?;
        let name = &entry.e.label;
        let is = |l: &LiveElement| shows(l, name);
        let shown = self.read_until(run, t, SHOWS_WITHIN, is).await;
        // One may show another name for what is chosen, or not tell.
        let was = t.live.as_ref();
        let stays = |l: &LiveElement| was.is_some_and(|w| w.value == l.value && w.label == l.label);
        let another = |l: &LiveElement| {
            let others = all.iter().filter(|x| !same_name(&x.e.label, name));
            others.into_iter().any(|x| shows(l, &x.e.label))
        };
        let why = match shown.filter(|l| l.value.is_some() && !is(l)) {
            Some(l) if stays(&l) => "this entry was pressed, and the list stays as it was",
            Some(l) if another(&l) => "this entry was pressed, and the list shows another one",
            _ => return Ok(()),
        };
        Err(fail(not_taken(why)))
    }

    /// Open the list `t`: what was on the screen before, and what is now.
    async fn open_list(
        &self,
        run: &mut Run,
        index: usize,
        t: &Resolved,
        value: &str,
        app: &AppContext,
        judged: &mut Judged<'_>,
    ) -> Result<(Vec<RawSnapshot>, Vec<RawSnapshot>), StepEnd> {
        let fail = |e| refused(index, e);
        // Another app that comes to the front may have rows of that name.
        let its_app = t.live.as_ref().map(|l| l.app.clone());
        let look = async || {
            let mut all = self.raw_snapshot().await?;
            all.retain(|s| its_app.as_ref().is_none_or(|its| same_app(&s.app, its)));
            Ok(all)
        };
        let mut before = look().await.map_err(fail)?;
        for again in [false, true] {
            let since = self.router.bus().last_seq();
            let mut news = self.router.bus().subscribe();
            let t = renewed(t, &before);
            self.push(run, index, &t, judged).await?;
            let end = Instant::now() + OPENS_WITHIN;
            before = loop {
                self.rest_unless_stopped(run, since).await;
                if run.cancel.is_cancelled() {
                    return Err(self.stopped(run));
                }
                let over = Instant::now() >= end;
                let now = look().await.map_err(fail)?;
                let is_list = |entries: &[Entry<'_>]| {
                    let has_it = !matches!(called_so(entries, value), Ok(None));
                    has_it || is_a_list(entries) || over && !entries.is_empty()
                };
                if is_list(&come(&now, &before)) {
                    return Ok((before, now));
                }
                // It was open, and that has closed it.
                if !again && is_list(&come(&before, &now)) {
                    break now;
                }
                if over {
                    let all = self.whole(run, t.source, app).await;
                    return Err(fail(not_taken(match has_away(&all, &now, value) {
                        true => "this opens a list that is out of view: scroll to it",
                        false => "this opens no list to choose from",
                    })));
                }
                heard(run, &mut news, end.min(Instant::now() + LOOK_AGAIN)).await;
            };
        }
        unreachable!("the second press opens it, or an error is returned")
    }

    /// All that the app in front says ([`texts::all`]), with what one has to
    /// scroll to. Refs stay valid: no generation is installed. `None`: nothing
    /// is in front, or it says nothing in time.
    pub async fn read_in_front(&self) -> Option<String> {
        let screen = self.current_snapshot()?;
        let app = &screen.apps.first()?.1;
        let mut parts = Vec::new();
        for source in [ElementSource::Ax, ElementSource::Cdp] {
            parts.extend(self.all_of(source, app).await);
        }
        texts::all(&parts)
    }

    /// What can be chosen in each list in front that tells so while it is
    /// closed.
    pub async fn entries_in_front(&self) -> Vec<(ElementToken, Vec<String>)> {
        /// More lists than this are no form that a person fills in.
        const MOST: usize = 50;
        let lists: Vec<(ElementToken, ElementSource, NativeHandle)> = {
            let reg = self.registry.lock().unwrap_or_else(|e| e.into_inner());
            let Some(screen) = reg.current() else {
                return Vec::new();
            };
            let is_a_list = |e: &&Element| matches!(e.role, Role::ComboBox | Role::PopUpButton);
            let lists = screen.elements.iter().filter(is_a_list);
            lists
                .filter_map(|e| Some((e.token, e.source, reg.handle_of(e)?)))
                .take(MOST)
                .collect()
        };
        let end = Instant::now() + LOOKS_WITHIN;
        let mut told = Vec::new();
        for (token, source, handle) in lists {
            let Some(b) = self.backend(source) else {
                continue;
            };
            match tokio::time::timeout_at(end, b.entries(handle)).await {
                Ok(Ok(Some(names))) if !names.is_empty() => told.push((token, names)),
                Ok(_) => {}
                Err(_) => break,
            }
        }
        told
    }

    /// All of the app, with what one has to scroll to.
    async fn whole(&self, run: &Run, source: ElementSource, app: &AppContext) -> Vec<RawSnapshot> {
        tokio::select! {
            biased;
            () = run.cancel.cancelled() => Vec::new(),
            all = self.all_of(source, app) => all,
        }
    }

    async fn all_of(&self, source: ElementSource, app: &AppContext) -> Vec<RawSnapshot> {
        let Some(b) = self.backend(source) else {
            return Vec::new();
        };
        let scope = ObserveScope {
            pid: app.pid,
            visible_only: false,
            ..ObserveScope::default()
        };
        tokio::select! {
            biased;
            () = tokio::time::sleep_until(Instant::now() + LOOKS_WITHIN) => Vec::new(),
            all = b.snapshot(&scope) => all.unwrap_or_default(),
        }
    }

    /// The entry `x`, to press it. It may do more than be chosen: one that
    /// would ask first if it were pressed is not chosen without that.
    async fn entry(
        &self,
        run: &Run,
        x: &Entry<'_>,
        app: &AppContext,
    ) -> Result<Resolved, StepError> {
        let source = x.of.source;
        let backend = self.backend(source).ok_or(StepError::NoBackend(source))?;
        let live = backend.read_live(x.e.handle).await?;
        // A list may use its rows again, for other entries.
        if live.identity != x.e.identity || label_key(&live.label) != label_key(&x.e.label) {
            let e = format!("entry {:?} became {:?}", x.e.label, live.label);
            return Err(StepError::Shifted(e));
        }
        if !live.enabled {
            return Err(StepError::Disabled);
        }
        let press = Action::Press {
            target: Target::default(),
        };
        let info = live.firewall_info();
        let verdict = self.firewall.classify(&ActionContext {
            action: &press,
            mode: run.mode,
            app,
            target: Some(&info),
            drop_target: None,
            focused: None,
            terminal_line: &TerminalLine::Unknown,
            default_button: None,
            access_keys: false,
            loses: None,
            sending: self.sending().of_choice(&info.label),
            ends_a_form: false,
        });
        if verdict.requires_confirmation() && !run.approved {
            return Err(not_taken(
                "a person is asked before this entry is chosen: press it, the list is open",
            ));
        }
        Ok(found(source, live))
    }

    /// The list is closed, or about to be: `None`. Else what is on the screen.
    async fn still_open(&self, run: &Run, list: &Opened) -> Option<Vec<RawSnapshot>> {
        let mut news = self.router.bus().subscribe();
        let within = match list.is_a_menu {
            true => MENU_CLOSES_WITHIN,
            false => CLOSES_WITHIN,
        };
        let end = Instant::now() + within;
        loop {
            let over = Instant::now() >= end;
            let now = self.raw_snapshot().await.ok();
            let now = now.filter(|now| list.is_in(now) && !run.cancel.is_cancelled())?;
            if over {
                return Some(now);
            }
            heard(run, &mut news, end.min(Instant::now() + LOOK_AGAIN)).await;
        }
    }

    /// Some browsers leave a list open when an entry of it is pressed without
    /// the pointer. It would take the next key.
    async fn close_list(
        &self,
        run: &mut Run,
        index: usize,
        t: &Resolved,
        list: &Opened,
        judged: &mut Judged<'_>,
    ) -> Result<(), StepEnd> {
        match self.still_open(run, list).await {
            Some(now) => self.push(run, index, &renewed(t, &now), judged).await,
            None => Ok(()),
        }
    }

    /// Nothing is chosen in the list of `t`: close it. The key for that goes
    /// to a menu first of all. The dialog around another list may take it.
    async fn leave_list(
        &self,
        run: &mut Run,
        index: usize,
        t: &Resolved,
        list: &Opened,
        app: &AppContext,
        judged: &mut Judged<'_>,
    ) {
        for key in [list.is_a_menu, !list.is_a_menu] {
            let now = self.raw_snapshot().await.unwrap_or_default();
            if !list.is_in(&now) || run.cancel.is_cancelled() {
                return;
            }
            // The step has failed already, and says why.
            if key && (run.mode != ExecMode::Drive || self.is_in_front(app).await) {
                let escape = KeyCombo::named(NamedKey::Escape);
                let dest = || self.key_dest(run, app);
                let _ = self.key(run, t.source, None, &escape, dest).await;
            } else {
                let _ = self.push(run, index, &renewed(t, &now), judged).await;
            }
            if self.still_open(run, list).await.is_none() {
                return;
            }
        }
    }

    // --------------------------------------------------------------- dates

    /// The fields that `t` is written into, if it is a date or a time, or one
    /// of them.
    async fn parts_of(
        &self,
        run: &Run,
        t: &Resolved,
        app: &AppContext,
    ) -> Result<DateParts, StepError> {
        let found = parts_among(&self.raw_snapshot().await?, t);
        let is_date = |r: &Role| of_a_date(r) && !r.is_text_input();
        if !found.0.is_empty() || !t.live.as_ref().is_some_and(|l| is_date(&l.role)) {
            return Ok(found);
        }
        // It may be in view by its edge, and its fields not at all. They come
        // there with the focus.
        Ok(parts_among(&self.whole(run, t.source, app).await, t))
    }

    /// Type `typed` into the field of a part of a date, and tell how that is
    /// then.
    async fn write_part(
        &self,
        run: &mut Run,
        index: usize,
        (source, part): (ElementSource, NativeHandle),
        typed: &str,
        app: &AppContext,
        judged: &mut Judged<'_>,
    ) -> Result<Option<LiveElement>, StepEnd> {
        let fail = |e| refused(index, e);
        let backend = self.backend(source).ok_or(StepError::NoBackend(source));
        let live = backend.map_err(fail)?.read_live(part).await;
        let live = live.map_err(|e| fail(e.into()))?;
        // Chrome on Windows and Linux has a 0 for one that is empty, too.
        let may_be_empty = typed == "00" && told(&live) == "0";
        if has_typed(&live, typed) && !may_be_empty {
            return Ok(Some(live));
        }
        let was = told(&live).to_string();
        let (keys, others) = keys_for(&live, typed);
        let field = found(source, live);
        self.focus_part(run, index, &field, judged).await?;
        self.has_keys_for(keys).map_err(fail)?;
        let dest = self.key_dest(run, app).map_err(fail)?;
        let since = self.router.bus().last_seq();
        let write = async |keys: &str| {
            for c in keys.chars() {
                let key = c.to_string();
                self.keyed(run, || self.input.type_text(&key, dest)).await?;
            }
            Ok(())
        };
        write(keys).await.map_err(fail)?;
        // The keys may be slower than the next request to the app. A month
        // may be shown by its name.
        let named = |l: &LiveElement| {
            let half = half_told(l).is_none_or(|half| half == typed);
            half && number_told(l).is_none() && !told(l).is_empty() && told(l) != was
        };
        let has = |l: &LiveElement| has_typed(l, typed) || named(l);
        let within = if others.is_some() {
            HALF_WITHIN
        } else {
            SHOWS_WITHIN
        };
        let mut now = self.read_until(run, &field, within, has).await;
        if let Some(keys) = others
            && now.as_ref().is_some_and(|l| !has(l))
            && !run.cancel.is_cancelled()
        {
            write(keys).await.map_err(fail)?;
            now = self.read_until(run, &field, SHOWS_WITHIN, has).await;
        }
        if run.cancel.is_cancelled() {
            return Err(self.stopped(run));
        }
        match now {
            Some(l) if !has(&l) => {
                let e = match told(&l).is_empty() {
                    true => "this was typed into the date, and it shows nothing",
                    false => "this was typed into the date, and it shows something else",
                };
                Err(fail(not_taken(e)))
            }
            Some(l) if has_typed(&l, typed) && !may_be_empty => Ok(Some(l)),
            // It does not tell whether the keys have arrived.
            now => {
                self.rest_unless_stopped(run, since).await;
                Ok(now)
            }
        }
    }

    /// Firefox tells its page of a date once the `last` part of it is full. If
    /// something comes after that, as the full stop in Korean ("2027. 01. 18."),
    /// most of its versions wait until it has lost the focus.
    async fn leave_part(
        &self,
        run: &mut Run,
        index: usize,
        source: ElementSource,
        last: NativeHandle,
        other: NativeHandle,
        judged: &mut Judged<'_>,
    ) -> Result<(), StepEnd> {
        let Some(backend) = self.backend(source) else {
            return Ok(());
        };
        let waits = |l: &LiveElement| {
            let safari = l.app.bundle_id.as_deref() == Some("com.apple.Safari");
            l.focused && l.app.url.is_some() && !safari && Part::is_all_of(&l.label)
        };
        let at = backend.read_live(last).await.ok().filter(waits);
        let to = backend.read_live(other).await.ok();
        for l in at.clone().and(to).into_iter().chain(at) {
            self.focus_part(run, index, &found(source, l), judged)
                .await?;
        }
        Ok(())
    }

    /// Put the focus in the field of a part. A click there does no more.
    async fn focus_part(
        &self,
        run: &mut Run,
        index: usize,
        field: &Resolved,
        judged: &mut Judged<'_>,
    ) -> Result<(), StepEnd> {
        // Only keys go in.
        let keys = Action::Key {
            combo: KeyCombo::named(NamedKey::Tab),
            target: None,
        };
        match self.ready_for(run, index, &keys, field, judged).await {
            Err(StepEnd::Stop(BatchStatus::Failed {
                error: StepError::Platform(PlatformError::Unsupported(_)),
                ..
            })) if may_point(run, field) => {}
            r => return r,
        }
        self.by_click(run, index, field, judged).await?;
        match &field.live {
            Some(l) => self.focus_arrives(run, field.source, l).await,
            None => Ok(()),
        }
        .map_err(|e| refused(index, e))
    }
}

mod names;
#[cfg(test)]
mod tests;

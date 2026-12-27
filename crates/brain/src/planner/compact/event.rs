//! The time of a new event, set in the form of GNOME's Calendar.
//!
//! That form begins as one for the whole day. The model learned that such a
//! calendar takes no time from it: it wrote the time into the title, and the
//! event stayed one for the whole day. So [`steps`] sets the time, before the
//! model is asked about the rest of the form.
//!
//! The form has had two shapes. Up to GNOME 47 there is a switch "All Day",
//! and rows "Starts" and "Ends" that open: inside are a box for the hour, one
//! for the minute and, on a clock of twelve hours, a menu with AM and PM.
//! Since GNOME 48 there is a choice of "All Day" and "Time Slot", with a field
//! "Start Time" that takes a time as text.

use deskmage_core::action::{Action, Target};
use deskmage_core::snapshot::{Element, Role};

use super::{Did, named, typed_into, upward};
use crate::task::hours::{Time, When, shown};

/// What to do next so that the form for a new event is one for `when`.
/// Nothing, if it is. `None`: there is no such form on the screen.
pub fn steps(elements: &[Element], when: &When) -> Option<Vec<Action>> {
    let form = Form { elements };
    // The form for an event that is there already has other words on top.
    form.one(&Role::StaticText, "New Event")?;
    form.rows(when).or_else(|| form.fields(when))
}

/// Whether `a` would take back the time that was set. The model is asked for
/// an event without one, and now and then it chooses "All Day" for that.
pub fn undoes(elements: &[Element], a: &Action, when: &When) -> bool {
    let form = Form { elements };
    if form.one(&Role::StaticText, "New Event").is_none() {
        return false;
    }
    let on = |target: &Target| {
        let e = elements.get(target.element?.index as usize)?;
        Some(e.label.trim())
    };
    match a {
        Action::Press { target } => on(target) == Some("All Day"),
        Action::SetValue { target, .. } => match on(target) {
            Some("Start Time") => true,
            Some("End Time") => when.end.is_some(),
            _ => false,
        },
        _ => false,
    }
}

/// What to fill in as well when `a` sets the day on which an event starts, so
/// that an event of one day stays one.
///
/// GNOME's Calendar moves the end along when the start comes after it, but not
/// well (48 to 50, `gcal-event-schedule.c`):
/// - It goes to a date in another year in two steps, first the year and then
///   the month, and the end stays where the first one took it: an event on
///   January 5 that is made in December ended in December of the next year.
/// - One for a whole day then ends on the day before it starts. As soon as the
///   cursor comes into the field for its end, the start moves there too, and
///   has to be put right again.
/// - One with a time is an hour long afterwards, however long it was.
pub fn end_too(elements: &[Element], a: &Action) -> Vec<Action> {
    let Action::SetValue { target, value } = a else {
        return Vec::new();
    };
    let form = Form { elements };
    let field = |name| form.one(&Role::TextField, name);
    // Other forms have fields of these names, too. Theirs are not touched.
    let its_own = form.one(&Role::RadioButton, "Time Slot").is_some();
    let (true, Some(start), Some(end)) = (its_own, field("Start Date"), field("End Date")) else {
        return Vec::new();
    };
    if target.element != Some(start.token) || start.value != end.value {
        return Vec::new();
    }
    let mut also = vec![set(end, value.clone())];
    let time = |e: &Element| shown(e.value.as_deref()?);
    match (field("Start Time"), field("End Time")) {
        (Some(from), Some(to)) => {
            let hour = time(from).and_then(|t| t.later(60));
            if hour.is_none() || hour != time(to) {
                also.extend(to.value.clone().map(|v| set(to, v)));
            }
        }
        _ => also.push(set(start, value.clone())),
    }
    also
}

/// Takes what [`end_too`] added out of what was done. The model wrote none of
/// it, and once it read of it, it began the event anew.
pub fn hide_ends(did: &mut Vec<Did>) {
    // The day an event was set to start on, and whether its end was, too.
    let mut start: Option<(String, bool)> = None;
    did.retain(|d| {
        let set = match d {
            Did::Step {
                action,
                failed: None,
                ..
            } => match &**action {
                Action::SetValue { target, value } => target.label.as_deref().zip(Some(value)),
                _ => None,
            },
            _ => None,
        };
        let Some((field, value)) = set else {
            start = None;
            return true;
        };
        match (field, &mut start) {
            ("End Date", Some((day, ended))) if day == value && !*ended => {
                *ended = true;
                false
            }
            ("Start Date", Some((day, true))) if day == value => false,
            ("End Time", Some((_, true))) => false,
            _ => {
                start = (field == "Start Date").then(|| (value.clone(), false));
                true
            }
        }
    });
}

fn press(e: &Element) -> Action {
    Action::Press { target: named(e) }
}

fn set(e: &Element, value: String) -> Action {
    Action::SetValue {
        target: named(e),
        value,
    }
}

struct Form<'a> {
    elements: &'a [Element],
}

impl<'a> Form<'a> {
    fn all(&self) -> impl Iterator<Item = &'a Element> + use<'a> {
        self.elements.iter()
    }

    /// The first element of this role with this name.
    fn one(&self, role: &Role, name: &str) -> Option<&'a Element> {
        self.all()
            .find(|e| e.role == *role && e.label.trim() == name)
    }

    /// What is inside of `e`.
    fn inside(&self, e: &Element) -> impl Iterator<Item = &'a Element> + use<'a> {
        let (elements, root) = (self.elements, e.token.index as usize);
        let within = move |i: usize| upward(elements, i).skip(1).any(|a| a == root);
        let all = elements.iter().enumerate();
        all.filter(move |(i, _)| within(*i)).map(|(_, e)| e)
    }

    /// The form with a switch, and rows that open.
    fn rows(&self, when: &When) -> Option<Vec<Action>> {
        let whole_day = self
            .all()
            .find(|e| e.role != Role::Row && e.label.trim() == "All Day" && e.value.is_some())?;
        let starts = self.one(&Role::Row, "Starts")?;
        let ends = self.one(&Role::Row, "Ends")?;
        if whole_day.value.as_deref() == Some("1") {
            let mut steps = vec![press(whole_day)];
            if self.boxes(starts).is_none() {
                steps.push(press(self.head(starts)));
            }
            return Some(steps);
        }
        let wanted = [(starts, Some(when.start)), (ends, when.end)];
        for (row, time) in wanted.into_iter().filter_map(|(r, t)| Some((r, t?))) {
            let steps = self.row(row, time);
            if !steps.is_empty() {
                return Some(steps);
            }
        }
        Some(Vec::new())
    }

    /// The form with a choice of two, and fields that take a time as text.
    fn fields(&self, when: &When) -> Option<Vec<Action>> {
        let slot = self.one(&Role::RadioButton, "Time Slot")?;
        if slot.value.as_deref() != Some("1") {
            return Some(vec![press(slot)]);
        }
        let field = |name| self.one(&Role::TextField, name);
        let start = field("Start Time")?;
        let mut wanted = vec![(start, when.start)];
        if let Some(end) = when.end {
            wanted.push((field("End Time")?, end));
        }
        let mut steps = Vec::new();
        for (field, time) in wanted {
            let now = field.value.as_deref().unwrap_or_default();
            if shown(now) == Some(time) {
                continue;
            }
            // It takes them as it writes them.
            let text = match now.contains(char::is_alphabetic) {
                true => time.to_string(),
                false => format!("{:02}:{:02}", time.hour, time.minute),
            };
            // The form reads a field when the cursor comes into it, and when
            // it leaves.
            steps.extend([set(field, text), press(field)]);
        }
        if let Some(title) = field("Title").filter(|_| !steps.is_empty()) {
            steps.push(press(title));
        }
        Some(steps)
    }

    /// The part of a row that is always there, and opens the rest.
    fn head(&self, row: &'a Element) -> &'a Element {
        let same = |e: &&Element| e.role == Role::Row && e.label == row.label;
        self.inside(row).find(same).unwrap_or(row)
    }

    /// The boxes for the hour and the minute.
    fn boxes(&self, row: &Element) -> Option<(&'a Element, &'a Element)> {
        let number = |e: &&Element| {
            let value = e.value.as_deref().unwrap_or_default();
            typed_into(e) && value.len() <= 2 && value.parse::<u32>().is_ok()
        };
        let mut boxes = self.inside(row).filter(number);
        Some((boxes.next()?, boxes.next()?))
    }

    fn row(&self, row: &'a Element, time: Time) -> Vec<Action> {
        let head = self.head(row);
        // "Tomorrow, 10:00 am"
        let told = |e: &Element| shown(e.label.rsplit_once(", ")?.1);
        let shown = self.inside(head).find_map(told);
        let boxes = self.boxes(row);
        let Some((hour, minute)) = boxes else {
            return match shown == Some(time) {
                true => Vec::new(),
                false => vec![press(head)],
            };
        };
        if shown == Some(time) {
            // It is closed again, and the cursor is back in the title: the
            // model knows the form so.
            let title = self.one(&Role::TextField, "Title");
            return [Some(head), title]
                .into_iter()
                .flatten()
                .map(press)
                .collect();
        }
        let half = self.inside(row).find(|e| {
            matches!(e.role, Role::Button | Role::ComboBox) && is_half(&e.label).is_some()
        });
        let (hours, wanted) = match half {
            Some(_) => (time.on_a_clock(), Some(time.hour >= 12)),
            None => (time.hour, None),
        };
        let half = half
            .filter(|menu| is_half(&menu.label) != wanted)
            .map(|menu| {
                let other = |e: &&Element| e.role == Role::Row && is_half(&e.label) == wanted;
                press(self.inside(row).find(other).unwrap_or(menu))
            });
        // An end that comes before the start would move that: it is 10 PM on
        // its way to 5 PM, and not 5 AM.
        if row.label.trim() == "Ends"
            && let Some(half) = half
        {
            return vec![half];
        }
        let mut steps = Vec::new();
        for (e, n) in [(hour, hours), (minute, time.minute)] {
            if e.value.as_deref().and_then(|v| v.parse().ok()) != Some(n) {
                steps.push(set(e, n.to_string()));
            }
        }
        steps.extend(half);
        steps
    }
}

/// Whether it is the second half of the day.
fn is_half(label: &str) -> Option<bool> {
    match label.trim() {
        "AM" => Some(false),
        "PM" => Some(true),
        _ => None,
    }
}

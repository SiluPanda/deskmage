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

use deskmage_core::action::Action;
use deskmage_core::snapshot::{Element, Role};

use super::{named, typed_into, upward};
use crate::task::hours::{Time, When, shown};

/// What to do next so that the form for a new event is one for `when`.
/// Nothing, if it is. `None`: there is no such form on the screen.
pub fn steps(elements: &[Element], when: &When) -> Option<Vec<Action>> {
    let form = Form { elements };
    // The form for an event that is there already has other words on top.
    form.one(&Role::StaticText, "New Event")?;
    form.rows(when).or_else(|| form.fields(when))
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
            // It is closed again: the model knows it so.
            return vec![press(head)];
        }
        let half = self.inside(row).find(|e| {
            matches!(e.role, Role::Button | Role::ComboBox) && is_half(&e.label).is_some()
        });
        let (hours, wanted) = match half {
            Some(_) => (time.on_a_clock(), Some(time.hour >= 12)),
            None => (time.hour, None),
        };
        let mut steps = Vec::new();
        for (e, n) in [(hour, hours), (minute, time.minute)] {
            if e.value.as_deref().and_then(|v| v.parse().ok()) != Some(n) {
                steps.push(set(e, n.to_string()));
            }
        }
        if let Some(menu) = half
            && is_half(&menu.label) != wanted
        {
            let other = |e: &&Element| e.role == Role::Row && is_half(&e.label) == wanted;
            steps.push(press(self.inside(row).find(other).unwrap_or(menu)));
        }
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

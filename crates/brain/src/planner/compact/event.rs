//! A new event in GNOME's Calendar: its time, its day, and whether the
//! calendar has it as it was filled in.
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
//!
//! Since then a press on a day of the month opens a small window for a new
//! event, too. The model presses the day and then "Add Event", which leaves
//! that window open, and the form behind it misses the days that are filled in
//! there: every event went on the day of today. So the day is left out
//! ([`on_a_day`]), and such a window is closed ([`close`]).

use deskmage_core::action::{Action, Target};
use deskmage_core::keys::KeyCombo;
use deskmage_core::snapshot::{Element, Role};

use super::{Did, month, named, typed_into, upward};
use crate::task::days::{Day, MONTHS, Notation, begins_a_weekday};
use crate::task::hours::{Time, When, shown};

/// What a step was that worked.
fn done(d: &Did) -> Option<&Action> {
    match d {
        Did::Step {
            action,
            failed: None,
            ..
        } => Some(action),
        _ => None,
    }
}

/// Whether `a` presses a day on the page of a month. Its name is not looked
/// at: the model gives the right number, and calls the day "TUE".
pub fn on_a_day(elements: &[Element], a: &Action) -> bool {
    let Action::Press { target } = a else {
        return false;
    };
    let i = target.element.map_or(usize::MAX, |t| t.index as usize);
    let Some(e) = elements.get(i) else {
        return false;
    };
    let mut around = upward(elements, i).map(|a| &elements[a]);
    // In each day is a button for more events. It has no name without any.
    let day = match e.role {
        Role::Cell => true,
        Role::Button => e.label.trim().is_empty() && around.any(|a| a.role == Role::Cell),
        _ => false,
    };
    day && around.any(|a| a.role == Role::Group && a.label.trim() == "Month")
}

/// Whether `a` opens the form for a new event.
pub fn opens_the_form(a: &Action) -> bool {
    matches!(a, Action::Press { target } if target.label.as_deref() == Some("Add Event"))
}

/// What closes the small window for a new event that a press on a day opened.
/// It takes no time, and an event from it lasts until the next midnight.
pub fn close(elements: &[Element], did: &[Did]) -> Option<Action> {
    let form = Form { elements };
    form.one(&Role::Button, "Edit Details")?;
    form.all()
        .find(|e| e.role == Role::StaticText && e.label.starts_with("New Event "))?;
    match done(did.last()?)? {
        Action::Press { .. } | Action::Click { .. } => Some(escape()?),
        _ => None,
    }
}

fn escape() -> Option<Action> {
    let combo: KeyCombo = "escape".parse().ok()?;
    Some(Action::Key {
        combo,
        target: None,
    })
}

/// Takes what [`close`] did out of what was done.
pub fn hide_closing(did: &mut Vec<Did>) {
    let escape = escape();
    let mut pressed = false;
    did.retain(|d| {
        let a = done(d);
        let ours = pressed && a.is_some() && a == escape.as_ref();
        pressed = matches!(a, Some(Action::Press { .. } | Action::Click { .. }));
        !ours
    });
}

/// An event as it was filled in, before "Save" was pressed.
#[derive(Debug, Default, PartialEq)]
pub struct Made {
    title: String,
    /// When it starts and ends, as the fields take a day: "1/5/27".
    first: Option<String>,
    last: Option<String>,
}

/// The last event that was made.
pub fn made(did: &[Did]) -> Option<Made> {
    let (mut form, mut made) = (Made::default(), None);
    for a in did.iter().filter_map(done) {
        match a {
            Action::SetValue { target, value } => match target.label.as_deref() {
                Some("Title") => form.title = value.trim().to_string(),
                Some("Start Date") => form.first = Some(value.clone()),
                Some("End Date") => form.last = Some(value.clone()),
                _ => {}
            },
            Action::Press { target } if target.label.as_deref() == Some("Save") => {
                let filled = std::mem::take(&mut form);
                made = Some(filled).filter(|m| !m.title.is_empty()).or(made);
            }
            _ => {}
        }
    }
    made
}

/// The events on a page of the calendar, if it is one: what each is called,
/// and on the next line "01/05/27, 10:00 - 11:00", or only days.
pub fn on_page(elements: &[Element]) -> Option<Vec<&str>> {
    let form = Form { elements };
    form.one(&Role::Button, "Add Event")?;
    let with_a_day = |e: &&Element| {
        let at = e.label.split_once('\n').map_or("", |(_, at)| at);
        e.role == Role::Button && at.starts_with(|c: char| c.is_ascii_digit())
    };
    let events = form.all().filter(with_a_day);
    Some(events.map(|e| e.label.as_str()).collect())
}

/// The same on a page of weeks, which tells the day by where an event is
/// ([`month::events`]): "Rent", and on the next line "Saturday January 2".
pub fn on_weeks(elements: &[Element]) -> impl Iterator<Item = String> + '_ {
    let days = month::events(elements).into_iter();
    days.map(|(i, day)| format!("{}\n{day}", elements[i].label.trim()))
}

/// What is wrong, if the calendar does not have the event that was `made` where
/// it was to go. `before` are the events that were there already. `day`: the one
/// that it was to be on.
pub fn misplaced(
    elements: &[Element],
    before: &[String],
    made: &Made,
    when: Option<&When>,
    day: Option<Day>,
) -> Option<String> {
    let all: Vec<String> = on_page(elements)?.into_iter().map(str::to_string).collect();
    let all: Vec<String> = all.into_iter().chain(on_weeks(elements)).collect();
    let new = all.iter().filter(|e| {
        let was_there = before.contains(e);
        !was_there && e.lines().next() == Some(made.title.as_str())
    });
    let places: Vec<&str> = new.filter_map(|e| e.lines().nth(1)).collect();
    let right = places
        .iter()
        .any(|at| match at.split(' ').next().and_then(begins_a_weekday) {
            Some(_) => day.is_none_or(|d| is_on(at, d)),
            None => made.is_at(at, when),
        });
    places.first().filter(|_| !right).map(|at| {
        format!(
            "The calendar has \"{}\" for {at}, which is not what you asked for. Please correct it \
             there.",
            made.title
        )
    })
}

/// Whether `at`, as [`on_weeks`] has it, is `day`.
fn is_on(at: &str, day: Day) -> bool {
    let day = format!("{} {}", MONTHS[day.month], day.day);
    at.split_once(' ').is_some_and(|(_, at)| at == day)
}

impl Made {
    /// Whether `at` is where it was to go: "01/05/27", "01/05/27 - 01/08/27",
    /// "01/05/27, 10:00 - 11:00", "01/05/27 22:00 - 01/06/27 02:00".
    fn is_at(&self, at: &str, when: Option<&When>) -> bool {
        // 27 and 2027 are the same year.
        let numbers = |day: &str| -> Vec<u32> {
            let parts = day.split(|c: char| !c.is_ascii_digit());
            parts
                .filter_map(|n| n.parse().ok())
                .map(|n: u32| n % 100)
                .collect()
        };
        let (from, to) = at.split_once(" - ").unwrap_or((at, ""));
        let (first, start) = from.split_once([',', ' ']).unwrap_or((from, ""));
        let first = numbers(first);
        let (last, end) = to.split_once(' ').unwrap_or((to, ""));
        let (last, end) = match numbers(last) {
            last if last.len() == first.len() => (last, end),
            _ => (first.clone(), to),
        };
        // A day that is written in another way tells nothing.
        let same = |day: &Option<String>, shown: &[u32]| {
            let day = day.as_deref().map(numbers);
            day.is_none_or(|d| d.len() != shown.len() || d == shown)
        };
        let in_time =
            |w: &When| shown(start) == Some(w.start) && (w.end.is_none() || shown(end) == w.end);
        same(&self.first, &first) && same(&self.last, &last) && when.is_none_or(in_time)
    }
}

/// What to do next so that the form for a new event is one for `when`.
/// Nothing, if it is. `None`: there is no such form on the screen.
pub fn steps(elements: &[Element], when: &When) -> Option<Vec<Action>> {
    let form = Form { elements };
    // The form for an event that is there already has other words on top.
    form.one(&Role::StaticText, "New Event")?;
    form.rows(when).or_else(|| form.fields(when))
}

/// The same for an event on all days from `first` to `last`. The model chooses
/// the day on which an event starts, and then saves it: "Holiday from January 15
/// to January 18" was one on January 15. `known`: how this form writes a day, if
/// it has told before.
pub fn on_days(
    elements: &[Element],
    days: [Day; 2],
    today: Day,
    known: Option<Notation>,
) -> Option<Days> {
    let form = Form { elements };
    form.one(&Role::StaticText, "New Event")?;
    form.rows_on(days, today, known, None)
        .or_else(|| form.fields_on(days, today, known))
}

/// The same for an event on `day` alone, where the form begins on today: a small
/// model that did not see the day there cancelled it, or saved an event on today.
/// With the time in `when`, if it has one. `None`: that is left to the model, as
/// it is in the form with fields.
pub fn on_one(
    elements: &[Element],
    day: Day,
    when: Option<&When>,
    today: Day,
    known: Option<Notation>,
) -> Option<Days> {
    let form = Form { elements };
    form.one(&Role::StaticText, "New Event")?;
    let starts = form.one(&Role::Row, "Starts")?;
    let shown = form.told(starts).map(|e| day_of(&e.label));
    let is_on = |text: &str| {
        let is =
            |d: Day| d == today && text == "Today" || known.is_some_and(|n| n.write(d) == text);
        text == "Tomorrow" && day == today.after(1)
            || day.is_this(text, today)
            || is(today)
            || is(day)
    };
    // 01/01/27 does not tell which is the month, and 02/01/27 can be today.
    let of = |d: Day| (d.day, d.month as u32 + 1);
    let (now, then) = (of(today), of(day));
    let is_unclear = known.is_none() && (now.0 == now.1 || then == (now.1, now.0));
    if day == today || is_unclear || !shown.clone().any(is_on) {
        return None;
    }
    let steps = match when {
        Some(when) => Some(form.rows(when)?),
        None => None,
    };
    // It is one with a time first: until then, no row has a place for that.
    if let Some(steps) = steps.clone().filter(|_| form.is_for_a_whole_day()) {
        return Some(Days {
            steps,
            ..Days::default()
        });
    }
    // It lasts an hour, if nothing else is said.
    let is_late = |w: &When| w.end.is_none() && w.start.hour == 23;
    let last = match when.is_some_and(is_late) {
        true => day.after(1),
        false => day,
    };
    let days = form.rows_on([day, last], today, known, when)?;
    match steps {
        Some(steps) if days.steps.is_empty() => Some(Days { steps, ..days }),
        _ => Some(days),
    }
}

/// The day of "Tomorrow, 10:00 am".
fn day_of(told: &str) -> &str {
    let (day, time) = told.rsplit_once(", ").unwrap_or((told, ""));
    match shown(time) {
        Some(_) => day.trim(),
        None => told.trim(),
    }
}

/// What is to be done about the days of an event.
#[derive(Debug, Default)]
pub struct Days {
    pub steps: Vec<Action>,
    /// How the form writes a day, if that can be told.
    pub notation: Option<Notation>,
    /// The form shows both days.
    pub are_set: bool,
}

/// The hint for a model that would save an event without a name. Only told to
/// do something else, it asked what to call the trip.
pub const NAME_IT: &str = "Fill in “Title”.";

/// The steps that save a new event which has no name yet, and that give it up,
/// as the model writes them. Asked for a trip on February 12, a small model
/// saved one without a name and said that it was in the calendar. Another one
/// pressed "Cancel" as soon as the form was there, and opened it again.
pub fn nameless(elements: &[Element], request: &str) -> Option<Vec<String>> {
    let form = Form { elements };
    form.one(&Role::StaticText, "New Event")?;
    let title = form.one(&Role::TextField, "Title")?;
    let save = form.one(&Role::Button, "Save")?;
    let named = title.value.as_deref().is_some_and(|t| !t.trim().is_empty());
    if named {
        return None;
    }
    let line = |b: &Element| format!("press {} \"{}\"", b.token.index, b.label);
    let cancel = form.one(&Role::Button, "Cancel");
    let cancel = cancel.filter(|_| !request.to_lowercase().contains("cancel"));
    Some([save].into_iter().chain(cancel).map(line).collect())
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
            let (start, end) = (time(from), time(to));
            let hour = start.and_then(|t| t.later(60));
            // One before the start is still to be moved by the calendar.
            if end > start && end != hour {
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
        // What is written in a field is not read while the cursor is there.
        let mut unread = false;
        for (field, time) in wanted {
            let now = field.value.as_deref().unwrap_or_default();
            if shown(now) == Some(time) {
                unread |= field.focused;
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
        if let Some(title) = field("Title").filter(|_| unread || !steps.is_empty()) {
            steps.push(press(title));
        }
        Some(steps)
    }

    /// What the part of a row that is always there says beside its name.
    fn told(&self, row: &'a Element) -> impl Iterator<Item = &'a Element> + Clone + use<'a> {
        let texts = self.inside(self.head(row));
        let texts = texts.filter(|e| e.role == Role::StaticText && e.label != row.label);
        texts.collect::<Vec<_>>().into_iter()
    }

    fn is_for_a_whole_day(&self) -> bool {
        let on = |e: &Element| e.label.trim() == "All Day" && e.value.as_deref() == Some("1");
        self.all().any(on)
    }

    /// The form with rows that open: inside is a field for the day. `when`: what
    /// [`Form::row`] sets after that, and closes the row.
    fn rows_on(
        &self,
        days: [Day; 2],
        today: Day,
        known: Option<Notation>,
        when: Option<&When>,
    ) -> Option<Days> {
        let rows = [
            self.one(&Role::Row, "Starts")?,
            self.one(&Role::Row, "Ends")?,
        ];
        let told = |row| self.told(row);
        let field = |row: &Element| {
            let date = |e: &&Element| {
                let value = e.value.as_deref().unwrap_or_default();
                let parts: Vec<&str> = value.split(['/', '.', '-']).collect();
                typed_into(e) && parts.len() == 3 && parts.iter().all(|n| n.parse::<u32>().is_ok())
            };
            self.inside(row).find(date)
        };
        let shown = rows.iter().flat_map(|row| {
            let value = field(row).and_then(|e| e.value.as_deref());
            told(row).map(|e| day_of(&e.label)).chain(value)
        });
        let shown: Vec<&str> = shown.collect();
        // How it writes a day, it tells as soon as it shows one of these.
        let notation = known.or_else(|| written_as(&shown, days, today));
        let is = |text: &str, day: Day| match day_of(text) {
            "Today" => day == today,
            "Tomorrow" => day == today.after(1),
            text => day.is_this(text, today) || notation.is_some_and(|n| n.write(day) == text),
        };
        let are_set =
            (rows.iter().zip(days)).all(|(row, day)| told(row).any(|e| is(&e.label, day)));
        let to_do = |steps: Vec<Action>| {
            Some(Days {
                steps,
                notation,
                are_set,
            })
        };
        let timed = [when.is_some(), when.is_some_and(|w| w.end.is_some())];
        for ((row, day), is_timed) in rows.into_iter().zip(days).zip(timed) {
            let right = told(row).any(|e| is(&e.label, day));
            let head = self.head(row);
            let title = self.one(&Role::TextField, "Title");
            match field(row) {
                None if right => {}
                None => return to_do(vec![press(head)]),
                Some(_) if right && is_timed => {}
                // It is closed again, as in [`Form::row`].
                Some(_) if right => {
                    return to_do(std::iter::once(head).chain(title).map(press).collect());
                }
                // What is written there is read when the cursor leaves it.
                Some(field) => {
                    let Some(notation) = notation else {
                        return to_do(Vec::new());
                    };
                    let mut steps = vec![set(field, notation.write(day)), press(field)];
                    steps.extend(title.map(press));
                    return to_do(steps);
                }
            }
        }
        to_do(Vec::new())
    }

    /// The form with a field for each of the two days.
    fn fields_on(&self, days: [Day; 2], today: Day, known: Option<Notation>) -> Option<Days> {
        self.one(&Role::RadioButton, "Time Slot")?;
        let field = |name| self.one(&Role::TextField, name);
        let fields = [field("Start Date")?, field("End Date")?];
        let shown = fields.map(|e| e.value.as_deref().unwrap_or_default());
        let Some(notation) = known.or_else(|| written_as(&shown, days, today)) else {
            return Some(Days::default());
        };
        let mut steps = Vec::new();
        // What is written in a field is not read while the cursor is there.
        let mut unread = false;
        for (field, day) in fields.into_iter().zip(days) {
            let text = notation.write(day);
            if field.value.as_deref() == Some(text.as_str()) {
                unread |= field.focused;
                continue;
            }
            steps.extend([set(field, text), press(field)]);
        }
        let are_set = steps.is_empty();
        if let Some(title) = field("Title").filter(|_| unread || !steps.is_empty()) {
            steps.push(press(title));
        }
        Some(Days {
            steps,
            notation: Some(notation),
            are_set,
        })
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

/// How the form writes a day, if it shows one of these. On January 2, "1/2/27"
/// is that day, or February 1 with the day first: that tells nothing, if it is
/// to be February 1.
fn written_as(shown: &[&str], days: [Day; 2], today: Day) -> Option<Notation> {
    let known = [days[0], days[1], today];
    let all = shown.iter().flat_map(|t| known.map(|d| (t, d)));
    let mut all = all.filter_map(|(text, day)| Notation::of(text, day));
    let first = all.next()?;
    all.all(|n| n.order == first.order).then_some(first)
}

/// Whether it is the second half of the day.
fn is_half(label: &str) -> Option<bool> {
    match label.trim() {
        "AM" => Some(false),
        "PM" => Some(true),
        _ => None,
    }
}

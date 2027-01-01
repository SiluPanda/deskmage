//! What came of the press on the button that ends a form.
//!
//! A click beside an open list only closes the list, and some buttons do
//! nothing. The form is not saved then, and "done" would be wrong. So the page
//! is compared with what it was before, and where what is in view shows nothing,
//! all of its text: it can say so where one has to scroll to. A page may also
//! take a moment. If there is nothing in the end, the user has to look. The
//! button is not pressed again: the form may have been sent all the same.
//!
//! What is around a page has news of its own: Chrome tells how much memory a tab
//! takes, anew every two minutes. And a Mac's menu bar cannot be read while a
//! list is open, so it seems to come up when the list closes.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use deskmage_core::action::{Action, Condition};
use deskmage_core::firewall::normalize::label_key;
use deskmage_core::snapshot::{Element, ElementSource, Role, Snapshot};
use deskmage_core::under::is_tooltip;

use super::super::{Did, TaskView, upward};
use super::form::{is_a_box, is_a_field};
use super::{is_a_wait, title};

/// So long a page may take to show something: its server has to answer first.
const ANSWERS_WITHIN: Duration = Duration::from_secs(3);
/// So often it waits in that time. Some pages tell of changes without end, and
/// none can be seen.
const WAITS: u32 = 10;

/// A press on the button that ends a form.
#[derive(Clone)]
pub struct Pressed {
    pub button: String,
    /// What was on the screen just before, and where in it the button is.
    before: Arc<Snapshot>,
    at: usize,
    /// The lines of all of the page that would pass for a sign of it, just
    /// before: the keys. `None`: it was not read.
    told: Option<Vec<String>>,
    /// Until when it waits for something to see, and how often it did.
    until: Option<Instant>,
    waits: u32,
}

impl Pressed {
    /// `view` is what there is just before the press on `button` in it.
    pub fn new(button: &Element, view: &TaskView) -> Option<Pressed> {
        Some(Pressed {
            button: button.label.clone(),
            before: view.screen.clone()?,
            at: button.token.index as usize,
            told: view.text.as_deref().map(signs_in),
            until: None,
            waits: 0,
        })
    }

    /// Whether something is to be seen in `now` that was not there before, or
    /// the button is gone. What else is gone is no sign that the form was taken:
    /// a click that goes astray closes an open list, too. Nor is a cursor that
    /// has moved, a menu or a tooltip that came up, or another value in a field:
    /// the click can hit an entry of that list, and some fields write a number
    /// in their own way once the cursor leaves them.
    pub fn shows_in(&self, now: &Snapshot) -> bool {
        let (was, is) = (&self.before.elements, &now.elements);
        let button = was.get(self.at).map(shown);
        let buttons = |all: &[Element]| all.iter().filter(|e| Some(shown(e)) == button).count();
        let new = missing(is, was);
        let of_a_page = self.at < was.len() && is_in(was, self.at, |r| *r == Role::WebArea);
        let is_another_value = |i: usize| {
            let field = upward(is, i).map(|a| &is[a]).find(|e| is_a_field(&e.role));
            field.is_some_and(|f| {
                // An empty one is a form that starts anew.
                let holds = f.value.as_deref().is_some_and(|v| !v.is_empty());
                (holds || is_a_box(&f.role))
                    && was.iter().any(|e| e.role == f.role && e.label == f.label)
            })
        };
        let is_sign = |i: usize| {
            let mut came_up = upward(is, i).filter(|a| new.contains(a));
            let counts = match of_a_page {
                true => is_in(is, i, |r| matches!(r, Role::WebArea | Role::Dialog)),
                false => !is_in(is, i, |r| is_menu(r, &["menu_bar"])),
            };
            let passes = |r: &Role| is_tooltip(r) || is_menu(r, &["menu", "menu_bar"]);
            counts && !is_another_value(i) && !came_up.any(|a| passes(&is[a].role))
        };
        let by_its_window = match of_a_page {
            // The page has its title, too. That of a browser's window can also
            // say that a tab plays a sound.
            true => open_windows(is) > open_windows(was),
            false => title(&self.before) != title(now),
        };
        by_its_window || buttons(is) < buttons(was) || new.iter().any(|i| is_sign(*i))
    }

    /// Whether all of the page's text says that it took the form, in a line
    /// that was not there before. Nobody sees that one, so its words count: it
    /// can also say what is wrong.
    pub fn is_told(&self, view: &TaskView) -> bool {
        let now = view.text.as_deref().map(signs_in);
        let both = self.told.as_ref().zip(now);
        both.is_some_and(|(before, now)| now.iter().any(|line| !before.contains(line)))
    }

    /// The same, or a line in view says so that was not there before.
    pub fn is_said(&self, view: &TaskView) -> bool {
        let signs = |all: &[Element]| -> Vec<String> {
            let texts = all.iter().filter(|e| !e.role.is_activatable());
            texts.filter_map(|e| sign(&e.label)).collect()
        };
        let before = signs(&self.before.elements);
        let now = view.screen.as_deref().map(|now| signs(&now.elements));
        let is_new = |s: &String| !before.contains(s);
        now.is_some_and(|now| now.iter().any(is_new)) || self.is_told(view)
    }

    /// The step that waits for something to see. `None`: there was time
    /// enough for that.
    pub fn wait(&mut self, did: &[Did]) -> Option<Action> {
        let now = Instant::now();
        let until = *self.until.get_or_insert(now + ANSWERS_WITHIN);
        let left = until.saturating_duration_since(now).as_millis();
        let ran_out = matches!(did.last(), Some(d @ Did::Step { failed: Some(_), .. })
            if is_a_wait(d));
        if ran_out || left == 0 || self.waits == WAITS {
            return None;
        }
        self.waits += 1;
        Some(Action::WaitFor {
            any: vec![Condition::AxChanged(true)],
            all: Vec::new(),
            timeout_ms: u32::try_from(left).unwrap_or(u32::MAX),
        })
    }
}

/// Whether the element at `i`, or one around it, is what `of` says.
fn is_in(elements: &[Element], i: usize, of: impl Fn(&Role) -> bool) -> bool {
    upward(elements, i).any(|a| of(&elements[a].role))
}

fn is_menu(role: &Role, names: &[&str]) -> bool {
    matches!(role, Role::Other(name) if names.contains(&&**name))
}

/// How many windows and dialogs are open. A page's own do not count.
fn open_windows(elements: &[Element]) -> usize {
    let is_one = |i: &usize| {
        matches!(elements[*i].role, Role::Window | Role::Dialog)
            && !is_in(elements, *i, |r| *r == Role::WebArea)
    };
    (0..elements.len()).filter(is_one).count()
}

/// What someone sees of an element, apart from where it is and whether the
/// cursor is there.
fn shown(e: &Element) -> (ElementSource, &Role, &str, Option<&str>, bool, bool) {
    let value = e.value.as_deref();
    (e.source, &e.role, &e.label, value, e.enabled, e.selected)
}

/// Those of `these` that are not in `others`. Of several that look the same it
/// is the last ones.
fn missing(these: &[Element], others: &[Element]) -> HashSet<usize> {
    let mut left: HashMap<_, usize> = HashMap::new();
    for e in others {
        *left.entry(shown(e)).or_default() += 1;
    }
    let is_missing = |i: &usize| match left.get_mut(&shown(&these[*i])) {
        Some(n) if *n > 0 => {
            *n -= 1;
            false
        }
        _ => true,
    };
    (0..these.len()).filter(is_missing).collect()
}

/// The lines of `text` that say that a form was taken, as in "Your message was
/// sent.": the keys.
fn signs_in(text: &str) -> Vec<String> {
    text.lines().filter_map(sign).collect()
}

/// The key of `line`, if it says that a form was taken. A long one is about
/// something else, such as what becomes of the data.
fn sign(line: &str) -> Option<String> {
    const LONG: usize = 100;
    const TAKEN: [&str; 12] = [
        "saved",
        "submitted",
        "sent",
        "received",
        "registered",
        "booked",
        "confirmed",
        "success",
        "successful",
        "successfully",
        "thank",
        "thanks",
    ];
    // (The "t" is what is left of "wasn't".)
    const NOT: [&str; 9] = [
        "not", "no", "nothing", "never", "cannot", "unable", "failed", "error", "t",
    ];
    if line.chars().count() > LONG {
        return None;
    }
    let key = label_key(line);
    let has = |words: &[&str]| key.split(' ').any(|w| words.contains(&w));
    (has(&TAKEN) && !has(&NOT)).then_some(key)
}

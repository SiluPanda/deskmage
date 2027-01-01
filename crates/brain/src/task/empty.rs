//! A form is not sent before it is filled in.
//!
//! Asked to "apply for the job as Dana, dana@example.com", a small model pressed
//! "Apply now" first, then filled in the fields, and pressed it again: an empty
//! form went out, and after it another. So a press that sends something has to
//! wait while fields of its form are empty, and the planner is told which. It
//! waits once. A planner that presses again may mean it: some fields can stay
//! empty.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use deskmage_core::action::{Action, MouseButton};
use deskmage_core::firewall::normalize::label_key;
use deskmage_core::firewall::{names_a_search, sends};
use deskmage_core::platform::LiveElement;
use deskmage_core::runner::{FormCheck, page_or_dialog};
use deskmage_core::snapshot::{Element, ElementSource, Role, Snapshot};

use crate::planner::compact::form::{self, By, Field, Takes};
use crate::planner::compact::{quote, short, upward};

/// So many empty fields are named, and the others counted.
const NAMED: usize = 4;

/// What a task has filled in so far, and which presses had to wait.
#[derive(Default)]
pub(super) struct Forms {
    /// The steps that run now are from a planner with rules of its own for a
    /// form ([`Planner::fills_in`](crate::planner::Planner::fills_in)).
    own_rules: AtomicBool,
    known: Mutex<Known>,
}

#[derive(Default)]
struct Known {
    answered: Vec<Answered>,
    /// The name of the button, and those of the fields that were empty.
    waited: Vec<(String, Vec<String>)>,
}

/// A field that a step wrote into, or a radio button that it pressed.
struct Answered {
    source: ElementSource,
    identity: u64,
    role: Role,
    label: String,
}

impl Answered {
    fn is(&self, e: &Element) -> bool {
        let same = match self.identity {
            // Some apps do not tell which is which.
            0 => e.role == self.role && e.label == self.label,
            it => e.identity == it,
        };
        same && e.source == self.source
    }
}

impl Forms {
    /// Before the steps of another reply run.
    pub(super) fn next_steps(&self, own_rules: bool) {
        self.own_rules.store(own_rules, Ordering::SeqCst);
    }

    fn known(&self) -> std::sync::MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl FormCheck for Forms {
    fn done(&self, action: &Action, source: ElementSource, on: &LiveElement) {
        let answers = match action {
            Action::SetValue { .. } | Action::Type { .. } => true,
            Action::Click { button, .. } if *button == MouseButton::Right => false,
            Action::Press { .. } | Action::Click { .. } | Action::FocusOrClick { .. } => {
                on.role == Role::RadioButton
            }
            _ => false,
        };
        if answers {
            self.known().answered.push(Answered {
                source,
                identity: on.identity,
                role: on.role.clone(),
                label: on.label.clone(),
            });
        }
    }

    fn holds(&self, screen: &Snapshot, button: usize, into: Option<usize>) -> Option<String> {
        if self.own_rules.load(Ordering::SeqCst) {
            return None;
        }
        let mut known = self.known();
        let empty = known.empty(&screen.elements, button, into);
        let press = (screen.elements[button].label.clone(), empty);
        if press.1.is_empty() || known.waited.contains(&press) {
            return None;
        }
        let says = still_empty(&press.1);
        known.waited.push(press);
        Some(says)
    }
}

/// What the planner is told.
fn still_empty(fields: &[String]) -> String {
    let named = fields.iter().take(NAMED).map(|f| quote(&short(f)));
    let named: Vec<String> = named.collect();
    let more = match fields.len().saturating_sub(NAMED) {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    format!("still empty: {}{more}", named.join(", "))
}

/// Does a list show this while nothing is chosen, as in "Please choose" or "--"?
pub(crate) fn asks_to_choose(shown: &str) -> bool {
    const PLEASE: [&str; 6] = [
        "please",
        "bitte",
        "por favor",
        "veuillez",
        "per favore",
        "prosze",
    ];
    const ASKS: [&str; 37] = [
        "choose",
        "select",
        "pick a",
        "pick an",
        "pick one",
        "wählen",
        "wähle",
        "auswählen",
        "auswahl",
        "choisir",
        "choisissez",
        "choisis",
        "sélectionner",
        "sélectionnez",
        "elegir",
        "elija",
        "elige",
        "seleccionar",
        "seleccione",
        "selecciona",
        "escoja",
        "escoge",
        "escolher",
        "escolha",
        "selecionar",
        "selecione",
        "scegliere",
        "scegli",
        "selezionare",
        "seleziona",
        "maak een keuze",
        "kies een",
        "selecteer",
        "selecteren",
        "wybierz",
        "wybrać",
        "none selected",
    ];
    // The Dutch word alone: it is also German for gravel.
    const ALONE: [&str; 1] = ["kies"];
    let shown = label_key(shown);
    let after = |ask: &str| {
        let rest = shown.strip_prefix(&label_key(ask))?;
        (rest.is_empty() || rest.starts_with(' ')).then(|| rest.trim_start())
    };
    let bare = PLEASE.iter().find_map(|p| after(p)).unwrap_or(&shown);
    let asks = |ask: &str| {
        let rest = bare.strip_prefix(&label_key(ask));
        rest.is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
    };
    !shown.contains(char::is_alphanumeric)
        || ALONE.contains(&bare)
        || ASKS.iter().any(|ask| asks(ask))
}

impl Known {
    /// The names of the empty fields that `button` sends. Those are in the same
    /// page or dialog, before it, and after the last button before it that sends
    /// something as well.
    fn empty(&self, elements: &[Element], button: usize, into: Option<usize>) -> Vec<String> {
        let Some(page) = page_or_dialog(elements, button) else {
            return Vec::new();
        };
        let is_here = |i: usize| page_or_dialog(elements, i) == Some(page);
        let sends = |i: &usize| {
            let e = &elements[*i];
            e.role == Role::Button && sends(&e.label) && is_here(*i)
        };
        let from = (page..button).rev().find(sends).unwrap_or(page);
        let is_its = |f: &Field| (from..button).contains(&f.at[0]) && is_here(f.at[0]);
        let matters = |f: &Field| {
            let is_named = !f.name.is_empty() && !names_a_search(&f.name);
            f.by == By::Value && !f.optional && is_named
        };
        let is_written = |f: &Field| into.is_some_and(|i| is_in(elements, i, f));
        let fields = form::read(elements, page).into_iter();
        let fields = fields.filter(|f| is_its(f) && matters(f) && !is_written(f));
        let empty = fields.filter(|f| is_empty(elements, f) && !self.is_answered(elements, f));
        empty.map(|f| f.name).collect()
    }

    /// Did this task answer `f`? Not every field tells what it holds: a Mac says
    /// the same of a radio button in a page whether it is chosen or not.
    fn is_answered(&self, elements: &[Element], f: &Field) -> bool {
        let mut its = (0..elements.len()).filter(|i| is_in(elements, *i, f));
        its.any(|i| self.answered.iter().any(|a| a.is(&elements[i])))
    }
}

/// Is `i` the field `f`, or a part of it?
fn is_in(elements: &[Element], i: usize, f: &Field) -> bool {
    upward(elements, i).any(|a| f.at.contains(&a))
}

/// Does `f` show that there is nothing in it? A box can stay off, and a password
/// is never shown.
fn is_empty(elements: &[Element], f: &Field) -> bool {
    let at = f.at[0];
    let value = elements[at].value.as_deref().unwrap_or_default().trim();
    let empty = match f.takes {
        Takes::Secret | Takes::Tick | Takes::Any(_) => false,
        // None of them says that it is chosen.
        Takes::One(_) => f.holds.is_none(),
        Takes::Text | Takes::Number | Takes::Year => value.is_empty(),
        // Without its parts, nobody knows what it holds.
        Takes::Day | Takes::Month | Takes::Time | Takes::DayAndTime => {
            let part = |e: &Element| e.role == Role::TextField || e.role.is_number_box();
            let parts = (at + 1..elements.len()).filter(|i| part(&elements[*i]));
            let has_parts = parts.into_iter().any(|i| is_in(elements, i, f));
            has_parts && f.holds.is_none() && !value.contains(|c| ('1'..='9').contains(&c))
        }
        // One that only opens something has no value.
        Takes::Entry if value.is_empty() => elements[at].role == Role::ComboBox,
        Takes::Entry => asks_to_choose(value),
    };
    empty && f.at.iter().any(|i| elements[*i].enabled)
}

#[cfg(test)]
mod tests;

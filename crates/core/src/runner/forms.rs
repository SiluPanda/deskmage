//! A look at a form before a step sends it.
//!
//! Whoever plans the steps may know what a form still needs ([`FormCheck`]): a
//! small model presses "Apply now" first, and fills in the fields afterwards.
//! Here is found which button a step is about to press, on the screen as it is
//! then. Once the step is done after all, the firewall judges it as ever.

use super::*;
use crate::firewall::{names_a_search, sends};

/// Keeps an eye on the forms that the steps of a plan fill in and send
/// ([`Engine::run_planned`]).
pub trait FormCheck: Send + Sync {
    /// The step `action` was done to `on`, and did not fail.
    fn done(&self, action: &Action, source: ElementSource, on: &LiveElement);

    /// Why `button`, which sends something, is not to be pressed yet. It is on
    /// the `screen`, which was looked at just now. `into` is what the same step
    /// writes into before that.
    fn holds(&self, screen: &Snapshot, button: usize, into: Option<usize>) -> Option<String>;
}

/// The page or the dialog that `i` is in.
pub fn page_or_dialog(elements: &[Element], i: usize) -> Option<usize> {
    around(elements, i).find(|a| matches!(elements[*a].role, Role::WebArea | Role::Dialog))
}

/// `i` and the elements around it, from the inside out.
fn around(elements: &[Element], i: usize) -> impl Iterator<Item = usize> + '_ {
    std::iter::successors(Some(i), |i| {
        let parent = elements[*i].parent? as usize;
        // Parents come first, so this ends.
        (parent < *i).then_some(parent)
    })
}

/// A step, as far as it may send something.
pub(super) struct Sends<'a> {
    pub action: &'a Action,
    pub source: ElementSource,
    /// What it presses or writes into, or what has the focus.
    pub on: Option<&'a LiveElement>,
    /// It presses Return, and not in a terminal.
    pub returns: bool,
    /// The button that this presses, if the app tells.
    pub default_button: Option<&'a LiveElement>,
}

/// Does a Return in `field`, which is in a page, send its form? In a text of
/// several lines, only with Ctrl or Command.
fn sends_from(field: &LiveElement, action: &Action) -> bool {
    let with = |m| matches!(action, Action::Key { combo, .. } if combo.mods.contains(m));
    match &field.role {
        Role::TextArea => with(Modifier::Control) || with(Modifier::Command),
        Role::TextField | Role::SecureTextField => !names_a_search(&field.label),
        r => r.is_number_box(),
    }
}

/// Where `l` is on the screen: the same thing, or what looks just like it.
fn place_of(elements: &[Element], source: ElementSource, l: &LiveElement) -> Option<usize> {
    let same = |e: &Element| l.identity != 0 && e.identity == l.identity;
    let alike =
        |e: &Element| e.role == l.role && e.label == l.label && e.frame.approx_eq(&l.frame, 1.0);
    let find = |is: &dyn Fn(&Element) -> bool| {
        let mut all = elements.iter();
        all.position(|e| e.source == source && is(e))
    };
    find(&same).or_else(|| find(&alike))
}

/// The button after `field` in the same page or dialog. One that is in a field
/// belongs to that, as the one that opens a calendar.
fn button_after(elements: &[Element], field: usize) -> Option<usize> {
    let is_field = |r: &Role| r.is_text_input() || r.is_number_box() || controls::of_a_date(r);
    let in_a_field = |i| around(elements, i).any(|a| is_field(&elements[a].role));
    let is_button = |i: &usize| elements[*i].role == Role::Button && !in_a_field(*i);
    let button = (field + 1..elements.len()).find(is_button)?;
    (page_or_dialog(elements, button) == page_or_dialog(elements, field)).then_some(button)
}

impl Engine {
    /// Why `step` is not done yet, if it sends something: its plan has an eye
    /// on the form, and that is not ready.
    pub(super) async fn still_empty(&self, run: &Run, step: Sends<'_>) -> Option<StepError> {
        let form = run.form.clone().filter(|_| run.mode != ExecMode::DryRun)?;
        let clicks = presses(step.action) && !right_clicks(step.action);
        // With a Tab in it, a text fills in more than one field.
        let many = matches!(step.action, Action::Type { text, .. } if text.contains('\t'));
        if !clicks && !step.returns || many {
            return None;
        }
        // In a page, Return presses the button that has the focus.
        let on_it = |l: &&LiveElement| clicks || l.role == Role::Button;
        let pressed = step.default_button.or(step.on.filter(on_it));
        let says = |l: &&LiveElement| {
            let its = [Some(&l.label), l.parent_label.as_ref()];
            its.into_iter().flatten().any(|name| sends(name))
        };
        let on = match pressed {
            Some(_) => pressed.filter(says)?,
            None => step
                .on
                .filter(|l| run.in_a_page && sends_from(l, step.action))?,
        };
        let parts = tokio::select! {
            biased;
            () = run.cancel.cancelled() => return None,
            parts = self.raw_snapshot() => parts.ok()?,
        };
        let screen = SnapshotRegistry::new().install(parts).ok()?;
        let all = &screen.elements;
        let at = place_of(all, step.source, on)?;
        let button = match pressed {
            // The text in a button may be what was found.
            Some(_) => around(all, at).find(|a| all[*a].role == Role::Button),
            None => button_after(all, at),
        };
        let button = button.filter(|b| sends(&all[*b].label))?;
        let writes = matches!(step.action, Action::Type { text, .. } if !text.trim().is_empty());
        let into = step.on.filter(|_| writes);
        let into = into.and_then(|l| place_of(all, step.source, l));
        form.holds(&screen, button, into).map(StepError::StillEmpty)
    }
}

#[cfg(test)]
mod tests;

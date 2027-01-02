//! A look at a form before a step sends it.
//!
//! Whoever plans the steps may know what a form still needs ([`FormCheck`]): a
//! small model presses "Apply now" first, and fills in the fields afterwards.
//! Here is found which button a step is about to press, on the screen as it is
//! then. Once the step is done after all, the firewall judges it as ever.
//!
//! Not every button that sends a form says so: "Dispatch request", "Get my
//! quote". Its place does, right after the fields, or what was done before: a
//! long form shows others at its end. So the firewall is told that a step ends a
//! form with somebody's details in it ([`ActionContext::ends_a_form`]).

use std::collections::BTreeSet;

use super::*;
use crate::firewall::endings::{asks_for_details, may_send};
use crate::firewall::loss::{asks_to_replace, may_replace};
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

/// What the button is called that `l` may be the text of. What can be chosen or
/// written into is in none: there it is the name of a question.
fn button_around(l: &LiveElement) -> Option<&str> {
    let is_a_part = !l.role.is_activatable() && !is_written_into(&l.role);
    l.parent_label.as_deref().filter(|_| is_a_part)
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

/// A field that is written into, or a part of one.
fn is_written_into(role: &Role) -> bool {
    role.is_text_input() || role.is_number_box() || controls::of_a_date(role)
}

/// Whether the element at `i` is in a field, as the button that opens a calendar
/// is, and the hours of a time.
fn is_in_a_field(elements: &[Element], i: usize) -> bool {
    let mut all = around(elements, i).skip(1);
    all.any(|a| is_written_into(&elements[a].role))
}

/// The button after `field` in the same page or dialog. One that is in a field
/// belongs to that.
fn button_after(elements: &[Element], field: usize) -> Option<usize> {
    let is_button = |i: &usize| elements[*i].role == Role::Button && !is_in_a_field(elements, *i);
    let button = (field + 1..elements.len()).find(is_button)?;
    (page_or_dialog(elements, button) == page_or_dialog(elements, field)).then_some(button)
}

/// A form that goes to somebody has so many fields, and asks who it is from.
/// With fewer, it is one to log in, or to change a setting.
const FIELDS: usize = 3;

/// The fields of one site that were written into, for a request that does not say
/// to send anything.
#[derive(Debug, Default)]
pub(super) struct Filled {
    site: String,
    fields: BTreeSet<String>,
}

impl Filled {
    fn is_about_somebody(&self, site: Option<&str>) -> bool {
        site == Some(&*self.site)
            && self.fields.len() >= FIELDS
            && self.fields.iter().any(|f| asks_for_details(f))
    }
}

/// The site that `on` is on: the host of its page.
fn site_of(on: &LiveElement) -> Option<&str> {
    let url = on.app.url.as_deref()?;
    let (_, rest) = url.split_once("://")?;
    rest.split(['/', '?', '#']).next()
}

/// Whether the element at `i`, a button or a field, is in a form that asks for
/// details of somebody, up to the button that ends another one. In a button
/// there can be a text.
fn is_about_somebody(elements: &[Element], i: usize) -> bool {
    let is_button = |a: &usize| elements[*a].role == Role::Button;
    let i = around(elements, i).find(is_button).unwrap_or(i);
    let here = page_or_dialog(elements, i);
    let is_here = |i: &usize| page_or_dialog(elements, *i) == here;
    let ends = |i: &usize| {
        let e = &elements[*i];
        let is_end = e.role == Role::Button && (sends(&e.label) || may_send(&e.label));
        is_end && !is_in_a_field(elements, *i)
    };
    let is_field = |i: &usize| {
        let e = &elements[*i];
        let is = is_written_into(&e.role) || matches!(e.role, Role::PopUpButton | Role::ComboBox);
        is && !is_in_a_field(elements, *i) && !names_a_search(&e.label)
    };
    let before = (0..i).rev().filter(is_here).take_while(|i| !ends(i));
    // There is nothing after the button that ends it.
    let after = (i..elements.len()).filter(is_here);
    let after = after.take_while(|i| !ends(i));
    let fields: Vec<usize> = before.chain(after).filter(is_field).collect();
    let asks = |i: &usize| asks_for_details(&elements[*i].label);
    fields.len() >= FIELDS && fields.iter().any(asks)
}

/// Whether a Return in the field at `i` starts a search: by the first button after
/// it that does anything with what is in the form.
fn starts_a_search(elements: &[Element], i: usize) -> bool {
    let here = page_or_dialog(elements, i);
    let mut after = (i + 1..elements.len()).filter(|b| page_or_dialog(elements, *b) == here);
    let does = |label: &str| names_a_search(label) || sends(label) || may_send(label);
    let button = after.find(|b| elements[*b].role == Role::Button && does(&elements[*b].label));
    button.is_some_and(|b| names_a_search(&elements[b].label))
}

impl Engine {
    /// A field was written into.
    pub(super) fn keep_filled(&self, action: &Action, on: &LiveElement) {
        let writes = matches!(action, Action::SetValue { .. } | Action::Type { .. });
        let site = site_of(on).filter(|_| writes && !names_a_search(&on.label));
        let Some(site) = site.filter(|_| self.sending() != Sending::Told) else {
            return;
        };
        let mut filled = self.filled.lock().unwrap_or_else(|e| e.into_inner());
        if filled.site != site {
            *filled = Filled {
                site: site.into(),
                ..Filled::default()
            };
        }
        filled.fields.insert(on.label.clone());
    }

    /// The screen as it is now, if that can be read before `run` is cancelled.
    async fn look_now(&self, run: &Run) -> Option<Arc<Snapshot>> {
        let parts = tokio::select! {
            biased;
            () = run.cancel.cancelled() => return None,
            parts = self.raw_snapshot() => parts.ok()?,
        };
        SnapshotRegistry::new().install(parts).ok()
    }

    /// A screen with `on` in it: the one that was planned on, or how it is now.
    async fn screen_with(
        &self,
        run: &Run,
        source: ElementSource,
        on: &LiveElement,
    ) -> Option<Arc<Snapshot>> {
        let planned_on = {
            let registry = self.registry.lock().unwrap_or_else(|e| e.into_inner());
            registry.current()
        };
        let has_it = |s: &Arc<Snapshot>| place_of(&s.elements, source, on).is_some();
        match planned_on.filter(has_it) {
            // The step before this one led to another page.
            None => self.look_now(run).await,
            screen => screen,
        }
    }

    /// Whether `step` puts something in the place of a file that is there:
    /// "Replace" where the app asks whether to. A small model saved a text in
    /// the wrong folder, where there was another of that name, and went on.
    pub(super) async fn replaces_a_file(&self, run: &Run, step: &Sends<'_>) -> bool {
        let clicks = presses(step.action) && !right_clicks(step.action);
        let is_button = |l: &&LiveElement| l.role == Role::Button;
        let pressed = match clicks {
            true => step.on,
            false if step.returns => step.default_button.or(step.on.filter(is_button)),
            false => None,
        };
        let may = |l: &&LiveElement| may_replace(button_around(l).unwrap_or(&l.label));
        let Some(on) = pressed.filter(may) else {
            return false;
        };
        let screen = self.screen_with(run, step.source, on).await;
        let elements = screen.as_ref().map_or(&[][..], |s| &s.elements);
        let window = |i: usize| (page_or_dialog(elements, i), around(elements, i).last());
        let here = place_of(elements, step.source, on).map(window);
        let around_it = (0..elements.len()).filter(|i| here.is_none_or(|h| h == window(*i)));
        asks_to_replace(around_it.map(|i| &*elements[i].label))
    }

    /// Whether `step` ends a form with somebody's details in it, by what was
    /// written on that site and by what the page shows. That only counts where
    /// the request does not say to send anything.
    pub(super) async fn ends_a_form(&self, run: &Run, step: &Sends<'_>) -> bool {
        if !run.in_a_page || self.sending() == Sending::Told {
            return false;
        }
        let clicks = presses(step.action) && !right_clicks(step.action);
        let Some(on) = step.on.filter(|_| clicks || step.returns) else {
            return false;
        };
        let may = match on.role {
            Role::Button => may_send(&on.label),
            _ if clicks => button_around(on).is_some_and(may_send),
            _ => sends_from(on, step.action),
        };
        if !may {
            return false;
        }
        let screen = self.screen_with(run, step.source, on).await;
        let elements = screen.as_ref().map_or(&[][..], |s| &s.elements);
        let at = place_of(elements, step.source, on);
        if !clicks && on.role != Role::Button && at.is_some_and(|at| starts_a_search(elements, at))
        {
            return false;
        }
        // A heading that opens what is below it: "Billing address".
        let is_heading = |at| around(elements, at).any(|a| elements[a].role == Role::Heading);
        if clicks && !sends(&on.label) && at.is_some_and(is_heading) {
            return false;
        }
        // What is around it can be a part of the form as well.
        let in_one = |at| around(elements, at).any(|a| elements[a].role == Role::Button);
        if clicks && on.role != Role::Button && !at.is_none_or(in_one) {
            return false;
        }
        let filled = self.filled.lock().unwrap_or_else(|e| e.into_inner());
        filled.is_about_somebody(site_of(on)) || at.is_some_and(|i| is_about_somebody(elements, i))
    }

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
            let its = [Some(&*l.label), button_around(l)];
            its.into_iter().flatten().any(sends)
        };
        let on = match pressed {
            Some(_) => pressed.filter(says)?,
            None => step
                .on
                .filter(|l| run.in_a_page && sends_from(l, step.action))?,
        };
        let screen = self.look_now(run).await?;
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

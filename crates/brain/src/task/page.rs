//! Pages that take a moment to come.
//!
//! After a press on a link, a browser shows the old page until the new one
//! begins, and says nothing of it. Whoever looks at once takes the old one for
//! what the press led to: asked how many books there are about travel, the
//! local model pressed "Travel" and counted on the page that it had come from.
//! So after a step that can lead to another page, the task looks again until
//! something else is there.
//!
//! What comes may say itself that more will: "Loading…". Then that is waited
//! for, whatever the step was.

use std::collections::HashSet;
use std::time::Duration;

use deskmage_core::action::{Action, Target};
use deskmage_core::firewall::presses_return;
use deskmage_core::snapshot::{Role, Snapshot};

use super::{changes_screen, pressed};
use crate::planner::compact::{front_and_page, in_page, loading, picture_of_page};

/// A link leads to another page within so long, or it did nothing. Most pages
/// begin within a second.
const A_LINK: Duration = Duration::from_secs(4);
/// The same for a button, which does more often something that does not show.
const A_BUTTON: Duration = Duration::from_secs(2);
/// The old page is gone, so there will be a new one. Or the page says that
/// something is still to come.
const TO_COME: Duration = Duration::from_secs(8);

/// The page before a step that did something to it, or can lead to another one.
pub(super) struct Left {
    shows: Option<HashSet<u64>>,
    /// How often it said that something was still to come. Some pages always
    /// do.
    loads: usize,
    /// The window that it was in.
    window: Option<u64>,
    /// For how long the next one may not be there, if the step leads to one.
    within: Option<Duration>,
}

/// What the last of these steps left.
pub(super) fn left_by(ran: &[Action], before: &Snapshot) -> Option<Left> {
    let last = ran
        .iter()
        .rfind(|a| changes_screen(std::slice::from_ref(*a)))?;
    let shows = picture_of_page(before);
    let within = match last {
        Action::Navigate { .. } => Some(A_LINK),
        _ if shows.is_none() => return None,
        a if presses_return(a) => Some(A_LINK),
        a => pressed(a).and_then(|t| opens_within(t, before)),
    };
    Some(Left {
        shows,
        loads: loading::signs(&before.elements).count(),
        window: window_in_front(before),
        within,
    })
}

/// For how long a press on this may have done nothing that shows, if it is
/// something in the page. What is ticked or written in shows that at once.
fn opens_within(target: &Target, before: &Snapshot) -> Option<Duration> {
    let elements = &before.elements;
    let at = match (target.element, &target.label) {
        (Some(t), _) => t.index as usize,
        (None, Some(l)) => elements.iter().position(|e| e.label == *l)?,
        _ => return None,
    };
    let role = &elements.get(at)?.role;
    if !in_page(elements, at) || role.is_text_input() {
        return None;
    }
    match role {
        Role::CheckBox | Role::RadioButton | Role::PopUpButton | Role::Slider => None,
        Role::Button | Role::MenuButton | Role::Tab => Some(A_BUTTON),
        _ => Some(A_LINK),
    }
}

impl Left {
    /// Whether the step can lead to another page.
    pub(super) fn opens(&self) -> bool {
        self.within.is_some()
    }

    /// For how long in all a screen that looks like this is not what the step
    /// led to. `None`: it is: another page, something new in the same one, or
    /// a window over it.
    pub(super) fn waits(&self, now: &Snapshot) -> Option<Duration> {
        let shows = picture_of_page(now);
        let to_come = match shows {
            Some(_) => loading::signs(&now.elements).count() > self.loads,
            // The window has no page for a moment.
            None => self.window == window_in_front(now),
        };
        if to_come {
            return Some(TO_COME);
        }
        let same = shows.is_some() && shows == self.shows;
        self.within.filter(|_| same)
    }
}

fn window_in_front(screen: &Snapshot) -> Option<u64> {
    let (front, _) = front_and_page(screen);
    front.map(|f| screen.elements[f].identity)
}

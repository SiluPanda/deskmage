//! The search field of a page, for a small model that only scrolls.
//!
//! Asked for the downloads of one package, a model scrolled through the whole
//! front page of the registry, pressed a link at its end, and scrolled through
//! the next page. The search field had been on the first screen. So when a page
//! has come to its end, and the request looks for something, it goes back to the
//! top, and the model is told to fill that field in.

use deskmage_core::action::Action;
use deskmage_core::firewall::names_a_search;
use deskmage_core::firewall::normalize::label_key;
use deskmage_core::snapshot::{Element, Role, Snapshot};

use super::{words, worked};
use crate::planner::Did;
use crate::planner::compact::{page, scroll, upward};

#[derive(Default)]
pub(super) struct Searching {
    /// The pages that had such a field.
    with_one: Vec<String>,
    /// It went back to the top of this one.
    back_on: Option<String>,
}

impl Searching {
    /// Takes note of what the page shows.
    pub fn look(&mut self, screen: Option<&Snapshot>) {
        let Some(screen) = screen.filter(|s| its_field(s).is_some()) else {
            return;
        };
        let page = page(screen).filter(|p| !self.with_one.contains(p));
        self.with_one.extend(page);
    }

    /// The step back to the top, once in a task.
    pub fn back(
        &mut self,
        request: &str,
        did: &[Did],
        screen: Option<&Snapshot>,
    ) -> Option<Action> {
        let at_its_end = matches!(
            did.last(),
            Some(Did::Step { action, idle: true, .. })
                if matches!(**action, Action::Scroll { dy, .. } if dy > 0)
        );
        let screen = screen.filter(|s| at_its_end && its_field(s).is_none())?;
        let here = page(screen).filter(|p| self.with_one.contains(p))?;
        if self.back_on.is_some() || !looks_for_something(request) || has_written(did) {
            return None;
        }
        self.back_on = Some(here);
        // All the way that it came, and a little more.
        let way = did.iter().rev().map_while(|d| match d {
            Did::Step { action, .. } => match **action {
                Action::Scroll { dy, .. } => Some(dy),
                _ => None,
            },
            _ => None,
        });
        let way: i32 = way.fold(0, i32::saturating_add);
        let mut up = scroll(&screen.elements, false);
        if let Action::Scroll { dy, .. } = &mut up {
            *dy = dy.saturating_sub(way);
        }
        Some(up)
    }

    /// The field to begin with: at once if `request` says to search, or back at
    /// the top of the page.
    pub fn hint(&self, request: &str, did: &[Did], screen: Option<&Snapshot>) -> Option<String> {
        let screen = screen?;
        let field = its_field(screen).filter(|_| !has_written(did))?;
        let is_back = || self.back_on.is_some() && self.back_on == page(screen);
        let at_once = says_to_search(request) || is_back();
        at_once.then(|| format!("Fill in “{}”.", field.label.trim()))
    }
}

fn has_written(did: &[Did]) -> bool {
    worked(did).any(|a| words(a).is_some())
}

/// The one search field of the page in front, if it is empty.
fn its_field(screen: &Snapshot) -> Option<&Element> {
    let all = &screen.elements;
    let in_page = |i: usize| upward(all, i).any(|a| all[a].role == Role::WebArea);
    let mut fields = all.iter().enumerate().filter(|(i, e)| {
        let writes = matches!(e.role, Role::TextField | Role::SearchField | Role::ComboBox);
        writes && e.enabled && names_a_search(&e.label) && in_page(*i)
    });
    let (_, field) = fields.next().filter(|_| fields.next().is_none())?;
    let is_empty = field.value.as_deref().is_none_or(|v| v.trim().is_empty());
    is_empty.then_some(field)
}

/// `request` without "please" and the like.
fn order(request: &str) -> String {
    let key = label_key(request);
    let polite = ["please ", "can you ", "could you "];
    let strip = |k: &str, p: &str| k.strip_prefix(p).unwrap_or(k).to_string();
    polite.iter().fold(key, |k, p| strip(&k, p))
}

fn says_to_search(request: &str) -> bool {
    const SAYS: [&str; 4] = [
        "search for ",
        "look up ",
        "search the site for ",
        "search this site for ",
    ];
    let order = order(request);
    SAYS.iter().any(|s| order.starts_with(s))
}

/// A question, or "find the page about ...". Not "tick the box at the end".
fn looks_for_something(request: &str) -> bool {
    const BEGINS: [&str; 16] = [
        "find", "look", "search", "show", "what", "how", "when", "where", "who", "which", "is",
        "are", "does", "do", "tell", "get",
    ];
    let order = order(request);
    let first = order.split(' ').next().unwrap_or_default();
    BEGINS.contains(&first)
        || ["open the page about ", "take me to the page "]
            .iter()
            .any(|s| order.starts_with(s))
}

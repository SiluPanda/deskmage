//! The search field of a page, for a small model that only scrolls.
//!
//! Asked for the downloads of one package, a model scrolled through the whole
//! front page of the registry, pressed a link at its end, and scrolled through
//! the next page. The search field had been on the first screen. So when a page
//! has come to its end, and the request looks for something, it goes back to the
//! top, and the model is told to fill that field in.
//!
//! On the sites of React, Vue and Flathub it scrolled until its turns were over,
//! with the search in sight all the time: a field, or a button that opens one.
//! And it wrote what it looked for into the field of an encyclopedia, and then
//! scrolled, too. So after a few looks further down the search is opened, and
//! Return is pressed when the words are in it.

use deskmage_core::action::{Action, Target};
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
    /// It pressed the button that opens the search.
    opened: bool,
    /// The words that Return was pressed for.
    entered: Vec<String>,
}

/// So many looks further down, one after the other, are enough to find a page.
/// What answers a question may be far down in a long text.
const ENOUGH: usize = 4;
const ENOUGH_TO_READ: usize = 8;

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
        let enough = at_its_end || has_looked(request, did);
        let screen = screen.filter(|s| enough && its_field(s).is_none())?;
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

    /// What opens the search, if the page shows no field for it: a button, or a
    /// link to a page of its own. Once in a task.
    pub fn open(
        &mut self,
        request: &str,
        did: &[Did],
        screen: Option<&Snapshot>,
    ) -> Option<Action> {
        let screen = screen.filter(|_| !self.opened && looks_for_something(request))?;
        if !has_looked(request, did) || has_written(did) || search_fields(screen).next().is_some() {
            return None;
        }
        let all = &screen.elements;
        let opens = |(i, e): &(usize, &Element)| {
            let key = label_key(&e.label);
            let is_one = match e.role {
                Role::Button => names_a_search(&key) && key.split(' ').count() <= 4,
                Role::Link => key == "search",
                _ => false,
            };
            is_one && e.enabled && in_page(all, *i)
        };
        let (_, it) = all.iter().enumerate().find(opens)?;
        self.opened = true;
        Some(Action::Press { target: on(it) })
    }

    /// Return, as soon as the words are in the field.
    pub fn enter(
        &mut self,
        request: &str,
        did: &[Did],
        screen: Option<&Snapshot>,
    ) -> Option<Action> {
        let goes = looks_for_something(request) || says_to_search(request);
        let screen = screen.filter(|_| goes)?;
        let Some(Did::Step {
            action,
            failed: None,
            ..
        }) = did.last()
        else {
            return None;
        };
        let wrote = words(action).map(str::trim).filter(|w| !w.is_empty())?;
        if self.entered.iter().any(|w| w == wrote) {
            return None;
        }
        let all = &screen.elements;
        let has_it = |e: &Element| e.value.as_deref().is_some_and(|v| v.trim() == wrote);
        let mut fields = search_fields(screen).filter(|(_, e)| has_it(e));
        let (at, field) = fields.next().filter(|_| fields.next().is_none())?;
        // Where to search, or from when, may be asked beside it.
        let near = |i: usize| -> Vec<usize> {
            let up = upward(all, i).take(3);
            up.filter(|&a| all[a].role != Role::WebArea).collect()
        };
        let here = near(at);
        let is_beside = |(i, e): (usize, &Element)| {
            i != at && writes(e) && near(i).iter().any(|a| here.contains(a))
        };
        if all.iter().enumerate().any(is_beside) {
            return None;
        }
        self.entered.push(wrote.to_string());
        Some(Action::Key {
            combo: "Return".parse().ok()?,
            target: Some(on(field)),
        })
    }

    /// The field to begin with: at once if `request` says to search, back at the
    /// top of the page, or after a few looks further down.
    pub fn hint(&self, request: &str, did: &[Did], screen: Option<&Snapshot>) -> Option<String> {
        let screen = screen?;
        let field = its_field(screen).filter(|_| !has_written(did))?;
        let is_back = || self.back_on.is_some() && self.back_on == page(screen);
        let has_looked =
            || looks_for_something(request) && (self.opened || has_looked(request, did));
        let at_once = says_to_search(request) || is_back() || has_looked();
        at_once.then(|| format!("Fill in “{}”.", field.label.trim()))
    }
}

fn has_written(did: &[Did]) -> bool {
    worked(did).any(|a| words(a).is_some())
}

/// Whether it only scrolled down for some time, or came to the end that way.
fn has_looked(request: &str, did: &[Did]) -> bool {
    let down = |d: &&Did| {
        matches!(d, Did::Step { action, failed: None, .. }
            if matches!(**action, Action::Scroll { dy, .. } if dy > 0))
    };
    let looks = did.iter().rev().take_while(down).count();
    let at_its_end = matches!(did.last(), Some(Did::Step { idle: true, .. }));
    let enough = match finds_a_page(request) {
        true => ENOUGH,
        false => ENOUGH_TO_READ,
    };
    looks >= enough || looks > 1 && at_its_end
}

fn on(e: &Element) -> Target {
    Target {
        element: Some(e.token),
        ..Target::label(&e.label)
    }
}

fn in_page(all: &[Element], i: usize) -> bool {
    upward(all, i).any(|a| all[a].role == Role::WebArea)
}

fn writes(e: &Element) -> bool {
    matches!(e.role, Role::TextField | Role::SearchField | Role::ComboBox)
}

/// The search fields of the page in front.
fn search_fields(screen: &Snapshot) -> impl Iterator<Item = (usize, &Element)> {
    let all = &screen.elements;
    all.iter().enumerate().filter(move |(i, e)| {
        writes(e) && e.enabled && names_a_search(&e.label) && in_page(all, *i)
    })
}

/// The one search field of the page in front, if it is empty.
fn its_field(screen: &Snapshot) -> Option<&Element> {
    let mut fields = search_fields(screen);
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
    const ASKS: [&str; 12] = [
        "what", "how", "when", "where", "who", "which", "is", "are", "does", "do", "tell", "get",
    ];
    let order = order(request);
    let first = order.split(' ').next().unwrap_or_default();
    let asks = ASKS.contains(&first)
        || ["in which ", "in what "]
            .iter()
            .any(|s| order.starts_with(s));
    asks || finds_a_page(request)
}

fn finds_a_page(request: &str) -> bool {
    const BEGINS: [&str; 11] = [
        "find",
        "look",
        "search",
        "show",
        "busca",
        "encuentra",
        "cherche",
        "trouve",
        "suche",
        "finde",
        "cerca",
    ];
    let order = order(request);
    let first = order.split(' ').next().unwrap_or_default();
    BEGINS.contains(&first)
        || ["open the page about ", "take me to the page "]
            .iter()
            .any(|s| order.starts_with(s))
}

//! Places that a task comes back to.
//!
//! A small model took a wrong turn and went back, and from there it took the
//! same turn again, until it had no turns left. Its history told it what it had
//! done, but not that it was where it had started. So the planner is told when
//! it was here before, and what it pressed then. It is only told: the second
//! file of a folder is opened from the same place as the first.

use std::collections::HashSet;

use deskmage_core::snapshot::Snapshot;

use crate::planner::Did;
use crate::planner::compact::{page, picture, step_line};

/// The share of their parts that two screens have in common if they are the
/// same one, in percent. In a long list, a note that is open instead of
/// another changes few of them.
const ALIKE: usize = 99;
/// A screen with fewer parts is none to come back to: "Loading…".
const FEW: usize = 3;
/// So many steps are told, the last ones.
const TOLD: usize = 4;
/// So many places are remembered, the last ones.
const KEPT: usize = 40;
/// The steps that may lead to another place.
const LEADS: [&str; 5] = ["press ", "double ", "menu ", "open ", "go "];

/// How a step ends that was done to something without a name.
const NAMELESS: &str = " \"\"";

/// Where a task has been. A page that was scrolled shows something else, and
/// some apps have one title for all that they show. So both tell a place.
#[derive(Default)]
pub(crate) struct Been {
    screens: Places<Shows>,
    pages: Places<String>,
}

/// What is on a screen.
#[derive(Default)]
struct Shows(HashSet<u64>);

trait Place {
    fn is(&self, other: &Self) -> bool;
}

impl Place for Shows {
    fn is(&self, other: &Self) -> bool {
        let (a, b) = (&self.0, &other.0);
        a.intersection(b).count() * 100 >= a.len().max(b.len()) * ALIKE
    }
}

impl Place for String {
    fn is(&self, other: &Self) -> bool {
        self == other
    }
}

struct Places<P> {
    /// Each with the steps that were done before it was left.
    known: Vec<(P, Vec<String>)>,
    here: Option<usize>,
    /// It was here before, and somewhere else since.
    again: bool,
    /// The last steps here that may lead away.
    by: Vec<String>,
}

impl<P> Default for Places<P> {
    fn default() -> Self {
        Places {
            known: Vec::new(),
            here: None,
            again: false,
            by: Vec::new(),
        }
    }
}

impl<P: Place> Places<P> {
    /// Takes note of the place now. If it was here before, this is what it did
    /// from here.
    fn look(&mut self, now: P) -> &[String] {
        let stays = self.here.filter(|&i| self.known[i].0.is(&now));
        if stays.is_none() {
            if let Some(i) = self.here {
                let by = std::mem::take(&mut self.by);
                let did = &mut self.known[i].1;
                // What is done again is told once, as the last.
                did.retain(|d| !by.contains(d));
                did.extend(by);
            }
            let known = self.known.iter().rposition(|(p, _)| p.is(&now));
            self.again = known.is_some();
            self.here = known.or_else(|| {
                if self.known.len() == KEPT {
                    self.known.remove(0);
                }
                self.known.push((now, Vec::new()));
                Some(self.known.len() - 1)
            });
        }
        match self.here {
            Some(i) if self.again => &self.known[i].1,
            _ => &[],
        }
    }
}

/// The line for the planner, as in training.
fn told(did: &[String]) -> Option<String> {
    let last = &did[did.len().saturating_sub(TOLD)..];
    (!last.is_empty()).then(|| {
        format!(
            "You were here before. From here you did: {}.",
            last.join(", ")
        )
    })
}

impl Been {
    /// Takes note of what is on the screen now. If it was there before, this
    /// is what the planner is told.
    pub fn look(&mut self, screen: &Snapshot) -> Option<String> {
        self.see(Shows(picture(screen)), page(screen))
    }

    fn see(&mut self, shows: Shows, page: Option<String>) -> Option<String> {
        // Something that is still loading is no place.
        if shows.0.len() < FEW {
            return None;
        }
        let from_the_page = page.and_then(|p| told(self.pages.look(p)));
        told(self.screens.look(shows)).or(from_the_page)
    }

    /// Takes note of what was done on the screen that was last looked at.
    pub fn ran(&mut self, steps: &[Did]) {
        let leads = |d: &Did| match d {
            Did::Step {
                action,
                failed: None,
                idle: false,
            } => step_line(action)
                .filter(|l| LEADS.iter().any(|v| l.starts_with(v)) && !l.ends_with(NAMELESS)),
            _ => None,
        };
        let mut by: Vec<String> = Vec::new();
        for line in steps.iter().filter_map(leads) {
            by.retain(|b| *b != line);
            by.push(line);
        }
        if !by.is_empty() {
            self.screens.by.clone_from(&by);
            self.pages.by = by;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deskmage_core::action::{Action, Target};

    fn shows(name: &str) -> Shows {
        use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
        let h = BuildHasherDefault::<DefaultHasher>::default();
        Shows((0..20).map(|i| h.hash_one((name, i))).collect())
    }

    fn press(label: &str) -> Did {
        Did::Step {
            action: Box::new(Action::Press {
                target: Target::label(label),
            }),
            failed: None,
            idle: false,
        }
    }

    fn here(steps: &str) -> Option<String> {
        Some(format!("You were here before. From here you did: {steps}."))
    }

    #[test]
    fn a_screen_that_is_there_again_is_told_with_what_was_done_on_it() {
        let mut been = Been::default();
        assert_eq!(been.see(shows("home"), None), None);
        been.ran(&[press("Editor")]);
        assert_eq!(been.see(shows("editor"), None), None);
        been.ran(&[press("Back")]);
        // Something that is still loading is no screen of its own.
        assert_eq!(been.see(Shows::default(), None), None);
        let told = here("press \"Editor\"");
        assert_eq!(been.see(shows("home"), None), told);
        // Nothing came of it: this is still the same visit.
        been.ran(&[press("Logo")]);
        assert_eq!(been.see(shows("home"), None), told);
        been.ran(&[press("Settings")]);
        assert_eq!(been.see(shows("settings"), None), None);
        been.ran(&[press("Back")]);
        let told = here("press \"Editor\", press \"Settings\"");
        assert_eq!(been.see(shows("home"), None), told);
    }

    #[test]
    fn a_page_is_known_again_where_it_is_scrolled_to_something_else() {
        let mut been = Been::default();
        let page = |name: &str| Some(name.to_string());
        assert_eq!(been.see(shows("songs, top"), page("Songs")), None);
        assert_eq!(been.see(shows("songs, end"), page("Songs")), None);
        been.ran(&[press("Moonlight")]);
        assert_eq!(been.see(shows("moonlight"), page("Moonlight")), None);
        been.ran(&[press("Previous")]);
        // Nothing was pressed while it showed this, but on the page.
        let told = here("press \"Moonlight\"");
        assert_eq!(been.see(shows("songs, top"), page("Songs")), told);
        assert_eq!(been.see(shows("songs, middle"), page("Songs")), told);
        assert_eq!(been.see(shows("moonlight"), page("Moonlight")), {
            here("press \"Previous\"")
        });
    }

    #[test]
    fn a_screen_on_which_little_changed_was_not_left() {
        let mut been = Been::default();
        let mut shop = Shows((0..300).collect());
        for n in 300..303 {
            shop.0.insert(n);
            assert_eq!(been.see(Shows(shop.0.clone()), None), None);
            been.ran(&[press("+")]);
        }
    }

    #[test]
    fn of_many_steps_the_last_ones_are_told() {
        let steps: Vec<String> = (1..=6).map(|i| format!("press \"{i}\"")).collect();
        let want = here("press \"3\", press \"4\", press \"5\", press \"6\"");
        assert_eq!(told(&steps), want);
        assert_eq!(told(&[]), None);
    }
}

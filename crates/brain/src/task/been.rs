//! Places that a task comes back to.
//!
//! A small model took a wrong turn and went back, and from there it took the
//! same turn again, until it had no turns left. Its history told it what it had
//! done, but not that it was where it had started. So the planner is told when
//! it was here before, and what it pressed then. It is only told: the second
//! file of a folder is opened from the same place as the first.
//!
//! Some take the same turn all the same. So what was pressed twice on a screen
//! that is there once more, and exactly as it was, is not on it the third time:
//! the planner has to choose something else. What has no part of its own there,
//! such as a scroll at the end of a page, it is told of as in vain.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use deskmage_core::action::Action;
use deskmage_core::firewall::sends;
use deskmage_core::platform::PlatformError;
use deskmage_core::runner::StepError;
use deskmage_core::snapshot::{Element, Role, Snapshot};

use crate::planner::Did;
use crate::planner::compact::{held, page, picture, short, step_line, upward};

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
/// So often is something pressed on one and the same screen.
const OFTEN: usize = 2;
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
    pressed: Pressed,
}

/// A part of a screen, and what was done to it.
type Done = (u64, String);

/// Each of these, with how many different things had been done in the task
/// before the turn that it was done in.
type Dones = Vec<(Done, usize)>;

/// A screen, exactly as it was, and what was done there.
#[derive(Default)]
struct There {
    shows: HashSet<u64>,
    done: Dones,
    /// What came to nothing, of the steps that are for no part of it.
    vain: Vec<String>,
}

/// Was that to open an app that is not there? It is on no screen, then.
fn is_no_app(d: &Did) -> bool {
    matches!(
        d,
        Did::Step {
            failed: Some(StepError::NoSuchApp { .. }),
            ..
        }
    )
}

/// What was done on each screen.
#[derive(Default)]
struct Pressed {
    on: Vec<There>,
    here: Option<usize>,
    /// The parts of the screen that was last looked at, by their numbers.
    parts: Vec<u64>,
    /// All that was done in the task, on whatever screen. Who copies one number
    /// after the other comes back to the same button for each.
    all: HashSet<(Option<u64>, String)>,
    /// The apps that were to be opened and are not there.
    no_apps: Vec<String>,
}

impl Pressed {
    fn look(&mut self, shows: &HashSet<u64>, elements: &[Element]) {
        self.parts = parts(elements);
        self.here = (shows.len() >= FEW).then(|| {
            let known = self.on.iter().position(|t| t.shows == *shows);
            known.unwrap_or_else(|| {
                if self.on.len() == KEPT {
                    self.on.remove(0);
                }
                self.on.push(There {
                    shows: shows.clone(),
                    ..There::default()
                });
                self.on.len() - 1
            })
        });
    }

    fn ran(&mut self, steps: &[Did]) {
        let before = self.all.len();
        let mut did: HashMap<Done, usize> = HashMap::new();
        for step in steps {
            let Did::Step {
                action,
                failed: None,
                idle,
            } = step
            else {
                continue;
            };
            let to = done_to(step).and_then(|(n, how)| Some((*self.parts.get(n)?, how)));
            let line = || {
                let looks = matches!(**action, Action::Scroll { .. } | Action::WaitFor { .. });
                step_line(action).filter(|_| !looks)
            };
            let new = match &to {
                Some((part, how)) => Some((Some(*part), how.clone())),
                None => line().map(|line| (None, line)),
            };
            self.all.extend(new.filter(|_| !idle));
            did.extend(to.map(|to| (to, before)));
        }
        let (no_apps, vain): (Vec<&Did>, Vec<&Did>) = steps.iter().partition(|d| is_no_app(d));
        self.no_apps.extend(no_apps.into_iter().filter_map(in_vain));
        if let Some(i) = self.here {
            self.on[i].done.extend(did);
            self.on[i].vain.extend(vain.into_iter().filter_map(in_vain));
        }
    }

    /// The numbers of what the same was done to here so often that it leads
    /// nowhere: nothing else was done since, that had not been done before.
    fn for_nothing(&self) -> Vec<usize> {
        let here = self.here.map_or(&[][..], |i| &self.on[i].done);
        let often = |did: &Done| {
            let same = here.iter().filter(|(d, _)| d == did);
            let last = same.clone().map(|(_, all)| *all).max();
            same.count() >= OFTEN && last == Some(self.all.len())
        };
        let gone = here.iter().filter(|(d, _)| often(d));
        let gone: HashSet<u64> = gone.map(|(d, _)| d.0).collect();
        let all = self.parts.iter().enumerate();
        all.filter(|(_, p)| gone.contains(p))
            .map(|(i, _)| i)
            .collect()
    }
}

/// What tells each part of a screen from the others: what it is, its name, and
/// how many such parts are before it. Not its number: around a page, things
/// come and go, and what is on it has another number then.
fn parts(elements: &[Element]) -> Vec<u64> {
    let mut seen: HashMap<(&Role, &str), usize> = HashMap::new();
    let mut parts = Vec::with_capacity(elements.len());
    for Element { role, label, .. } in elements {
        let before = seen.entry((role, label)).or_default();
        *before += 1;
        let mut h = DefaultHasher::new();
        (role, label, *before).hash(&mut h);
        parts.push(h.finish());
    }
    parts
}

/// The number on its screen of what a step was done to, and what was done: it
/// was pressed, its menu was opened.
fn done_to(d: &Did) -> Option<(usize, String)> {
    let Did::Step {
        action,
        failed: None,
        ..
    } = d
    else {
        return None;
    };
    match &**action {
        Action::Press { target }
        | Action::Click { target, .. }
        | Action::FocusOrClick { target } => {
            Some((target.element?.index as usize, step_line(action)?))
        }
        _ => None,
    }
}

/// A step that came to nothing and is for no part of the screen, or for an entry
/// that a list does not have.
fn in_vain(d: &Did) -> Option<String> {
    let Did::Step {
        action,
        failed,
        idle,
    } = d
    else {
        return None;
    };
    let alone = matches!(
        **action,
        Action::Scroll { .. }
            | Action::WaitFor { .. }
            | Action::Key { .. }
            | Action::OpenApp { .. }
            | Action::Navigate { .. }
    );
    // A list that has no such entry will not have it the next time.
    let is_missing = matches!(**action, Action::SetValue { .. })
        && matches!(
            failed,
            Some(StepError::Platform(PlatformError::NoSuchChoice { .. }))
        );
    let vain = is_missing || alone && (*idle || failed.is_some());
    vain.then(|| step_line(action)).flatten()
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
        let shows = Shows(picture(screen));
        self.pressed.look(&shows.0, &screen.elements);
        self.see(shows, page(screen))
    }

    fn see(&mut self, shows: Shows, page: Option<String>) -> Option<String> {
        // Something that is still loading is no place.
        if shows.0.len() < FEW {
            return None;
        }
        let from_the_page = page.and_then(|p| told(self.pages.look(p)));
        told(self.screens.look(shows)).or(from_the_page)
    }

    /// The screen that was last looked at, without what was pressed on it
    /// again and again for nothing. A button that sends stays: without it, a
    /// form looks as if it had been sent. And so does the note in a list that
    /// is open: without it, there seems to be no such note. `hint` may tell to
    /// do something else to it, such as a double click.
    pub fn without_what_led_nowhere(
        &self,
        screen: &Arc<Snapshot>,
        hint: Option<&str>,
    ) -> Arc<Snapshot> {
        let all = &screen.elements;
        let stays = |e: &Element| {
            e.label.is_empty()
                || e.selected
                || e.role.is_text_input()
                || sends(&e.label)
                || hint.is_some_and(|h| h.contains(&short(&e.label)))
        };
        let mut gone: HashSet<usize> = self.pressed.for_nothing().into_iter().collect();
        gone.retain(|i| all.get(*i).is_some_and(|e| !stays(e)));
        if gone.is_empty() {
            return screen.clone();
        }
        let mut left = Snapshot::clone(screen);
        for (i, e) in left.elements.iter_mut().enumerate() {
            // The text of a button may be a part of its own in it.
            let of_it = |a: usize| gone.contains(&a) && all[a].label == all[i].label;
            // And a press on a row goes to the link in it.
            let goes_to_it = || {
                let link = held(all, i).filter(|_| !stays(&all[i]));
                link.is_some_and(|l| gone.contains(&(l.token.index as usize)))
            };
            if upward(all, i).any(of_it) || goes_to_it() {
                silence(e);
            }
        }
        Arc::new(left)
    }

    /// What came to nothing on the screen that was last looked at, and would
    /// once more. A page that is at its end is so after one scroll, and a list
    /// has what it has. What is waited for may still come, once.
    pub fn in_vain(&self) -> Vec<String> {
        let here = self.pressed.here.map(|i| &self.pressed.on[i].vain);
        let all = [here.map_or(&[][..], Vec::as_slice), &self.pressed.no_apps].concat();
        let often = |line: &String| {
            let enough = if line.starts_with("scroll ") || line.starts_with("set ") {
                1
            } else {
                OFTEN
            };
            all.iter().filter(|l| *l == line).count() >= enough
        };
        let mut vain: Vec<String> = all.iter().filter(|l| often(l)).cloned().collect();
        vain.sort();
        vain.dedup();
        vain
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
        self.pressed.ran(steps);
    }
}

/// Makes a part of the screen say nothing. Such a part is not shown, and the
/// others keep their numbers.
pub(super) fn silence(e: &mut Element) {
    e.label.clear();
    e.value = None;
    e.enabled = false;
    e.focused = false;
    e.selected = false;
}

#[cfg(test)]
mod tests {
    use super::*;
    use deskmage_core::action::Target;
    use deskmage_core::geometry::Rect;
    use deskmage_core::snapshot::{AppContext, ElementSource};
    use deskmage_core::token::ElementToken;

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

    /// A screen with these parts, each in the one before it that is less far in.
    fn screen(parts: &[(usize, Role, &str)]) -> Arc<Snapshot> {
        let mut elements: Vec<Element> = Vec::new();
        for (i, (depth, role, label)) in parts.iter().enumerate() {
            elements.push(Element {
                token: ElementToken::new(1, i as u32),
                source: ElementSource::Ax,
                role: role.clone(),
                label: (*label).into(),
                value: None,
                frame: Rect::new(0.0, 20.0 * i as f64, 100.0, 18.0),
                enabled: true,
                focused: false,
                selected: false,
                secure: false,
                parent: (0..i)
                    .rev()
                    .find(|a| parts[*a].0 < *depth)
                    .map(|a| a as u32),
                identity: i as u64 + 1,
            });
        }
        Arc::new(Snapshot {
            generation: 1,
            apps: vec![(ElementSource::Ax, AppContext::default())],
            elements,
        })
    }

    fn press_on(screen: &Snapshot, label: &str, idle: bool) -> Did {
        let e = screen.elements.iter().find(|e| e.label == label);
        Did::Step {
            action: Box::new(Action::Press {
                target: Target {
                    element: e.map(|e| e.token),
                    ..Target::label(label)
                },
            }),
            failed: None,
            idle,
        }
    }

    fn names(screen: &Snapshot) -> String {
        let all: Vec<&str> = screen.elements.iter().map(|e| &*e.label).collect();
        all.join("|")
    }

    #[test]
    fn what_came_to_nothing_on_a_screen_is_in_vain_there() {
        let did = |action: Action, error: Option<StepError>, idle: bool| Did::Step {
            action: Box::new(action),
            failed: error,
            idle,
        };
        let scroll = |dy: i32, idle| {
            let target = None;
            did(Action::Scroll { target, dx: 0, dy }, None, idle)
        };
        let wait = || {
            let (op, ms) = ("wait_for", 8000);
            let any = serde_json::json!([{"ax_changed": true}]);
            let wait = serde_json::json!({"op": op, "any": any, "timeout_ms": ms});
            let late = StepError::Timeout { op, ms };
            did(serde_json::from_value(wait).unwrap(), Some(late), false)
        };
        let page = |name| {
            screen(&[
                (0, Role::Window, "Settings"),
                (1, Role::Button, "Apply"),
                (1, Role::Button, "Back"),
                (1, Role::StaticText, name),
            ])
        };
        let (top, end) = (page("Editor"), page("Memory"));
        let mut been = Been::default();
        let in_vain = |been: &mut Been, at: &Snapshot| {
            been.look(at);
            been.in_vain().join("|")
        };
        let choose = |error| {
            let set = Action::SetValue {
                target: Target::label("Subject"),
                value: "Computer Vision".into(),
            };
            did(set, Some(error), false)
        };
        assert_eq!(in_vain(&mut been, &top), "");
        been.ran(&[scroll(300, false)]);
        assert_eq!(in_vain(&mut been, &end), "");
        // It is the end of the page.
        been.ran(&[scroll(300, true)]);
        assert_eq!(in_vain(&mut been, &end), "scroll down");
        // What takes long may take longer, but not for ever.
        been.ran(&[wait()]);
        assert_eq!(in_vain(&mut been, &end), "scroll down");
        been.ran(&[wait()]);
        assert_eq!(in_vain(&mut been, &end), "scroll down|wait");
        // A button is another matter: it is no longer shown.
        been.ran(&[press_on(&end, "Apply", true), press_on(&end, "Apply", true)]);
        assert_eq!(in_vain(&mut been, &end), "scroll down|wait");
        assert_eq!(in_vain(&mut been, &top), "");
        assert_eq!(in_vain(&mut been, &end), "scroll down|wait");
        // An app that is not there is so wherever that is asked.
        let no_app = || {
            let notes = Action::OpenApp {
                name: "Notes".into(),
            };
            let error = StepError::NoSuchApp {
                name: "Notes".into(),
                installed: vec!["Text Editor".into()],
            };
            did(notes, Some(error), false)
        };
        been.look(&top);
        been.ran(&[no_app()]);
        assert_eq!(in_vain(&mut been, &end), "scroll down|wait");
        been.ran(&[no_app()]);
        assert_eq!(in_vain(&mut been, &top), "open \"Notes\"");
        been.pressed.no_apps.clear();
        // A list has what it has, and a field may take it the next time.
        been.look(&top);
        been.ran(&[choose(StepError::Disabled)]);
        assert_eq!(in_vain(&mut been, &top), "");
        been.ran(&[choose(StepError::Platform(PlatformError::NoSuchChoice {
            value: "Computer Vision".into(),
            choices: vec!["Physics".into(), "Mathematics".into()],
        }))]);
        let set = "set \"Subject\" = \"Computer Vision\"";
        assert_eq!(in_vain(&mut been, &top), set);
    }

    #[test]
    fn what_led_nowhere_twice_is_not_shown_again() {
        let shelf = screen(&[
            (0, Role::Window, "Scores"),
            (1, Role::Link, "Moonlight"),
            (2, Role::StaticText, "Moonlight"),
            (1, Role::Button, "Import"),
            (1, Role::Button, "Settings"),
        ]);
        let score = screen(&[
            (0, Role::Window, "Scores"),
            (1, Role::Button, "Previous"),
            (1, Role::Button, "Loop"),
            (1, Role::StaticText, "Adagio"),
        ]);
        let mut been = Been::default();
        for _ in 0..2 {
            been.look(&shelf);
            assert!(Arc::ptr_eq(
                &been.without_what_led_nowhere(&shelf, None),
                &shelf
            ));
            been.ran(&[press_on(&shelf, "Moonlight", false)]);
            been.look(&score);
            assert!(Arc::ptr_eq(
                &been.without_what_led_nowhere(&score, None),
                &score
            ));
            been.ran(&[press_on(&score, "Previous", false)]);
        }
        been.look(&shelf);
        let left = been.without_what_led_nowhere(&shelf, None);
        assert_eq!(names(&left), "Scores|||Import|Settings");
        been.ran(&[press_on(&shelf, "Import", true)]);
        // That was the first time. And the score is still open from there.
        been.look(&score);
        let left = been.without_what_led_nowhere(&score, None);
        assert_eq!(names(&left), "Scores||Loop|Adagio");
        // Something in front of it is no part of the page, but it moves all
        // that comes after it, and the numbers are others.
        let page = [
            (0, Role::Window, "Scores"),
            (1, Role::WebArea, "Scores"),
            (2, Role::Button, "Play"),
            (2, Role::StaticText, "Moonlight"),
            (2, Role::Button, "Play"),
            (2, Role::StaticText, "Waldstein"),
        ];
        let mut moved = page.to_vec();
        moved.insert(1, (1, Role::StaticText, "Your download is complete"));
        let (page, moved) = (screen(&page), screen(&moved));
        been.look(&page);
        been.ran(&[press_on(&page, "Play", false)]);
        been.look(&moved);
        been.ran(&[press_on(&moved, "Play", false)]);
        for (at, left) in [
            (&page, "Scores|Scores||Moonlight|Play|Waldstein"),
            (
                &moved,
                "Scores|Your download is complete|Scores||Moonlight|Play|Waldstein",
            ),
        ] {
            been.look(at);
            assert_eq!(names(&been.without_what_led_nowhere(at, None)), left);
        }
        // Where anything is different, it may lead elsewhere.
        let mut other = Snapshot::clone(&shelf);
        other.elements[4].label = "Options".into();
        let other = Arc::new(other);
        been.look(&other);
        assert!(Arc::ptr_eq(
            &been.without_what_led_nowhere(&other, None),
            &other
        ));
    }

    /// A press on a row of a page is one on its link. With only the link gone,
    /// the row would be pressed next.
    #[test]
    fn with_a_link_that_led_nowhere_goes_its_row() {
        let parts = [
            (0, Role::Window, "Guide"),
            (1, Role::WebArea, "Guide"),
            (2, Role::Row, "December 2020, an example"),
            (3, Role::Link, "December 2020"),
            (3, Role::StaticText, "an example"),
            (2, Role::Row, "Keyboard"),
            (3, Role::Link, "Keyboard"),
        ];
        let guide = screen(&parts);
        let mut chosen = Snapshot::clone(&guide);
        chosen.elements[2].selected = true;
        for (at, left) in [
            (guide, "Guide|Guide|||an example|Keyboard|Keyboard"),
            (
                Arc::new(chosen),
                "Guide|Guide|December 2020, an example||an example|Keyboard|Keyboard",
            ),
        ] {
            let mut been = Been::default();
            for _ in 0..2 {
                been.look(&at);
                been.ran(&[press_on(&at, "December 2020", false)]);
            }
            been.look(&at);
            assert_eq!(names(&been.without_what_led_nowhere(&at, None)), left);
        }
    }

    #[test]
    fn a_button_that_sends_and_a_field_stay() {
        let form = screen(&[
            (0, Role::Window, "Contact"),
            (1, Role::TextField, "Name"),
            (1, Role::Button, "Check"),
            (1, Role::Button, "Send message"),
        ]);
        let mut been = Been::default();
        for _ in 0..3 {
            been.look(&form);
            been.ran(&[
                press_on(&form, "Name", true),
                press_on(&form, "Check", true),
                press_on(&form, "Send message", true),
            ]);
        }
        been.look(&form);
        let left = been.without_what_led_nowhere(&form, None);
        assert_eq!(names(&left), "Contact|Name||Send message");
        let hint = Some("Double-click “Check”.");
        assert!(Arc::ptr_eq(
            &been.without_what_led_nowhere(&form, hint),
            &form
        ));
    }

    #[test]
    fn of_many_steps_the_last_ones_are_told() {
        let steps: Vec<String> = (1..=6).map(|i| format!("press \"{i}\"")).collect();
        let want = here("press \"3\", press \"4\", press \"5\", press \"6\"");
        assert_eq!(told(&steps), want);
        assert_eq!(told(&[]), None);
    }
}

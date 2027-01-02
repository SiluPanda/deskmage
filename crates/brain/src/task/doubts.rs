//! What speaks against it when a planner says that a task is done, as far as that
//! can be told without a model. It hears each of these once.

use deskmage_core::action::{Action, Target};
use deskmage_core::firewall::is_calculator;
use deskmage_core::firewall::normalize::label_key;
use deskmage_core::snapshot::{Element, Role, Snapshot};

use super::{files, open_list, threw_away, worked};
use crate::planner::Did;

const THROWN: &str = "That is not done: what you filled in was given up with “Cancel”, and nothing \
                      was saved. Do it again, and save it.\n";
const LISTED: &str = "That is not done: the list that you opened is still open, and nothing in it was \
                      chosen. Press the entry that is meant.\n";
const MADE_UP: &str = "That is not done: the calculator does not show this result. Work it out there, \
                       and read what it shows.\n";
const NOT_COUNTED: &str = "That is no answer yet: the request asks how many or how much. Look where \
                           that can be seen, and say the number.\n";
const NOT_THERE: &str = "That is not done: the folder in front does not show it. Do the step that is \
                         missing.\n";
const NOT_SET: &str = "That is not done: the box or switch that the request is about is still as it \
                       was. It gets pressed now.\n";

/// What was told already.
#[derive(Default)]
pub(super) struct Doubts {
    thrown: bool,
    listed: bool,
    made_up: bool,
    not_counted: bool,
    not_there: bool,
    not_set: bool,
}

pub(super) enum Doubt {
    /// The planner gets to hear it, and goes on.
    Again(&'static str),
    /// The same, and the step that is missing is plain.
    Do(&'static str, Box<Action>),
    /// It has heard it, and says the same again. Nobody can confirm that.
    Stays,
}

impl Doubts {
    /// What speaks against `summary`, on the screen as it is now.
    pub fn about(
        &mut self,
        request: &str,
        summary: &str,
        did: &[Did],
        screen: Option<&Snapshot>,
    ) -> Option<Doubt> {
        let tell = |told: &mut bool, text| match std::mem::replace(told, true) {
            true => Doubt::Stays,
            false => Doubt::Again(text),
        };
        if threw_away(request, did) {
            return Some(tell(&mut self.thrown, THROWN));
        }
        if !self.listed && open_list(did, screen).is_some() {
            return Some(tell(&mut self.listed, LISTED));
        }
        if screen.is_some_and(|s| is_made_up(request, summary, s)) {
            return Some(tell(&mut self.made_up, MADE_UP));
        }
        if screen.is_some_and(|s| files::is_not_done(request, did, s)) {
            return Some(tell(&mut self.not_there, NOT_THERE));
        }
        // It may have a good reason to say no number.
        if !self.not_counted && lacks_the_number(request, summary) {
            return Some(tell(&mut self.not_counted, NOT_COUNTED));
        }
        // Once it has pressed something, this could make it press a box again.
        let only_opened =
            worked(did).all(|a| matches!(a, Action::OpenApp { .. } | Action::Navigate { .. }));
        let as_it_was = screen.filter(|_| only_opened);
        if let Some(it) = as_it_was.and_then(|s| still_as_it_was(request, s)) {
            let step = Action::Press {
                target: Target::token(it.token),
            };
            return Some(match std::mem::replace(&mut self.not_set, true) {
                true => Doubt::Stays,
                false => Doubt::Do(NOT_SET, Box::new(step)),
            });
        }
        None
    }
}

/// Whether `summary` tells of a result that the calculator in front does not show.
/// A small model typed "1764√", which is no sum, and said "1764√ = 42".
fn is_made_up(request: &str, summary: &str, screen: &Snapshot) -> bool {
    if !screen.apps.first().is_some_and(|(_, a)| is_calculator(a)) {
        return false;
    }
    // Its keys have numbers as well.
    let shows = screen.elements.iter().filter(|e| e.role != Role::Button);
    let texts = shows.flat_map(|e| [Some(&*e.label), e.value.as_deref()]);
    let shown: Vec<Number> = texts.flatten().flat_map(numbers).collect();
    let asked: Vec<Number> = numbers(request).collect();
    let mut told = numbers(summary)
        .filter(|n| !asked.iter().any(|a| n.is(a)))
        .peekable();
    // What goes with a result that is there may be worked out from it.
    !shown.is_empty() && told.peek().is_some() && !told.any(|n| shown.iter().any(|s| n.is(s)))
}

/// The one box or switch that `request` wants on, if it is off, or the other way
/// round. Told to tick the first checkbox of a page, a small model said at once
/// that it is on, and said so again when it heard that it is not.
fn still_as_it_was<'a>(request: &str, screen: &'a Snapshot) -> Option<&'a Element> {
    const ON: [&str; 6] = [
        "tick ",
        "check ",
        "turn on ",
        "switch on ",
        "enable ",
        "activate ",
    ];
    const OFF: [&str; 7] = [
        "untick ",
        "uncheck ",
        "turn off ",
        "switch off ",
        "disable ",
        "deactivate ",
        "clear ",
    ];
    const KINDS: [&str; 6] = [
        "checkbox",
        "check box",
        "tick box",
        "box",
        "switch",
        "toggle",
    ];
    /// More than this one is wanted, or something after it.
    const MORE: [&str; 9] = [
        "and", "then", "all", "every", "both", "if", "unless", "except", "until",
    ];
    let key = label_key(request);
    let key = key.strip_prefix("please ").unwrap_or(&key);
    let after = |verbs: &[&str]| verbs.iter().find_map(|v| key.strip_prefix(v));
    let (what, wanted) = match (after(&ON), after(&OFF)) {
        (Some(what), _) => (what, true),
        (_, Some(what)) => (what, false),
        _ => return None,
    };
    if what.split(' ').any(|w| MORE.contains(&w)) {
        return None;
    }
    let what = what.strip_prefix("the ").unwrap_or(what);
    let boxes: Vec<_> = screen
        .elements
        .iter()
        .filter(|e| e.role == Role::CheckBox)
        .collect();
    let in_order = ["first ", "second ", "third "];
    let nth = in_order.iter().enumerate().find_map(|(n, word)| {
        let kind = what.strip_prefix(word)?;
        KINDS.contains(&kind).then_some(n)
    });
    let it = match nth {
        Some(n) => *boxes.get(n)?,
        None => {
            let is_it = |label: &str| {
                let label = label_key(label);
                let rest = what.strip_prefix(&*label).map(str::trim_start);
                !label.is_empty() && rest.is_some_and(|r| r.is_empty() || KINDS.contains(&r))
            };
            let mut named = boxes.iter().filter(|e| is_it(&e.label));
            *named.next().filter(|_| named.next().is_none())?
        }
    };
    let other = if wanted { "0" } else { "1" };
    (it.enabled && it.value.as_deref() == Some(other)).then_some(it)
}

/// A number as it is written, which may be read in two ways: "1,764".
struct Number(Vec<(f64, usize)>);

impl Number {
    fn read(text: &str) -> Option<Number> {
        let text = text.trim_matches(|c: char| !c.is_ascii_digit());
        let with = |point: char| {
            let plain = text.chars().filter(|c| c.is_ascii_digit() || *c == point);
            let plain: String = plain.map(|c| if c == point { '.' } else { c }).collect();
            let places = plain.split_once('.').map_or(0, |(_, after)| after.len());
            Some((plain.parse::<f64>().ok()?, places))
        };
        let both: Vec<_> = ['.', ','].into_iter().filter_map(with).collect();
        (!both.is_empty()).then_some(Number(both))
    }

    /// The same number, or `other` rounded to as many places as this has.
    fn is(&self, other: &Number) -> bool {
        self.0.iter().any(|(a, places)| {
            let places = i32::try_from(*places).unwrap_or(i32::MAX);
            let near = 0.5 * 10f64.powi(-places) * (1.0 + 1e-6);
            other.0.iter().any(|(b, _)| (a - b).abs() <= near)
        })
    }
}

fn numbers(text: &str) -> impl Iterator<Item = Number> + '_ {
    // Spaces that hold a number together, and the Swiss way.
    const IN_IT: [char; 6] = ['.', ',', '\'', '’', '\u{a0}', '\u{202f}'];
    text.split(|c: char| !c.is_ascii_digit() && !IN_IT.contains(&c))
        .filter_map(Number::read)
}

/// Whether `request` asks how many there are of something, and `summary` says no
/// number. Asked how many things are on a list, a small model said that the
/// folder has that list.
fn lacks_the_number(request: &str, summary: &str) -> bool {
    const ASKS: [&str; 7] = [
        "how many ",
        "how much ",
        "tell me how many ",
        "tell me how much ",
        "find out how many ",
        "find out how much ",
        "count ",
    ];
    const NUMBERS: [&str; 38] = [
        "no",
        "none",
        "nothing",
        "nobody",
        "empty",
        "zero",
        "a",
        "an",
        "one",
        "single",
        "two",
        "both",
        "couple",
        "three",
        "four",
        "five",
        "six",
        "seven",
        "eight",
        "nine",
        "ten",
        "eleven",
        "twelve",
        "dozen",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
        "twenty",
        "thirty",
        "forty",
        "fifty",
        "hundred",
        "thousand",
        "million",
    ];
    let mut sentences = request.split(['.', '?', '!', ';', '\n']).map(label_key);
    let asks = sentences.any(|s| {
        let s = s.strip_prefix("please ").unwrap_or(&s);
        ASKS.iter().any(|a| s.starts_with(a))
    });
    let said = label_key(summary);
    asks && !said.contains(|c: char| c.is_numeric())
        && !said.split(' ').any(|w| NUMBERS.contains(&w))
}

#[cfg(test)]
mod tests {
    use super::*;
    use deskmage_core::geometry::Rect;
    use deskmage_core::snapshot::{AppContext, ElementSource};
    use deskmage_core::token::ElementToken;

    fn calculator(id: &str, shows: &[(Role, &str, Option<&str>)]) -> Snapshot {
        let app = AppContext {
            name: "Calculator".into(),
            bundle_id: Some(id.into()),
            ..AppContext::default()
        };
        let element = |(role, label, value): &(Role, &str, Option<&str>)| Element {
            token: ElementToken::new(1, 0),
            source: ElementSource::Ax,
            identity: 0,
            role: role.clone(),
            label: (*label).into(),
            value: value.map(str::to_string),
            frame: Rect::new(0.0, 0.0, 10.0, 10.0),
            enabled: true,
            focused: false,
            selected: false,
            secure: false,
            parent: None,
        };
        Snapshot {
            generation: 1,
            apps: vec![(ElementSource::Ax, app)],
            elements: shows.iter().map(element).collect(),
        }
    }

    /// "Tick the first checkbox": "It is on." Neither was.
    #[test]
    fn a_box_that_is_still_off_is_not_ticked() {
        let page = calculator(
            "com.google.Chrome",
            &[
                (Role::CheckBox, "", Some("0")),
                (Role::StaticText, "checkbox 1", None),
                (Role::CheckBox, "", Some("1")),
                (Role::CheckBox, "Notifications", Some("0")),
                (Role::CheckBox, "Wi-Fi", Some("1")),
                (Role::CheckBox, "Mixed", None),
            ],
        );
        for (request, want) in [
            ("Tick the first checkbox", true),
            ("please check the first box", true),
            ("turn on notifications", true),
            ("Turn off Wi-Fi.", true),
            ("untick the second checkbox", true),
            ("tick the second checkbox", false),
            ("untick the first checkbox", false),
            ("turn on Wi-Fi", false),
            ("enable mixed", false),
            ("tick the fifth checkbox", false),
            // More is wanted than this one, or it is about something else.
            ("turn on notifications and Bluetooth", false),
            ("turn on notifications for Mail", false),
            ("check the first box of chocolates", false),
            ("tell me if notifications are on", false),
        ] {
            assert_eq!(still_as_it_was(request, &page).is_some(), want, "{request}");
        }
        let mut doubts = Doubts::default();
        let mut hears = |did: &[Did]| {
            let doubt = doubts.about("Tick the first checkbox", "It is on.", did, Some(&page));
            match doubt {
                Some(Doubt::Do(NOT_SET, step)) if matches!(*step, Action::Press { .. }) => "press",
                Some(Doubt::Stays) => "stays",
                _ => "",
            }
        };
        let press = Did::Step {
            action: Box::new(Action::Key {
                combo: "Space".parse().unwrap(),
                target: None,
            }),
            failed: None,
            idle: false,
        };
        assert_eq!(hears(&[press]), "");
        assert_eq!(hears(&[]), "press");
        // It was not pressed, for whatever reason, and is no more on than before.
        assert_eq!(hears(&[]), "stays");
    }

    #[test]
    fn a_result_that_the_calculator_does_not_show_is_made_up() {
        const ROOT: &str = "what is the square root of 1764? use the calculator";
        const GNOME: &str = "org.gnome.Calculator";
        let shows = |text: &str| {
            let keys = (Role::Button, "42", None);
            calculator(GNOME, &[(Role::TextArea, "", Some(text)), keys])
        };
        for (request, says, shown, want) in [
            (ROOT, "1764√ = 42", "1764√", true),
            (ROOT, "√1764 = 42", "42", false),
            (ROOT, "The square root of 1764 is 42.", "√1764 = 42", false),
            (ROOT, "The calculator shows 1764√.", "1764√", false),
            (ROOT, "It is open.", "1764√", false),
            // Nothing can be read there.
            (ROOT, "It is 42.", "", false),
            ("what is 10 / 3?", "It is about 3.33.", "3.333333333", false),
            ("what is 2 / 3?", "It is 0.67.", "0.666666667", false),
            ("what is 2 / 3?", "It is 0.76.", "0.666666667", true),
            ("12 times 31", "12 × 31 = 1,372", "372", true),
            ("1000 times 31", "It is 31,000.", "31000", false),
            ("1000 mal 31,5", "Das sind 31.500.", "31500", false),
            // The sum goes with the tip.
            (
                "work out an 18% tip on 65 dollars",
                "The tip is $11.70, so $76.70 in all.",
                "11.7",
                false,
            ),
        ] {
            assert_eq!(is_made_up(request, says, &shows(shown)), want, "{says}");
        }
        // Another app may tell it in its own way.
        let notes = calculator("org.gnome.TextEditor", &[(Role::TextArea, "", Some("1"))]);
        assert!(!is_made_up(ROOT, "1764√ = 42", &notes));
    }

    #[test]
    fn how_many_is_answered_with_a_number() {
        const LIST: &str = "how many things are on my packing list in Documents?";
        for (request, says, want) in [
            (LIST, "Documents has Packing list.txt.", true),
            (LIST, "There are 3 things on it.", false),
            (LIST, "Three: passport, charger and socks.", false),
            (LIST, "The list is empty.", false),
            (
                "Open my list. How much is the rent?",
                "The budget is open.",
                true,
            ),
            (
                "what is on my list?",
                "Documents has Packing list.txt.",
                false,
            ),
            (
                "write to Anna and ask how many people come",
                "It is sent.",
                false,
            ),
        ] {
            assert_eq!(lacks_the_number(request, says), want, "{request}: {says}");
        }
    }

    #[test]
    fn a_planner_hears_each_doubt_once() {
        let calc = calculator(
            "org.gnome.Calculator",
            &[(Role::TextArea, "", Some("1764√"))],
        );
        let mut doubts = Doubts::default();
        let root = "what is the square root of 1764?";
        let mut about = |says| doubts.about(root, says, &[], Some(&calc));
        assert!(matches!(about("It is 42."), Some(Doubt::Again(MADE_UP))));
        assert!(matches!(about("It is 42."), Some(Doubt::Stays)));
        assert!(about("It shows 1764√.").is_none());
        let mut count = |says| doubts.about("how many are there?", says, &[], None);
        assert!(matches!(count("It is open."), Some(Doubt::Again(_))));
        assert!(count("It is open.").is_none());
    }
}

//! A time in two boxes, one for the hour and one for the minute, as the apps
//! for alarms have them. They often have no names, and a small model wrote
//! "645" in the first one.

use deskmage_core::action::{Action, Target};
use deskmage_core::snapshot::{Element, Role};

use super::{named, typed_into};
use crate::task::hours::{self, Time};

/// How far apart the two boxes are, in elements: the colon, and what is around
/// it.
const NEAR: usize = 5;

/// What to do instead of `a`, if it writes a whole time in one of two such
/// boxes.
pub fn in_boxes(elements: &[Element], a: &Action) -> Option<Vec<Action>> {
    let Action::SetValue { target, value } = a else {
        return None;
    };
    let time = time(value)?;
    let (hour, minute) = boxes(elements, target.element?.index as usize)?;
    let half = half(elements, minute);
    let is_late = time.hour >= 12;
    let hour_shown = match half {
        Some(_) => time.on_a_clock(),
        None => time.hour,
    };
    let set = |i: usize, n: u32| Action::SetValue {
        target: named(&elements[i]),
        value: format!("{n:02}"),
    };
    let mut steps = vec![set(hour, hour_shown), set(minute, time.minute)];
    // A button that turns from AM to PM. "6:45" does not say which.
    let says_half = value.to_ascii_lowercase().contains('m') || time.hour > 12;
    steps.extend(
        half.filter(|(_, is_pm)| says_half && *is_pm != is_late)
            .map(|(i, _)| {
                let target: Target = named(&elements[i]);
                Action::Press { target }
            }),
    );
    Some(steps)
}

/// "6:45", "06.45", "6:45 pm", and "645" as well. Not "6", which can be the hour
/// alone.
fn time(value: &str) -> Option<Time> {
    let value = value.trim();
    if value.len() >= 3 && value.len() <= 4 && value.bytes().all(|b| b.is_ascii_digit()) {
        let n: u32 = value.parse().ok()?;
        let (hour, minute) = (n / 100, n % 100);
        return (hour < 24 && minute < 60).then_some(Time { hour, minute });
    }
    hours::shown(value).filter(|_| value.contains([':', '.']) || value.ends_with(['m', 'M']))
}

/// The boxes for the hour and the minute, if `i` is one of them.
fn boxes(elements: &[Element], i: usize) -> Option<(usize, usize)> {
    let is_box = |i: &usize| {
        let e = &elements[*i];
        let value = e.value.as_deref().unwrap_or_default().trim();
        typed_into(e) && value.len() <= 2 && value.parse::<u32>().is_ok()
    };
    let is_colon = |i: usize| {
        let e = &elements[i];
        e.role == Role::StaticText && matches!(e.label.trim(), ":" | "∶" | "：")
    };
    elements.get(i)?;
    let pair = |a: usize, b: usize| (a + 1..b).any(is_colon).then_some((a, b));
    let next = (i + 1..elements.len()).take(NEAR).find(is_box);
    let before = (0..i).rev().take(NEAR).find(is_box);
    let here = Some(i).filter(is_box)?;
    let as_hour = next.and_then(|n| pair(here, n));
    as_hour.or_else(|| before.and_then(|b| pair(b, here)))
}

/// The button with AM or PM right after the boxes, and whether it is PM.
fn half(elements: &[Element], minute: usize) -> Option<(usize, bool)> {
    let after = (minute + 1..elements.len()).take(NEAR);
    let mut buttons = after.filter(|i| elements[*i].role == Role::Button);
    buttons.find_map(
        |i| match elements[i].label.trim().to_ascii_lowercase().as_str() {
            "am" => Some((i, false)),
            "pm" => Some((i, true)),
            _ => None,
        },
    )
}

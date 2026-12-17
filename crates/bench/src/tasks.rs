//! Tasks on the simulated desktop, as a planner would send them. The Phase 3
//! scenarios measure them, and `opendive demo` shows them, so the demo
//! runs the same steps the report measured.

use opendive_core::action::{Action, MouseButton, PointSpec, Target};
use opendive_core::geometry::{Point, Rect};
use opendive_core::platform::{MouseEvent, MouseEventKind};
use serde_json::{Value, json};

use crate::rig::Rig;
use crate::rng::SplitMix64;
use crate::sim::SimLog;

/// An action from its JSON, the form a planner sends.
pub fn action(v: Value) -> Action {
    serde_json::from_value(v).expect("a valid action")
}

// ------------------------------------------------------------------ search

/// The search, by label, as a planner sends it.
const SEARCH: &str = r#"{"op": "focus_or_click", "target": {"label": "Search", "role": "search_field"}}
{"op": "type", "text": "QUERY", "clear_first": true}
{"op": "key", "combo": "Return"}
{"op": "wait_for", "any": [{"ax_changed": true}, {"frame_diff_pct": 1.5}], "timeout_ms": 1500}
"#;

/// The search for `query`, as a planner writes it: one action per line.
pub fn search(query: &str) -> String {
    let quoted = serde_json::to_string(query).expect("a string serializes");
    SEARCH.replace("QUERY", &quoted[1..quoted.len() - 1])
}

/// The same search, as actions.
pub fn search_actions(query: &str) -> Vec<Action> {
    search(query)
        .lines()
        .map(|l| serde_json::from_str(l).expect("a valid action"))
        .collect()
}

// --------------------------------------------------------------------- aim

/// Canvas text no element carries, as a game or a drawing app shows it.
pub const CANVAS: [(&str, Rect); 4] = [
    ("Start game", Rect::new(400.0, 400.0, 120.0, 40.0)),
    ("Level 2", Rect::new(980.0, 260.0, 100.0, 36.0)),
    ("Undo move", Rect::new(1080.0, 700.0, 130.0, 36.0)),
    ("Hint", Rect::new(700.0, 820.0, 80.0, 32.0)),
];
/// The sim's New Note button.
pub const NEW_NOTE: Rect = Rect::new(120.0, 120.0, 90.0, 28.0);

/// A point on `screen` as a planner gives it: thousandths of the screen.
pub fn norm(p: Point, screen: Rect) -> PointSpec {
    let n = |v: f64, extent: f64| (v / extent * 1001.0 - 0.5).round().clamp(0.0, 1000.0) as u16;
    PointSpec::Norm {
        x: n(p.x - screen.x, screen.w),
        y: n(p.y - screen.y, screen.h),
    }
}

/// The planner's point for `at`: 240–440 pt off in any direction, kept on
/// the screen (so a little less near its edges).
pub fn misaim(at: Point, rng: &mut SplitMix64, screen: Rect) -> Point {
    let d = rng.range_f64(240.0, 440.0);
    let a = rng.range_f64(0.0, std::f64::consts::TAU);
    Point::new(
        (at.x + d * a.cos()).clamp(screen.x + 1.0, screen.max_x() - 1.0),
        (at.y + d * a.sin()).clamp(screen.y + 1.0, screen.max_y() - 1.0),
    )
}

pub fn click(target: Target) -> Action {
    Action::Click {
        target,
        button: MouseButton::Left,
        count: 1,
        modifiers: Vec::new(),
    }
}

/// Where the last click went down.
pub fn last_down(r: &Rig) -> Option<Point> {
    r.sim.log().into_iter().rev().find_map(|l| match l {
        SimLog::Mouse(MouseEvent {
            kind: MouseEventKind::Down(_),
            at,
            ..
        }) => Some(at),
        _ => None,
    })
}

// ------------------------------------------------------------ shadow tools

/// Nine more notes, so the list holds twelve.
pub const MORE_NOTES: [(&str, &str); 9] = [
    ("Book club", "next: The Dispossessed"),
    ("Gift ideas", "a scarf for Sam"),
    ("Recipes", "lentil soup, 40 min"),
    ("Car service", "due in March"),
    ("Garden", "plant the tulips"),
    ("Movies", "watch Perfect Days"),
    ("Podcast", "episode 12 notes"),
    ("Running", "5k on Sunday"),
    ("Plants", "water the fern"),
];

/// The line the edit adds to every note.
pub const STAMP: &str = "Reviewed in December";

/// What a GUI agent sends to add the line to each note: select it, wait
/// for its text, set the new text.
pub fn through_the_app(notes: &[(String, String)]) -> Vec<Action> {
    let body = json!({"label": "Note body", "role": "text_area"});
    notes
        .iter()
        .flat_map(|(title, text)| {
            [
                action(json!({"op": "press", "target": {"label": title, "role": "row"}})),
                action(json!({
                    "op": "wait_for",
                    "all": [{"value_equals": {"target": body, "value": text}}],
                    "timeout_ms": 1000
                })),
                action(
                    json!({"op": "set_value", "target": body, "value": format!("{text}\n{STAMP}")}),
                ),
            ]
        })
        .collect()
}

/// The same edit as one tool call, on the notes kept as `.md` files in a
/// workspace folder.
pub fn stamp_tool() -> Action {
    action(json!({"op": "tool", "tool": {
        "name": "replace_text",
        "path": ".",
        "glob": "*.md",
        "find": "\\z",
        "replace": format!("\n{STAMP}"),
        "regex": true
    }}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_search_is_four_steps_whatever_the_query() {
        let a = search_actions("Groceries");
        assert_eq!(a.len(), 4);
        assert_eq!(
            a[1],
            action(json!({"op": "type", "text": "Groceries", "clear_first": true}))
        );
        // A query is text, never JSON.
        let a = search_actions(r#"say "hi" \ bye"#);
        assert_eq!(
            a[1],
            action(json!({"op": "type", "text": r#"say "hi" \ bye"#, "clear_first": true}))
        );
        assert_eq!(
            search("Groceries"),
            SEARCH.replace("QUERY", "Groceries"),
            "the planner's text is unchanged"
        );
    }

    #[test]
    fn a_misaimed_point_is_far_off_and_on_the_screen() {
        let screen = Rect::new(0.0, 0.0, 1440.0, 900.0);
        let mut rng = SplitMix64::new(7);
        for (_, rect) in CANVAS {
            let p = misaim(rect.center(), &mut rng, screen);
            assert!(screen.contains(p), "{p:?}");
            assert!(!rect.contains(p), "{p:?} is on {rect:?}");
        }
        assert_eq!(
            norm(Point::new(0.0, 0.0), screen),
            PointSpec::Norm { x: 0, y: 0 }
        );
        assert_eq!(
            norm(Point::new(1440.0, 900.0), screen),
            PointSpec::Norm { x: 1000, y: 1000 }
        );
    }
}

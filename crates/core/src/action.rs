//! Micro-batch action schema.
//!
//! Actions are **strict**: unknown fields are a hard parse error. Silently
//! ignoring a misspelled `clear_first`, or a model-invented `"risk": "green"`
//! / `"confirmed": true`, would let the planner change semantics without the
//! runner noticing. Risk is never an input — the firewall derives it.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::keys::{KeyCombo, Modifier};
use crate::shadow::ToolCall;
use crate::token::ElementToken;

pub const MAX_TEXT_LEN: usize = 10_000;
pub const MAX_LABEL_LEN: usize = 512;
pub const MAX_URL_LEN: usize = 8_192;
pub const MAX_TIMEOUT_MS: u32 = 60_000;
pub const MAX_BATCH_LEN: usize = 64;
pub const DEFAULT_EXPECT_TIMEOUT_MS: u32 = 250;
pub const DEFAULT_DRAG_MS: u32 = 300;

/// How a batch may touch the machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecMode {
    /// Semantic actions only (AXPress / AXSetValue / CDP); never moves the
    /// user's pointer or steals focus.
    #[default]
    Background,
    /// Full foreground control with the companion pointer.
    Drive,
    /// As in `Background`, and with the pointer, as in `Drive`, only for
    /// the steps that an app offers no other way for (since 1.2).
    Auto,
    /// Overlay annotations only; input actions are rejected.
    Guide,
    /// Resolve and classify everything, dispatch nothing.
    DryRun,
}

/// Normalized (0..=1000, relative to the primary display) or global point.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum PointSpec {
    Norm { x: u16, y: u16 },
    Global { x: f64, y: f64 },
}

/// Where an action applies. Locators are tried in order: element token,
/// then label (+role) in the current snapshot, then a point. When a token
/// is given together with a label, the label is an **assertion**: the
/// resolved element's live label must match it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    #[serde(
        default,
        rename = "ref",
        alias = "ax",
        skip_serializing_if = "Option::is_none"
    )]
    pub element: Option<ElementToken>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub point: Option<PointSpec>,
    /// Natural-language hint for the local VLA grounder (Phase 3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vla_hint: Option<String>,
    /// An assertion: the target must be in this app (its name or bundle
    /// id). A target found in another app is not acted on (since 1.1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
}

impl Target {
    pub fn token(t: ElementToken) -> Self {
        Target {
            element: Some(t),
            ..Default::default()
        }
    }

    pub fn label(label: impl Into<String>) -> Self {
        Target {
            label: Some(label.into()),
            ..Default::default()
        }
    }

    pub fn label_role(label: impl Into<String>, role: impl Into<String>) -> Self {
        Target {
            label: Some(label.into()),
            role: Some(role.into()),
            ..Default::default()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ElementQuerySpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub exact: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValueCondition {
    pub target: Target,
    pub value: String,
}

/// Event-driven synchronization conditions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Condition {
    /// Any accessibility notification since the last dispatch.
    AxChanged(bool),
    /// At least this percentage of non-busy screen tiles changed since the
    /// last dispatch.
    FrameDiffPct(f32),
    /// Frame-diff quiescence after the last dispatch.
    UiSettled(bool),
    ElementExists(ElementQuerySpec),
    ElementGone(ElementQuerySpec),
    ValueEquals(ValueCondition),
    Focused(Target),
    TitleContains(String),
    UrlContains(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
}

fn default_count() -> u8 {
    1
}
fn is_one(v: &u8) -> bool {
    *v == 1
}
fn is_left(b: &MouseButton) -> bool {
    *b == MouseButton::Left
}
fn default_expect_timeout() -> u32 {
    DEFAULT_EXPECT_TIMEOUT_MS
}
fn default_drag_ms() -> u32 {
    DEFAULT_DRAG_MS
}

/// One micro-batch step.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Click {
        target: Target,
        #[serde(default, skip_serializing_if = "is_left")]
        button: MouseButton,
        #[serde(default = "default_count", skip_serializing_if = "is_one")]
        count: u8,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        modifiers: Vec<Modifier>,
    },
    FocusOrClick {
        target: Target,
    },
    /// Semantic activation (AXPress / DOM click) without pointer movement.
    Press {
        target: Target,
    },
    Focus {
        target: Target,
    },
    SetValue {
        target: Target,
        value: String,
    },
    Type {
        text: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        clear_first: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<Target>,
    },
    Key {
        combo: KeyCombo,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<Target>,
    },
    /// Scroll by points, as in the DOM: `dy > 0` scrolls down (towards the
    /// end of the content), `dx > 0` scrolls right.
    Scroll {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<Target>,
        #[serde(default)]
        dx: i32,
        #[serde(default)]
        dy: i32,
    },
    Drag {
        from: Target,
        to: Target,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        modifiers: Vec<Modifier>,
        #[serde(default = "default_drag_ms")]
        duration_ms: u32,
    },
    WaitFor {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        any: Vec<Condition>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        all: Vec<Condition>,
        timeout_ms: u32,
    },
    Expect {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        any: Vec<Condition>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        all: Vec<Condition>,
        #[serde(default = "default_expect_timeout")]
        timeout_ms: u32,
    },
    Navigate {
        url: String,
    },
    OpenApp {
        name: String,
    },
    /// Mute or unmute the default sound output. Idempotent.
    Mute {
        muted: bool,
    },
    /// Re-observe and return a fresh snapshot. (An empty struct variant,
    /// so unknown fields are rejected like everywhere else.)
    Observe {},
    /// Guide-mode annotation; never touches input.
    Highlight {
        target: Target,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    /// A shadow tool in the workspace folder ([`crate::shadow`]): file and
    /// data operations in one call instead of many clicks.
    Tool {
        tool: ToolCall,
    },
}

#[derive(Debug, Error, Clone, PartialEq)]
pub enum ActionError {
    #[error("{op}: target needs at least one locator (ref, label, point or vla_hint)")]
    EmptyTarget { op: &'static str },
    #[error("{op}: {field} too long ({len} > {max})")]
    TooLong {
        op: &'static str,
        field: &'static str,
        len: usize,
        max: usize,
    },
    #[error("{op}: {msg}")]
    Invalid { op: &'static str, msg: String },
}

/// Every op, in protocol order. A new action must be added here too:
/// [`Action::op_name`] indexes into it.
pub const OPS: [&str; 17] = [
    "click",
    "focus_or_click",
    "press",
    "focus",
    "set_value",
    "type",
    "key",
    "scroll",
    "drag",
    "wait_for",
    "expect",
    "navigate",
    "open_app",
    "mute",
    "observe",
    "highlight",
    "tool",
];

impl Action {
    pub fn op_name(&self) -> &'static str {
        let i = match self {
            Action::Click { .. } => 0,
            Action::FocusOrClick { .. } => 1,
            Action::Press { .. } => 2,
            Action::Focus { .. } => 3,
            Action::SetValue { .. } => 4,
            Action::Type { .. } => 5,
            Action::Key { .. } => 6,
            Action::Scroll { .. } => 7,
            Action::Drag { .. } => 8,
            Action::WaitFor { .. } => 9,
            Action::Expect { .. } => 10,
            Action::Navigate { .. } => 11,
            Action::OpenApp { .. } => 12,
            Action::Mute { .. } => 13,
            Action::Observe {} => 14,
            Action::Highlight { .. } => 15,
            Action::Tool { .. } => 16,
        };
        OPS[i]
    }

    /// Does this action deliver input to the machine (as opposed to
    /// observing, synchronizing, annotating, or setting the sound output)?
    pub fn is_input(&self) -> bool {
        match self {
            Action::Tool { tool } => !tool.read_only(),
            a => !matches!(
                a,
                Action::WaitFor { .. }
                    | Action::Expect { .. }
                    | Action::Observe {}
                    | Action::Highlight { .. }
                    | Action::Mute { .. }
            ),
        }
    }

    /// Does it need the physical pointer (not allowed in Background mode)?
    /// Not a click, a double-click or a right-click: elements can be
    /// pressed, opened and asked for their menu without it.
    pub fn needs_pointer(&self) -> bool {
        match self {
            Action::Drag { .. } => true,
            Action::Click {
                button,
                count,
                modifiers,
                ..
            } => {
                !modifiers.is_empty()
                    || !matches!(
                        (button, count),
                        (MouseButton::Left, 1 | 2) | (MouseButton::Right, 1)
                    )
            }
            _ => false,
        }
    }

    /// This with the pointer: a press as a click in the middle.
    pub fn with_pointer(self) -> Action {
        match self {
            Action::Press { target } | Action::FocusOrClick { target } => Action::Click {
                target,
                button: MouseButton::Left,
                count: 1,
                modifiers: Vec::new(),
            },
            a => a,
        }
    }

    /// Primary target, if any.
    pub fn target(&self) -> Option<&Target> {
        match self {
            Action::Click { target, .. }
            | Action::FocusOrClick { target }
            | Action::Press { target }
            | Action::Focus { target }
            | Action::SetValue { target, .. }
            | Action::Highlight { target, .. } => Some(target),
            Action::Type { target, .. }
            | Action::Key { target, .. }
            | Action::Scroll { target, .. } => target.as_ref(),
            Action::Drag { from, .. } => Some(from),
            _ => None,
        }
    }

    /// Semantic validation beyond what serde enforces.
    pub fn validate(&self) -> Result<(), ActionError> {
        let op = self.op_name();
        let text_limit = |field: &'static str, s: &str, max: usize| {
            if s.len() > max {
                Err(ActionError::TooLong {
                    op,
                    field,
                    len: s.len(),
                    max,
                })
            } else if s.contains('\0') {
                Err(ActionError::Invalid {
                    op,
                    msg: format!("{field} contains NUL"),
                })
            } else {
                Ok(())
            }
        };
        let target_ok = |t: &Target| -> Result<(), ActionError> {
            if t.element.is_none() && t.label.is_none() && t.point.is_none() && t.vla_hint.is_none()
            {
                return Err(ActionError::EmptyTarget { op });
            }
            if let Some(l) = &t.label {
                text_limit("label", l, MAX_LABEL_LEN)?;
            }
            if let Some(r) = &t.role {
                text_limit("role", r, 64)?;
            }
            if let Some(h) = &t.vla_hint {
                text_limit("vla_hint", h, MAX_LABEL_LEN)?;
            }
            if let Some(a) = &t.app {
                text_limit("app", a, MAX_LABEL_LEN)?;
                if a.trim().is_empty() {
                    return Err(ActionError::Invalid {
                        op,
                        msg: "app is empty".into(),
                    });
                }
            }
            match t.point {
                Some(PointSpec::Norm { x, y }) if x > 1000 || y > 1000 => {
                    Err(ActionError::Invalid {
                        op,
                        msg: "normalized point out of 0..=1000".into(),
                    })
                }
                Some(PointSpec::Global { x, y }) if !(x.is_finite() && y.is_finite()) => {
                    Err(ActionError::Invalid {
                        op,
                        msg: "non-finite point".into(),
                    })
                }
                _ => Ok(()),
            }
        };
        let mods_ok = |m: &[Modifier]| {
            let mut seen = Vec::new();
            for x in m {
                if seen.contains(x) {
                    return Err(ActionError::Invalid {
                        op,
                        msg: format!("duplicate modifier {x}"),
                    });
                }
                seen.push(*x);
            }
            Ok(())
        };
        let conds_ok =
            |any: &[Condition], all: &[Condition], timeout: u32| -> Result<(), ActionError> {
                if any.is_empty() && all.is_empty() {
                    return Err(ActionError::Invalid {
                        op,
                        msg: "needs at least one condition".into(),
                    });
                }
                if timeout == 0 || timeout > MAX_TIMEOUT_MS {
                    return Err(ActionError::Invalid {
                        op,
                        msg: format!("timeout_ms must be 1..={MAX_TIMEOUT_MS}"),
                    });
                }
                if any.len() + all.len() > 16 {
                    return Err(ActionError::Invalid {
                        op,
                        msg: "too many conditions".into(),
                    });
                }
                for c in any.iter().chain(all) {
                    match c {
                        Condition::AxChanged(false) | Condition::UiSettled(false) => {
                            return Err(ActionError::Invalid {
                                op,
                                msg: "boolean conditions must be true".into(),
                            });
                        }
                        Condition::FrameDiffPct(p) if !(*p > 0.0 && *p <= 100.0) => {
                            return Err(ActionError::Invalid {
                                op,
                                msg: "frame_diff_pct must be in (0, 100]".into(),
                            });
                        }
                        Condition::ElementExists(q) | Condition::ElementGone(q)
                            if q.label.is_none() && q.role.is_none() =>
                        {
                            return Err(ActionError::Invalid {
                                op,
                                msg: "element query needs a label or role".into(),
                            });
                        }
                        Condition::ValueEquals(v) => {
                            target_ok(&v.target)?;
                            text_limit("value", &v.value, MAX_TEXT_LEN)?;
                        }
                        Condition::Focused(t) => target_ok(t)?,
                        Condition::TitleContains(s) | Condition::UrlContains(s) => {
                            text_limit("pattern", s, MAX_LABEL_LEN)?
                        }
                        _ => {}
                    }
                }
                Ok(())
            };
        match self {
            Action::Click {
                target,
                count,
                modifiers,
                ..
            } => {
                target_ok(target)?;
                mods_ok(modifiers)?;
                if !(1..=3).contains(count) {
                    return Err(ActionError::Invalid {
                        op,
                        msg: "count must be 1..=3".into(),
                    });
                }
                Ok(())
            }
            Action::FocusOrClick { target }
            | Action::Press { target }
            | Action::Focus { target } => target_ok(target),
            Action::SetValue { target, value } => {
                target_ok(target)?;
                text_limit("value", value, MAX_TEXT_LEN)
            }
            Action::Type { text, target, .. } => {
                if let Some(t) = target {
                    target_ok(t)?;
                }
                if text.is_empty() {
                    return Err(ActionError::Invalid {
                        op,
                        msg: "text is empty".into(),
                    });
                }
                text_limit("text", text, MAX_TEXT_LEN)
            }
            Action::Key { target, .. } => target.as_ref().map_or(Ok(()), target_ok),
            Action::Scroll { target, dx, dy } => {
                if let Some(t) = target {
                    target_ok(t)?;
                }
                if *dx == 0 && *dy == 0 {
                    return Err(ActionError::Invalid {
                        op,
                        msg: "dx and dy are both zero".into(),
                    });
                }
                if dx.unsigned_abs() > 10_000 || dy.unsigned_abs() > 10_000 {
                    return Err(ActionError::Invalid {
                        op,
                        msg: "scroll amount too large".into(),
                    });
                }
                Ok(())
            }
            Action::Drag {
                from,
                to,
                modifiers,
                duration_ms,
            } => {
                target_ok(from)?;
                target_ok(to)?;
                mods_ok(modifiers)?;
                if !(16..=5_000).contains(duration_ms) {
                    return Err(ActionError::Invalid {
                        op,
                        msg: "duration_ms must be 16..=5000".into(),
                    });
                }
                Ok(())
            }
            Action::WaitFor {
                any,
                all,
                timeout_ms,
            }
            | Action::Expect {
                any,
                all,
                timeout_ms,
            } => conds_ok(any, all, *timeout_ms),
            Action::Navigate { url } => {
                if url.trim().is_empty() {
                    return Err(ActionError::Invalid {
                        op,
                        msg: "url is empty".into(),
                    });
                }
                text_limit("url", url, MAX_URL_LEN)
            }
            Action::OpenApp { name } => {
                if name.trim().is_empty() {
                    return Err(ActionError::Invalid {
                        op,
                        msg: "name is empty".into(),
                    });
                }
                text_limit("name", name, 256)
            }
            Action::Observe {} | Action::Mute { .. } => Ok(()),
            Action::Highlight { target, label } => {
                target_ok(target)?;
                label
                    .as_deref()
                    .map_or(Ok(()), |l| text_limit("label", l, MAX_LABEL_LEN))
            }
            Action::Tool { tool } => tool.validate().map_err(|msg| ActionError::Invalid {
                op,
                msg: format!("{}: {msg}", tool.name()),
            }),
        }
    }
}

/// A micro-batch as submitted by a planner or client.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Batch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default)]
    pub mode: ExecMode,
    pub actions: Vec<Action>,
}

#[derive(Debug, Error, Clone, PartialEq)]
pub enum BatchError {
    #[error("batch is empty")]
    Empty,
    #[error("batch has {0} actions; the limit is {MAX_BATCH_LEN}")]
    TooLong(usize),
    #[error("step {index}: {error}")]
    Action { index: usize, error: ActionError },
    #[error("step {index}: {op} delivers input, which guide mode forbids")]
    GuideModeInput { index: usize, op: &'static str },
    #[error("step {index}: {op} needs the physical pointer; use drive mode")]
    NeedsDriveMode { index: usize, op: &'static str },
}

impl Batch {
    pub fn validate(&self) -> Result<(), BatchError> {
        if self.actions.is_empty() {
            return Err(BatchError::Empty);
        }
        if self.actions.len() > MAX_BATCH_LEN {
            return Err(BatchError::TooLong(self.actions.len()));
        }
        for (index, a) in self.actions.iter().enumerate() {
            a.validate()
                .map_err(|error| BatchError::Action { index, error })?;
            check_action_mode(self.mode, index, a)?;
        }
        Ok(())
    }
}

/// Mode rules for one action: guide mode never delivers input; background
/// mode never needs the physical pointer.
pub fn check_action_mode(mode: ExecMode, index: usize, a: &Action) -> Result<(), BatchError> {
    if mode == ExecMode::Guide && a.is_input() {
        return Err(BatchError::GuideModeInput {
            index,
            op: a.op_name(),
        });
    }
    if mode == ExecMode::Background && a.needs_pointer() {
        return Err(BatchError::NeedsDriveMode {
            index,
            op: a.op_name(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Result<Action, serde_json::Error> {
        serde_json::from_str(s)
    }

    #[test]
    fn plan_md_example_parses() {
        let batch = r#"[
            {"op": "focus_or_click", "target": {"ax": "s12:4", "label": "Search", "vla_hint": "top search bar"}},
            {"op": "type", "text": "Q4 revenue deck", "clear_first": true},
            {"op": "key", "combo": "Return"},
            {"op": "wait_for", "any": [{"ax_changed": true}, {"frame_diff_pct": 1.5}], "timeout_ms": 1500}
        ]"#;
        let actions: Vec<Action> = serde_json::from_str(batch).unwrap();
        assert_eq!(actions.len(), 4);
        assert!(actions.iter().all(|a| a.validate().is_ok()));
        assert_eq!(
            actions[0].target().unwrap().element,
            Some(ElementToken::new(12, 4))
        );
    }

    #[test]
    fn unknown_fields_and_ops_are_rejected() {
        assert!(parse(r#"{"op":"click","target":{"ref":"s1:2"},"risk":"green"}"#).is_err());
        assert!(parse(r#"{"op":"click","target":{"ref":"s1:2","confirmed":true}}"#).is_err());
        assert!(parse(r#"{"op":"type","text":"x","clearFirst":true}"#).is_err());
        assert!(parse(r#"{"op":"shell","command":"rm -rf /"}"#).is_err());
        assert!(parse(r#"{"op":"observe","extra":1}"#).is_err());
        assert!(
            parse(r#"{"op":"wait_for","any":[{"ax_changed":true,"bogus":1}],"timeout_ms":5}"#)
                .is_err()
        );
        assert!(parse(r#"{"op":"key","combo":"cmd+cmd+q"}"#).is_err());
        assert!(parse(r#"{"op":"click","target":{"ref":"s01:2"}}"#).is_err());
        assert!(
            parse(r#"{"op":"click","target":{"ref":"s1:2","ax":"s1:3"}}"#).is_err(),
            "duplicate locator alias"
        );
    }

    #[test]
    fn semantic_validation() {
        let bad = [
            r#"{"op":"click","target":{}}"#,
            r#"{"op":"click","target":{"ref":"s1:0"},"count":4}"#,
            r#"{"op":"type","text":""}"#,
            r#"{"op":"scroll","dy":0}"#,
            r#"{"op":"wait_for","timeout_ms":100}"#,
            r#"{"op":"wait_for","any":[{"ax_changed":false}],"timeout_ms":100}"#,
            r#"{"op":"wait_for","any":[{"ax_changed":true}],"timeout_ms":0}"#,
            r#"{"op":"wait_for","any":[{"frame_diff_pct":0}],"timeout_ms":10}"#,
            r#"{"op":"drag","from":{"ref":"s1:0"},"to":{"ref":"s1:1"},"duration_ms":5}"#,
            r#"{"op":"click","target":{"point":{"norm":{"x":1001,"y":0}}}}"#,
            r#"{"op":"click","target":{"ref":"s1:0"},"modifiers":["cmd","command"]}"#,
        ];
        for b in bad {
            let a = parse(b).unwrap_or_else(|e| panic!("{b}: {e}"));
            assert!(a.validate().is_err(), "accepted {b}");
        }
    }

    #[test]
    fn mode_rules() {
        let input = Batch {
            id: None,
            mode: ExecMode::Guide,
            actions: vec![parse(r#"{"op":"key","combo":"Return"}"#).unwrap()],
        };
        assert!(matches!(
            input.validate(),
            Err(BatchError::GuideModeInput { .. })
        ));
        let drag = Batch {
            id: None,
            mode: ExecMode::Background,
            actions: vec![
                parse(r#"{"op":"drag","from":{"ref":"s1:0"},"to":{"ref":"s1:1"}}"#).unwrap(),
            ],
        };
        assert!(matches!(
            drag.validate(),
            Err(BatchError::NeedsDriveMode { .. })
        ));
        // Clicks an element can be asked for need no pointer; others do.
        let click = |rest: &str| Batch {
            id: None,
            mode: ExecMode::Background,
            actions: vec![
                parse(&format!(
                    r#"{{"op":"click","target":{{"ref":"s1:0"}}{rest}}}"#
                ))
                .unwrap(),
            ],
        };
        for fine in ["", r#","count":2"#, r#","button":"right""#] {
            assert_eq!(click(fine).validate(), Ok(()), "{fine}");
        }
        for drive in [
            r#","count":3"#,
            r#","button":"middle""#,
            r#","button":"right","count":2"#,
            r#","modifiers":["cmd"]"#,
        ] {
            assert!(
                matches!(
                    click(drive).validate(),
                    Err(BatchError::NeedsDriveMode { .. })
                ),
                "{drive}"
            );
        }
        let guide = Batch {
            id: None,
            mode: ExecMode::Guide,
            actions: vec![parse(r#"{"op":"highlight","target":{"label":"Export"}}"#).unwrap()],
        };
        assert!(guide.validate().is_ok());
    }

    #[test]
    fn canonical_serialization_round_trips() {
        let a = parse(r#"{"op":"click","target":{"ax":"s3:1"},"modifiers":["command","shift"]}"#)
            .unwrap();
        let s = serde_json::to_string(&a).unwrap();
        assert_eq!(
            s,
            r#"{"op":"click","target":{"ref":"s3:1"},"modifiers":["cmd","shift"]}"#
        );
        assert_eq!(parse(&s).unwrap(), a);
    }

    #[test]
    fn op_names_are_the_protocol_tags() {
        let sample = |op: &str| {
            let fields = match op {
                "click" | "focus_or_click" | "press" | "focus" | "highlight" => {
                    r#","target":{"ref":"s1:0"}"#
                }
                "set_value" => r#","target":{"ref":"s1:0"},"value":"v""#,
                "type" => r#","text":"t""#,
                "key" => r#","combo":"Return""#,
                "scroll" => r#","dy":1"#,
                "drag" => r#","from":{"ref":"s1:0"},"to":{"ref":"s1:1"}"#,
                "wait_for" => r#","any":[{"ax_changed":true}],"timeout_ms":100"#,
                "expect" => r#","any":[{"ax_changed":true}]"#,
                "navigate" => r#","url":"https://example.com""#,
                "open_app" => r#","name":"Notes""#,
                "mute" => r#","muted":true"#,
                "observe" => "",
                "tool" => r#","tool":{"name":"list_dir"}"#,
                other => panic!("add a sample for {other}"),
            };
            format!(r#"{{"op":"{op}"{fields}}}"#)
        };
        for op in OPS {
            let a: Action =
                serde_json::from_str(&sample(op)).unwrap_or_else(|e| panic!("{op}: {e}"));
            assert_eq!(a.op_name(), op);
            assert_eq!(serde_json::to_value(&a).unwrap()["op"], op);
        }
    }
}

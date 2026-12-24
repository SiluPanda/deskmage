//! The tools a live voice model acts through, and what their results
//! carry back.
//!
//! * `act` runs a micro-batch of actions while the model keeps talking
//!   (non-blocking). Its result says how the batch ended and what each
//!   step did, with a fresh accessibility snapshot of the screen. A
//!   masked screenshot goes along as an attachment.
//! * `observe` returns the snapshot and the screenshot without acting.
//!
//! The arguments are checked here as data: an `act` whose actions do not
//! parse is answered with the reason and never runs. Whether a valid
//! action may run is the engine's firewall's call, as for every tier.

use deskmage_core::action::{Action, OPS};
use deskmage_core::runner::BatchResult;
use deskmage_core::snapshot::Snapshot;
use serde_json::{Value, json};

use crate::live::ToolSpec;
use crate::stream::parse_plan;

pub const ACT: &str = "act";
pub const OBSERVE: &str = "observe";

/// The tools a voice session declares.
pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: ACT.into(),
            description: "Run a short micro-batch of actions on the computer, one by one, while \
                          you keep talking. Returns how it ended, each step's outcome, a fresh \
                          accessibility snapshot and a screenshot."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "actions": {
                        "type": "array",
                        "description": "The actions, in order, each as described in your instructions.",
                        "items": action_schema(),
                    },
                },
                "required": ["actions"],
            }),
            non_blocking: true,
        },
        ToolSpec {
            name: OBSERVE.into(),
            description: "Look at the screen without acting: a fresh accessibility snapshot and a \
                          screenshot."
                .into(),
            parameters: json!({ "type": "object", "properties": {} }),
            non_blocking: false,
        },
    ]
}

fn target_schema() -> Value {
    json!({
        "type": "object",
        "description": "Which element: a `ref` from the latest snapshot, or a `label` (with `role`), or a `vla_hint` for one with no name, or a `point` as a last resort.",
        "properties": {
            "ref": { "type": "string", "description": "s<snapshot>:<index>" },
            "label": { "type": "string" },
            "role": { "type": "string" },
            "vla_hint": {
                "type": "string",
                "description": "What a target with no name looks like (an icon, a spot on a canvas): \"the gear icon at the top right\". Quote any text on it, and add a point.",
            },
            "point": {
                "type": "object",
                "properties": {
                    "norm": {
                        "type": "object",
                        "description": "0 to 1000 on each axis of the main display.",
                        "properties": {
                            "x": { "type": "integer" },
                            "y": { "type": "integer" },
                        },
                        "required": ["x", "y"],
                    },
                },
            },
        },
    })
}

fn condition_schema() -> Value {
    let query = json!({
        "type": "object",
        "properties": {
            "label": { "type": "string" },
            "role": { "type": "string" },
            "exact": { "type": "boolean" },
        },
    });
    json!({
        "type": "object",
        "description": "Exactly one condition.",
        "properties": {
            "ax_changed": { "type": "boolean" },
            "frame_diff_pct": { "type": "number" },
            "ui_settled": { "type": "boolean" },
            "element_exists": query,
            "element_gone": query,
            "value_equals": {
                "type": "object",
                "properties": { "target": target_schema(), "value": { "type": "string" } },
                "required": ["target", "value"],
            },
            "focused": target_schema(),
            "title_contains": { "type": "string" },
            "url_contains": { "type": "string" },
        },
    })
}

/// Every field any shadow tool call has, each optional except `name`: the
/// instructions show which tool takes which.
fn tool_schema() -> Value {
    let s = json!({ "type": "string" });
    let b = json!({ "type": "boolean" });
    let n = json!({ "type": "integer" });
    json!({
        "type": "object",
        "description": "For op `tool`: one call to a workspace tool; paths are relative to the workspace folder.",
        "properties": {
            "name": { "type": "string", "enum": deskmage_core::shadow::TOOLS },
            "path": s, "from": s, "to": s,
            "max_bytes": n,
            "glob": s, "recursive": b,
            "pattern": s, "regex": b,
            "text": s, "overwrite": b,
            "find": s, "replace": s,
            "select": { "type": "array", "items": s },
            "filter": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "column": s,
                        "op": { "type": "string", "enum": [
                            "eq", "ne", "lt", "le", "gt", "ge", "contains",
                            "starts_with", "ends_with", "empty", "not_empty"
                        ] },
                        "value": s,
                    },
                    "required": ["column", "op"],
                },
            },
            "sort": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": { "column": s, "desc": b },
                    "required": ["column"],
                },
            },
            "dedupe": b, "limit": n, "output": s,
            "pointer": s,
            "command": s, "network": b, "timeout_ms": n,
        },
        "required": ["name"],
    })
}

/// Every field any action has, each optional except `op`: the
/// instructions say which op takes which.
fn action_schema() -> Value {
    let conditions = json!({ "type": "array", "items": condition_schema() });
    json!({
        "type": "object",
        "properties": {
            "op": { "type": "string", "enum": OPS },
            "target": target_schema(),
            "from": target_schema(),
            "to": target_schema(),
            "button": { "type": "string", "enum": ["left", "right", "middle"] },
            "count": { "type": "integer" },
            "modifiers": { "type": "array", "items": { "type": "string" } },
            "value": { "type": "string" },
            "text": { "type": "string" },
            "clear_first": { "type": "boolean" },
            "combo": { "type": "string" },
            "dx": { "type": "integer" },
            "dy": { "type": "integer" },
            "duration_ms": { "type": "integer" },
            "any": conditions,
            "all": conditions,
            "timeout_ms": { "type": "integer" },
            "url": { "type": "string" },
            "name": { "type": "string" },
            "muted": { "type": "boolean" },
            "label": { "type": "string" },
            "tool": tool_schema(),
        },
        "required": ["op"],
    })
}

/// The actions of an `act` call, or why they cannot run. A model that
/// sends the list as a string (one action per line, or a JSON array) is
/// understood too.
pub fn parse_act(args: &Value) -> Result<Vec<Action>, String> {
    let actions = match args.get("actions") {
        None | Some(Value::Null) => return Err("`actions` is missing".into()),
        Some(Value::String(plan)) => {
            parse_plan(plan).map_err(|e| format!("`actions` is not a list of actions: {e:?}"))?
        }
        Some(Value::Array(list)) => list
            .iter()
            .enumerate()
            .map(|(i, a)| {
                serde_json::from_value::<Action>(a.clone()).map_err(|e| format!("action {i}: {e}"))
            })
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err("`actions` must be a list".into()),
    };
    if actions.is_empty() {
        return Err("`actions` is empty".into());
    }
    Ok(actions)
}

/// What the model gets back for a batch: how it ended, each step, and the
/// screen after it.
pub fn batch_response(
    result: &BatchResult,
    screen: Option<&Snapshot>,
    note: Option<&str>,
) -> Value {
    let mut v = serde_json::to_value(result).unwrap_or_else(|_| json!({}));
    if let Some(o) = v.as_object_mut() {
        // The model gets the screen below instead of the snapshot objects.
        for k in ["id", "observation", "delta"] {
            o.remove(k);
        }
        for step in o
            .get_mut("steps")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            if let Some(s) = step.as_object_mut() {
                s.remove("elapsed_us");
            }
        }
    }
    add_screen(&mut v, screen);
    if let Some(n) = note {
        v["note"] = json!(n);
    }
    v
}

/// The answer to `observe`.
pub fn observe_response(screen: Option<&Snapshot>, error: Option<&str>) -> Value {
    let mut v = match error {
        Some(e) => json!({ "status": "failed", "reason": e }),
        None => json!({ "status": "completed" }),
    };
    add_screen(&mut v, screen);
    v
}

/// The answer to a call that was not run.
pub fn rejected(reason: &str) -> Value {
    json!({ "status": "rejected", "reason": reason })
}

fn add_screen(v: &mut Value, screen: Option<&Snapshot>) {
    if let Some(s) = screen {
        v["snapshot"] = json!(s.generation);
        v["screen"] = json!(s.to_compact_text());
    }
}

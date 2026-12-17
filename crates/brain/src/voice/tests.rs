use std::collections::BTreeSet;

use opendive_core::action::{Action, OPS, Target};
use opendive_core::runner::{BatchResult, BatchStatus, StepOutcome, StepReport};
use opendive_core::sovereignty::AbortCause;
use serde_json::{Value, json};

use super::tools::{self, ACT, OBSERVE};
use super::{Utterance, pause_for, scheduling};
use crate::instant::{Grammar, KeyStyle, Tier0};
use crate::live::Scheduling;
use crate::planner::prompt::EXAMPLES;
use opendive_core::endpoint::Pause;

/// Every key path in `v` (`target.point.norm.x`), arrays looked through.
fn key_paths(v: &Value, prefix: &str, out: &mut BTreeSet<String>) {
    match v {
        Value::Object(o) => {
            for (k, v) in o {
                let path = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                out.insert(path.clone());
                key_paths(v, &path, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|v| key_paths(v, prefix, out)),
        _ => {}
    }
}

/// Every property path a JSON Schema declares, arrays looked through.
fn schema_paths(s: &Value, prefix: &str, out: &mut BTreeSet<String>) {
    if let Some(items) = s.get("items") {
        schema_paths(items, prefix, out);
    }
    for (k, v) in s["properties"].as_object().into_iter().flatten() {
        let path = if prefix.is_empty() {
            k.clone()
        } else {
            format!("{prefix}.{k}")
        };
        out.insert(path.clone());
        schema_paths(v, &path, out);
    }
}

#[test]
fn the_act_schema_declares_every_field_the_instructions_show() {
    let specs = tools::specs();
    let names: Vec<&str> = specs.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, [ACT, OBSERVE]);
    let item = &specs[0].parameters["properties"]["actions"]["items"];
    assert_eq!(item["properties"]["op"]["enum"], json!(OPS));
    let mut declared = BTreeSet::new();
    schema_paths(item, "", &mut declared);
    let mut shown = BTreeSet::new();
    for line in EXAMPLES.lines() {
        key_paths(&serde_json::from_str(line).unwrap(), "", &mut shown);
    }
    // Every tool's example in the instructions, as a `tool` field.
    let instructions = crate::planner::prompt::system_prompt(None);
    let tools = instructions.split("# Tools").nth(1).unwrap();
    let tools = tools.split("\n# ").next().unwrap();
    for call in tools.split('`').skip(1).step_by(2) {
        if call.starts_with("{\"name\"") {
            let v: Value = serde_json::from_str(call).unwrap();
            key_paths(&json!({ "tool": v }), "", &mut shown);
        }
    }
    let missing: Vec<&String> = shown.difference(&declared).collect();
    assert!(missing.is_empty(), "undeclared: {missing:?}");
    let filter_ops =
        &item["properties"]["tool"]["properties"]["filter"]["items"]["properties"]["op"]["enum"];
    for op in filter_ops.as_array().unwrap() {
        let f: opendive_core::shadow::table::FilterOp = serde_json::from_value(op.clone()).unwrap();
        assert_eq!(serde_json::to_value(f).unwrap(), *op);
    }
    assert_eq!(filter_ops.as_array().unwrap().len(), 11, "every filter op");
    // And everything the schema declares is a real field: an action made
    // of all of them per op parses (checked by op in the planner tests);
    // here, the conditions' and targets' names.
    for c in [
        "any.ax_changed",
        "any.element_exists.label",
        "any.value_equals.target.ref",
        "all.focused.label",
        "target.point.norm.y",
        "from.ref",
        "to.label",
    ] {
        assert!(declared.contains(c), "{c}");
    }
}

#[test]
fn act_arguments_parse_as_a_list_or_a_plan_and_name_what_is_wrong() {
    let press = json!({ "op": "press", "target": { "label": "Send" } });
    let want = vec![Action::Press {
        target: Target::label("Send"),
    }];
    assert_eq!(
        tools::parse_act(&json!({ "actions": [press] })),
        Ok(want.clone())
    );
    // A model that stringifies the list.
    let plan = format!("{press}\n");
    assert_eq!(tools::parse_act(&json!({ "actions": plan })), Ok(want));
    let err = |args: Value| tools::parse_act(&args).unwrap_err();
    assert_eq!(err(json!({})), "`actions` is missing");
    assert_eq!(err(json!({ "actions": [] })), "`actions` is empty");
    assert_eq!(err(json!({ "actions": 3 })), "`actions` must be a list");
    let bad = err(json!({ "actions": [press, { "op": "press", "target": {}, "x": 1 }] }));
    assert!(bad.starts_with("action 1: "), "{bad}");
}

fn result(status: BatchStatus) -> BatchResult {
    BatchResult {
        id: "voice-1".into(),
        status,
        steps: vec![StepReport {
            index: 0,
            op: "press",
            tier: None,
            reason: String::new(),
            outcome: StepOutcome::Done,
            elapsed_us: 1234,
            detail: None,
            aim: None,
            output: None,
            risk: None,
            acted_on: None,
            dropped_on: None,
        }],
        generation: 3,
        delta: None,
        observation: None,
    }
}

#[test]
fn a_batch_answer_is_its_outcome_and_steps_without_the_bulk() {
    let v = tools::batch_response(&result(BatchStatus::Completed), None, Some("a note"));
    assert_eq!(
        v,
        json!({
            "status": "completed",
            "steps": [{ "index": 0, "op": "press", "outcome": "done" }],
            "generation": 3,
            "note": "a note",
        })
    );
    let v = tools::batch_response(
        &result(BatchStatus::Aborted {
            cause: AbortCause::BargeIn,
        }),
        None,
        None,
    );
    assert_eq!(
        (&v["status"], &v["cause"]),
        (&json!("aborted"), &json!("barge_in"))
    );
    assert_eq!(
        tools::observe_response(None, Some("no screen")),
        json!({ "status": "failed", "reason": "no screen" })
    );
}

#[test]
fn what_the_user_stopped_goes_in_without_a_reply() {
    let aborted = |cause| BatchStatus::Aborted { cause };
    for (status, stopped, want) in [
        (BatchStatus::Completed, None, Scheduling::WhenIdle),
        (
            BatchStatus::Failed {
                step: 0,
                error: opendive_core::runner::StepError::Disabled,
            },
            None,
            Scheduling::WhenIdle,
        ),
        (
            aborted(AbortCause::BargeIn),
            Some(AbortCause::BargeIn),
            Scheduling::Silent,
        ),
        // It finished just before the user spoke: still theirs to steer.
        (
            BatchStatus::Completed,
            Some(AbortCause::BargeIn),
            Scheduling::Silent,
        ),
        (aborted(AbortCause::DoubleEscape), None, Scheduling::Silent),
        (
            aborted(AbortCause::UserTookControl),
            None,
            Scheduling::Silent,
        ),
        (
            aborted(AbortCause::ClientRequest),
            None,
            Scheduling::WhenIdle,
        ),
    ] {
        assert_eq!(scheduling(&status, stopped), want, "{status:?} {stopped:?}");
    }
}

#[test]
fn an_utterance_is_its_settled_text_and_the_current_guess() {
    let mut u = Utterance::default();
    assert_eq!(u.text(), "");
    u.settled.push_str(" scroll");
    u.settled.push_str(" down ");
    u.guess = " a  lot".into();
    assert_eq!(u.text(), "scroll down a lot");
}

#[test]
fn an_unfinished_sentence_or_the_start_of_a_command_waits_longer() {
    let mut t = Tier0::new(Grammar::new(KeyStyle::Mac));
    for said in [
        "search for",
        "scroll down and",
        "scroll",
        "go to",
        "type",
        "open",
    ] {
        assert_eq!(pause_for(&t, said), Pause::Hold, "{said:?}");
    }
    // A whole command gets the usual pause, never a shorter one: "search"
    // is a whole command, and how "search for trip ideas" begins.
    for said in [
        "",
        "search",
        "scroll down",
        "new tab",
        "type hello",
        "what is on my screen",
        "do it again",
    ] {
        assert_eq!(pause_for(&t, said), Pause::Normal, "{said:?}");
    }
    t.remember(&[Action::Scroll {
        target: None,
        dx: 0,
        dy: 300,
    }]);
    assert_eq!(pause_for(&t, "do it again"), Pause::Normal);
}

//! `opendive check`: validate a batch or a streamed plan without running it.
//!
//! The input is either a batch object (`{"mode": …, "actions": […]}`) or
//! planner output in any layout the streaming parser accepts (NDJSON, a
//! JSON array, fenced, with prose). Both are validated exactly as the
//! daemon would validate them.

use opendive_brain::stream::{PlanEvent, PlanParser};
use opendive_core::action::{Batch, ExecMode};
use serde_json::Value;

use crate::mode_name;

#[derive(Debug, PartialEq)]
pub struct Checked {
    pub batch: Batch,
    /// Prose lines around a streamed plan.
    pub notes: Vec<String>,
}

pub fn check(text: &str, mode: Option<ExecMode>) -> Result<Checked, String> {
    let is_batch = matches!(serde_json::from_str::<Value>(text), Ok(Value::Object(m)) if m.contains_key("actions"));
    let (mut batch, notes) = if is_batch {
        (
            serde_json::from_str::<Batch>(text).map_err(|e| format!("invalid batch: {e}"))?,
            Vec::new(),
        )
    } else {
        let mut parser = PlanParser::new();
        let mut actions = Vec::new();
        let mut notes = Vec::new();
        let mut sink = |e: PlanEvent| match e {
            PlanEvent::Action { action, .. } => actions.push(action),
            PlanEvent::Note(n) => notes.push(n),
        };
        parser
            .push(text, &mut sink)
            .and_then(|()| parser.finish(&mut sink))
            .map_err(|e| format!("invalid plan: {e}"))?;
        (
            Batch {
                id: None,
                mode: ExecMode::default(),
                actions,
            },
            notes,
        )
    };
    if let Some(m) = mode {
        batch.mode = m;
    }
    batch
        .validate()
        .map_err(|e| format!("invalid batch: {e}"))?;
    Ok(Checked { batch, notes })
}

pub fn render(c: &Checked) -> String {
    let mut out = String::new();
    for n in &c.notes {
        out.push_str(&format!("  note: {n}\n"));
    }
    for (i, a) in c.batch.actions.iter().enumerate() {
        let json = serde_json::to_string(a).expect("actions serialize");
        out.push_str(&format!("{i:>4}  {:<15} {json}\n", a.op_name()));
    }
    out.push_str(&format!(
        "ok: {} action(s), {} mode\n",
        c.batch.actions.len(),
        mode_name(c.batch.mode)
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAN_MD_BATCH: &str = r#"[
  {"op": "focus_or_click", "target": {"ax": "s12:4", "label": "Search", "vla_hint": "top search bar"}},
  {"op": "type", "text": "Q4 revenue deck", "clear_first": true},
  {"op": "key", "combo": "Return"},
  {"op": "wait_for", "any": [{"ax_changed": true}, {"frame_diff_pct": 1.5}], "timeout_ms": 1500}
]"#;

    #[test]
    fn plans_and_batches_are_validated_like_the_daemon_does() {
        let c = check(PLAN_MD_BATCH, None).unwrap();
        assert_eq!(c.batch.actions.len(), 4);
        assert_eq!(c.batch.mode, ExecMode::Background);
        assert!(render(&c).ends_with("ok: 4 action(s), background mode\n"));

        let b = check(
            r#"{"mode":"drive","actions":[{"op":"key","combo":"cmd+n"}]}"#,
            None,
        )
        .unwrap();
        assert_eq!(b.batch.mode, ExecMode::Drive);
        assert_eq!(
            check(r#"{"actions":[{"op":"observe"}]}"#, Some(ExecMode::DryRun))
                .unwrap()
                .batch
                .mode,
            ExecMode::DryRun
        );

        let fenced = check("Plan:\n```json\n{\"op\":\"observe\"}\n```\n", None).unwrap();
        assert_eq!(fenced.notes, ["Plan:"]);
    }

    #[test]
    fn errors_say_where_and_why() {
        let e = check("{\"op\":\"observe\"}\n{\"op\":\"format_disk\"}\n", None).unwrap_err();
        assert!(e.starts_with("invalid plan: line 2: action 1"), "{e}");
        let e = check(r#"{"actions":[{"op":"observe","x":1}]}"#, None).unwrap_err();
        assert!(e.starts_with("invalid batch:"), "{e}");
        let e = check(PLAN_MD_BATCH, Some(ExecMode::Guide)).unwrap_err();
        assert!(e.contains("guide mode forbids"), "{e}");
        assert_eq!(
            check("", None).unwrap_err(),
            "invalid batch: batch is empty"
        );
    }
}

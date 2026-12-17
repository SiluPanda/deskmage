use std::sync::Arc;

use serde_json::{Value, json};

use super::*;
use crate::planner::compat::{CompatConfig, CompatPlanner};
use crate::planner::mock::MockHttp;

fn sse(v: &Value) -> String {
    format!("data: {v}\n\n")
}

fn policy() -> EscalationPolicy {
    EscalationPolicy::default()
}

#[test]
fn a_target_that_fails_twice_in_a_row_calls_for_advice() {
    let mut e = Escalation::new(policy());
    let fail = |t| Signal::Failed {
        target: t,
        error: "no element matches",
    };
    assert_eq!(e.observe(fail("Export")), Escalate::No);
    // Another target does not add to it.
    assert_eq!(e.observe(fail("Share")), Escalate::No);
    assert_eq!(
        e.observe(fail("export ")),
        Escalate::Ask(Stuck::RepeatedFailure {
            target: "export ".into(),
            count: 2
        })
    );
    assert_eq!(e.calls(), 1);
    // The count starts again after advice.
    assert_eq!(e.observe(fail("Export")), Escalate::No);
    // Share failed again, with no progress since: other targets failing
    // in between is not progress.
    assert_eq!(
        e.observe(fail("Share")),
        Escalate::Ask(Stuck::RepeatedFailure {
            target: "Share".into(),
            count: 2
        })
    );
    assert_eq!(e.calls(), 2);
    assert_eq!(e.notes().len(), 5);
    assert_eq!(e.notes()[0], "Export: no element matches");
}

#[test]
fn progress_resets_what_counts_toward_being_stuck() {
    let mut e = Escalation::new(policy());
    let fail = Signal::Failed {
        target: "Export",
        error: "disabled",
    };
    assert_eq!(e.observe(fail), Escalate::No);
    assert_eq!(e.observe(Signal::Progress), Escalate::No);
    assert_eq!(e.observe(fail), Escalate::No, "not twice in a row");
    assert_eq!(e.observe(Signal::NoChange), Escalate::No);
    assert_eq!(e.observe(Signal::Progress), Escalate::No);
    assert_eq!(e.observe(Signal::NoChange), Escalate::No);
    assert_eq!(
        e.observe(Signal::NoChange),
        Escalate::Ask(Stuck::NoChange { count: 2 })
    );
    // An unconfirmed "done" calls for advice at once.
    assert_eq!(
        e.observe(Signal::DoneNotCorroborated),
        Escalate::Ask(Stuck::DoneNotCorroborated)
    );
    assert_eq!(e.calls(), 2);
}

#[test]
fn the_budget_is_strict_in_calls_and_tokens() {
    let mut e = Escalation::new(policy());
    assert!(matches!(
        e.observe(Signal::DoneNotCorroborated),
        Escalate::Ask(_)
    ));
    assert!(matches!(
        e.observe(Signal::DoneNotCorroborated),
        Escalate::Ask(_)
    ));
    // Two calls is the default budget: stuck again, and nobody to ask.
    assert_eq!(
        e.observe(Signal::DoneNotCorroborated),
        Escalate::BudgetSpent(Stuck::DoneNotCorroborated)
    );
    assert_eq!(e.calls(), 2);
    // Tokens: one big answer spends the task's budget.
    let mut e = Escalation::new(EscalationPolicy {
        max_calls: 10,
        max_task_tokens: 5_000,
        ..policy()
    });
    assert!(matches!(
        e.observe(Signal::DoneNotCorroborated),
        Escalate::Ask(_)
    ));
    e.spent(&Usage {
        input_tokens: 4_000,
        output_tokens: 1_200,
        cached_tokens: 0,
        total_tokens: 0,
    });
    assert_eq!(e.tokens(), 5_200);
    assert!(matches!(
        e.observe(Signal::DoneNotCorroborated),
        Escalate::BudgetSpent(_)
    ));
}

#[test]
fn the_advisor_is_told_the_goal_the_failures_and_the_screen() {
    let stuck = Stuck::RepeatedFailure {
        target: "“Export”".into(),
        count: 2,
    };
    let attempts = vec![
        "Click button “Export” in Keynote: disabled".to_string(),
        "Press cmd+e in Keynote: no change".to_string(),
    ];
    let p = advice_prompt(&AdviceRequest {
        goal: "Export the deck as a PDF",
        stuck: &stuck,
        attempts: &attempts,
        screen: "window “Deck” · toolbar: Play, Share",
    });
    assert_eq!(
        p,
        "Goal: Export the deck as a PDF\n\nWhy it is stuck: acting on “Export” failed 2 times \
         in a row.\n\nWhat it tried, oldest first:\n- Click button “Export” in Keynote: \
         disabled\n- Press cmd+e in Keynote: no change\n\nThe screen now:\nwindow “Deck” · \
         toolbar: Play, Share\n"
    );
}

#[tokio::test]
async fn advice_comes_from_one_capped_planner_call() {
    let mut server = MockHttp::start().await;
    let planner =
        CompatPlanner::new(CompatConfig::new(server.url("/v1"), "frontier-model", None)).unwrap();
    let advisor = Advisor::new(Arc::new(planner), &policy());
    assert_eq!(advisor.model(), "frontier-model");
    let stuck = Stuck::NoChange { count: 2 };
    let ask = tokio::spawn(async move {
        advisor
            .advise(&AdviceRequest {
                goal: "Export the deck as a PDF",
                stuck: &stuck,
                attempts: &[],
                screen: "",
            })
            .await
    });
    let req = server.request().await;
    let b = &req.body;
    assert_eq!(b["max_tokens"], 800, "the policy caps one piece of advice");
    assert_eq!(b["messages"][0]["content"], ADVISOR_SYSTEM);
    assert!(
        b["messages"][1]["content"]
            .as_str()
            .unwrap()
            .contains("its last 2 batches changed nothing"),
        "{b}"
    );
    let mut s = req.stream(200, "text/event-stream").await;
    s.send(&sse(&json!({ "model": "frontier-model-2026", "choices": [{
        "index": 0, "delta": { "content": "Use File > Export To > PDF" }, "finish_reason": null
    }] })))
    .await;
    s.send(&sse(&json!({ "choices": [{
        "index": 0, "delta": { "content": " in the menu bar." }, "finish_reason": "stop"
    }] })))
    .await;
    s.send(&sse(&json!({ "choices": [], "usage": {
        "prompt_tokens": 900, "completion_tokens": 60, "total_tokens": 960
    } })))
    .await;
    s.send("data: [DONE]\n\n").await;
    s.end().await;
    let advice = ask.await.unwrap().unwrap();
    assert_eq!(advice.text, "Use File > Export To > PDF in the menu bar.");
    assert_eq!(advice.model, "frontier-model-2026");
    assert_eq!(advice.usage.total_tokens, 960);
    let mut e = Escalation::new(policy());
    e.spent(&advice.usage);
    assert_eq!(e.tokens(), 960);
}

#[tokio::test]
async fn an_advisor_that_says_nothing_or_fails_is_an_error() {
    let mut server = MockHttp::start().await;
    let planner =
        CompatPlanner::new(CompatConfig::new(server.url("/v1"), "frontier-model", None)).unwrap();
    let advisor = Arc::new(Advisor::new(Arc::new(planner), &policy()));
    let ask = |a: Arc<Advisor>| {
        tokio::spawn(async move {
            a.advise(&AdviceRequest {
                goal: "g",
                stuck: &Stuck::DoneNotCorroborated,
                attempts: &[],
                screen: "",
            })
            .await
        })
    };
    let pending = ask(advisor.clone());
    let mut s = server
        .request()
        .await
        .stream(200, "text/event-stream")
        .await;
    s.send(&sse(&json!({ "choices": [{
        "index": 0, "delta": { "content": "  " }, "finish_reason": "stop"
    }] })))
    .await;
    s.send("data: [DONE]\n\n").await;
    s.end().await;
    let e = pending.await.unwrap().unwrap_err();
    assert_eq!(e, PlannerError::Protocol("the advisor said nothing".into()));
    let pending = ask(advisor);
    server
        .request()
        .await
        .respond(
            429,
            &[],
            "application/json",
            r#"{"error":{"message":"rate limited"}}"#,
        )
        .await;
    let e = pending.await.unwrap().unwrap_err();
    assert!(matches!(e, PlannerError::Status { status: 429, .. }), "{e}");
}

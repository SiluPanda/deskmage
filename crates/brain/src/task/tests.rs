//! The task loop's pieces that need no engine. The loop itself runs on
//! the simulated desktop in `crates/bench/tests/task.rs`.

use deskmage_core::playbook::{FORMAT, Param, PlayStep, Stats};
use deskmage_core::runner::StepError;
use deskmage_core::token::ElementToken;

use super::*;
use crate::stream::parse_plan;

#[test]
fn a_reply_in_words_is_a_question_or_a_done() {
    assert_eq!(
        classify("Done: the Q4 deck is open"),
        Some(Said::Done("the Q4 deck is open".into()))
    );
    assert_eq!(
        classify("question: which of the two accounts?"),
        Some(Said::Question("which of the two accounts?".into()))
    );
    // Without the prefixes: a question mark asks.
    assert_eq!(
        classify("Which calendar should it go in?"),
        Some(Said::Question("Which calendar should it go in?".into()))
    );
    assert_eq!(classify("All set."), Some(Said::Done("All set.".into())));
    // The last line of prose counts; actions and fences do not.
    let text = "Checking first.\n```json\n{\"op\": \"observe\"}\n```\nDone: it is there\n";
    assert_eq!(classify(text), Some(Said::Done("it is there".into())));
    // No words at all is neither.
    for nothing in [
        "",
        "  \n",
        "[]\n",
        "[\n]\n",
        "```json\n```\n",
        "```\n[]\n```",
    ] {
        assert_eq!(classify(nothing), None, "{nothing:?}");
    }
}

#[test]
fn a_plan_can_claim_the_task_with_its_last_line() {
    let plan = "Sending it.\n{\"op\": \"press\", \"target\": {\"label\": \"Send\"}}\nDone: sent";
    assert_eq!(claims_done(plan).as_deref(), Some("sent"));
    assert_eq!(
        claims_done("{\"op\": \"key\", \"combo\": \"Return\"}\nSearching."),
        None
    );
    // "Done" inside a line is not a claim.
    assert_eq!(claims_done("Not done: one more step"), None);
}

#[test]
fn an_answer_goes_with_the_request_and_the_question() {
    assert_eq!(
        with_answer(
            "tell Sam\n I'm late",
            "Which Sam:\n- Lee\n- Ortiz?",
            " Lee "
        ),
        "tell Sam I'm late (You asked: \"Which Sam: - Lee - Ortiz?\" My answer: Lee)"
    );
    assert!(is_verdict("Done: it is open") && is_verdict(" question: which one?"));
    assert!(!is_verdict("Done with the first step") && !is_verdict("Opening it."));
}

fn snapshot(text: &str) -> Snapshot {
    use deskmage_core::snapshot::{AppContext, ElementSource};
    Snapshot {
        generation: 7,
        apps: vec![(
            ElementSource::Ax,
            AppContext {
                name: "Notes".into(),
                window_title: Some(text.into()),
                ..AppContext::default()
            },
        )],
        elements: Vec::new(),
    }
}

#[test]
fn the_done_question_shows_the_goal_the_claim_and_the_screen() {
    let q = done_question("find my Q4 note", "it is open", &snapshot("Q4 numbers"));
    assert_eq!(q.kind, QuestionKind::Done);
    q.validate().unwrap();
    assert_eq!(q.choices[0].id, DONE);
    assert!(
        q.context.starts_with("Goal: find my Q4 note\n"),
        "{}",
        q.context
    );
    assert!(q.context.contains("The agent says: it is open"));
    assert!(q.context.contains("Q4 numbers"), "{}", q.context);
    // A huge screen is cut, not sent whole.
    let long = "x".repeat(10_000);
    let q = done_question("g", "", &snapshot(&long));
    assert!(q.context.chars().count() < 3200, "{}", q.context.len());
    assert!(!q.context.contains("The agent says"));
}

fn playbook() -> Playbook {
    Playbook {
        format: FORMAT,
        name: "log-in".into(),
        goal: "log in as {user}".into(),
        triggers: vec!["log in as {user}".into()],
        params: vec![
            Param {
                name: "user".into(),
                about: "User".into(),
                secret: false,
                example: Some("sam".into()),
            },
            Param {
                name: "password".into(),
                about: "Password".into(),
                secret: true,
                example: None,
            },
        ],
        starts_in: None,
        mode: ExecMode::Background,
        steps: vec![
            PlayStep::new(Action::Type {
                text: "{user}".into(),
                clear_first: false,
                target: None,
            }),
            PlayStep::new(Action::Type {
                text: "{password}".into(),
                clear_first: false,
                target: None,
            }),
            PlayStep::new(Action::Press {
                target: Target {
                    label: Some("Sign in".into()),
                    ..Target::default()
                },
            }),
        ],
        version: 3,
        stats: Stats::default(),
    }
}

#[test]
fn the_planner_hears_how_far_a_playbook_got_but_never_its_secrets() {
    let mut args = Args::new();
    args.insert("user".into(), "ana".into());
    args.insert("password".into(), "hunter22".into());
    let h = Heal {
        base: playbook(),
        drift: Drift {
            step: 2,
            check: false,
            error: StepError::NotFound("Sign in".into()),
            what: "press “Sign in”".into(),
            observation: None,
        },
    };
    let brief = heal_brief(&h, &args);
    assert!(brief.contains("It did its first 2 steps:\n1. type {user}\n2. type {password}\n"));
    assert!(brief.contains("{user} = “ana”"), "{brief}");
    assert!(!brief.contains("hunter22"), "{brief}");
    assert!(
        brief.contains("It stopped at step 3 (press “Sign in”)"),
        "{brief}"
    );

    // A check that failed after a step that ran.
    let h = Heal {
        drift: Drift {
            step: 0,
            check: true,
            ..h.drift
        },
        ..h
    };
    let brief = heal_brief(&h, &args);
    assert!(
        brief.contains("It did its first 1 steps:\n1. type {user}\n"),
        "{brief}"
    );
    assert!(brief.contains("After step 1 (press “Sign in”), what it waits for"));
}

#[test]
fn the_advisor_never_reads_what_was_typed() {
    let typed = Action::Type {
        text: "hunter22".into(),
        clear_first: true,
        target: None,
    };
    let line = attempt_line(2, &typed, Some("done".into()));
    assert_eq!(line, "turn 2: type 8 characters: done");
    let set = Action::SetValue {
        target: Target {
            label: Some("Password".into()),
            ..Target::default()
        },
        value: "hunter22".into(),
    };
    let line = attempt_line(1, &set, None);
    assert_eq!(line, "turn 1: set “Password” to 8 characters: not reached");
    let press = Action::Press {
        target: Target {
            vla_hint: Some("the gear icon".into()),
            ..Target::default()
        },
    };
    assert_eq!(
        attempt_line(3, &press, Some(outcome_text(&StepOutcome::Denied))),
        "turn 3: press “the gear icon”: declined by the user"
    );
}

#[test]
fn a_step_on_a_nameless_element_looks_the_same_every_turn() {
    // Each turn has a new snapshot.
    let set = |generation| Action::SetValue {
        target: Target::token(ElementToken::new(generation, 100)),
        value: "7:30".into(),
    };
    let line = attempt_line(0, &set(3), None);
    assert_eq!(line, attempt_line(0, &set(4), None));
    assert!(line.contains("“element 100”"), "{line}");
}

#[test]
fn a_cut_off_reply_keeps_exactly_what_was_taken() {
    let actions =
        parse_plan("{\"op\": \"key\", \"combo\": \"cmd+f\"}\n{\"op\": \"type\", \"text\": \"Q4\"}")
            .unwrap();
    let r = taken_reply(&["Searching.".into()], &actions);
    assert!(r.text.starts_with("Searching.\n"));
    assert_eq!(parse_plan(&r.text).unwrap(), actions);
    assert!(r.native.is_none());
}

#[test]
fn only_screen_actions_are_expected_to_change_it() {
    let tool: Action =
        serde_json::from_str(r#"{"op": "tool", "tool": {"name": "read_file", "path": "a.txt"}}"#)
            .unwrap();
    let wait: Action = serde_json::from_str(
        r#"{"op": "wait_for", "any": [{"ax_changed": true}], "timeout_ms": 500}"#,
    )
    .unwrap();
    assert!(!changes_screen(&[tool.clone(), wait.clone()]));
    let key: Action = serde_json::from_str(r#"{"op": "key", "combo": "Return"}"#).unwrap();
    assert!(changes_screen(&[tool, key, wait]));
}

#[tokio::test]
async fn a_stop_keeps_its_first_cause_and_wakes_the_waiter() {
    let stop = TaskStop::new();
    let mut rx = stop.tx.subscribe();
    let waiter = tokio::spawn(async move { TaskStop::stopped(&mut rx).await });
    stop.stop(AbortCause::ClientRequest);
    stop.stop(AbortCause::Shutdown);
    waiter.await.unwrap();
    assert_eq!(stop.cause(), Some(AbortCause::ClientRequest));
    assert!(stop.batch_cancel().is_cancelled());
    // One that starts waiting after the stop returns at once.
    let mut late = stop.tx.subscribe();
    TaskStop::stopped(&mut late).await;
}

//! Playbooks against the simulated desktop: a task recorded from batches
//! that ran, replayed with new values and no model; the firewall on every
//! replayed step; drift handed back with a fresh look at the screen.
//! Time is tokio's paused clock: the modeled latencies are deterministic.

use std::sync::Arc;

use deskmage_bench::rig::Rig;
use deskmage_bench::sim::{SimConfig, SimLog, TERM_PID};
use deskmage_core::action::{Action, Batch, Condition, ElementQuerySpec, ExecMode, Target};
use deskmage_core::firewall::RiskTier;
use deskmage_core::gate::{ConfirmationGate, DenyAllGate, Scripted, ScriptedGate};
use deskmage_core::playbook::{Args, Playbook, Recorder, ReplayError, ReplayOutcome, replay};
use deskmage_core::runner::{BatchCancel, EngineConfig, StepError};
use tokio::time::Instant;

fn rig(gate: Arc<dyn ConfirmationGate>) -> Rig {
    let mut r = Rig::new(SimConfig::default(), EngineConfig::default(), gate);
    r.start_frames();
    r
}

/// Run `actions` as one batch, and record it with the screen around it.
async fn record(r: &Rig, rec: &mut Recorder, actions: Vec<Action>) {
    let before = r.engine.observe().await.unwrap();
    record_after(r, rec, before, actions).await;
}

/// As [`record`], for a batch planned on the observation `before`.
async fn record_after(
    r: &Rig,
    rec: &mut Recorder,
    before: Arc<deskmage_core::snapshot::Snapshot>,
    actions: Vec<Action>,
) {
    let b = Batch {
        id: None,
        mode: ExecMode::Background,
        actions,
    };
    let res = r.engine.run_batch(b.clone(), None, None).await;
    assert!(res.is_completed(), "{:?}", res.status);
    let after = r.engine.observe().await.unwrap();
    rec.batch(&b, &res, Some(before), Some(after));
}

fn press(label: &str, role: &str) -> Action {
    Action::Press {
        target: Target::label_role(label, role),
    }
}

/// The search from PLAN.md, by ref as a planner sends it.
async fn search_playbook() -> Playbook {
    let r = rig(Arc::new(DenyAllGate));
    r.wait_frames(2).await;
    let snap = r.engine.observe().await.unwrap();
    let search = snap
        .elements
        .iter()
        .find(|e| e.label == "Search")
        .unwrap()
        .token;
    let actions: Vec<Action> = serde_json::from_value(serde_json::json!([
        {"op": "focus_or_click", "target": {"ref": search.to_string(), "point": {"norm": {"x": 230, "y": 110}}}},
        {"op": "type", "text": "Q4 revenue deck", "clear_first": true},
        {"op": "key", "combo": "Return"},
        {"op": "wait_for", "any": [{"ax_changed": true}, {"frame_diff_pct": 1.5}], "timeout_ms": 1500}
    ]))
    .unwrap();
    let mut rec = Recorder::new("find my Q4 revenue deck note");
    record_after(&r, &mut rec, snap, actions).await;
    assert_eq!(r.sim.selected_title().as_deref(), Some("Q4 revenue deck"));
    rec.finish("find-note").unwrap()
}

fn args(kv: &[(&str, &str)]) -> Args {
    kv.iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_recorded_search_replays_with_a_new_query_and_no_model() {
    let p = search_playbook().await;
    assert_eq!(p.triggers, ["find my {search} note"]);
    assert_eq!(p.steps.len(), 4);
    assert_eq!(p.starts_in.as_ref().unwrap().app, "Notes Fixture");
    let json = serde_json::to_string(&p).unwrap();
    assert!(!json.contains("\"ref\""), "{json}");

    // Another session: the request names another note.
    let r = rig(Arc::new(DenyAllGate));
    r.wait_frames(2).await;
    let found =
        deskmage_core::playbook::match_trigger(&p.triggers[0], "Find my Trip ideas note").unwrap();
    let started = Instant::now();
    let rep = replay(&r.engine, &p, &found, None, BatchCancel::new())
        .await
        .unwrap();
    assert_eq!(rep.outcome, ReplayOutcome::Completed, "{rep:#?}");
    assert_eq!(r.sim.query(), "Trip ideas");
    assert_eq!(r.sim.selected_title().as_deref(), Some("Trip ideas"));
    assert_eq!(rep.steps_done(), 4);
    // Every step went through the firewall, as a planner's would.
    for s in rep.batches.iter().flat_map(|b| &b.steps) {
        assert!(s.tier.is_some(), "{s:?}");
    }
    // At the simulated machine's speed: well under a planner's turn.
    assert!(
        started.elapsed().as_millis() < 1_000,
        "{:?}",
        started.elapsed()
    );
}

/// Share the selected note, then press Send (Red: it sends a message).
async fn share_playbook() -> Playbook {
    let r = rig(Arc::new(ScriptedGate::new([Scripted::Approve])));
    r.wait_frames(2).await;
    let mut rec = Recorder::new("send the groceries note");
    record(&r, &mut rec, vec![press("Share", "button")]).await;
    record(&r, &mut rec, vec![press("Send", "button")]).await;
    assert!(
        r.sim
            .log()
            .contains(&SimLog::MessageSent("Groceries".into()))
    );
    rec.finish("send-note").unwrap()
}

fn sent(r: &Rig) -> usize {
    r.sim
        .log()
        .iter()
        .filter(|l| matches!(l, SimLog::MessageSent(_)))
        .count()
}

#[tokio::test(start_paused = true)]
async fn a_replay_asks_the_user_for_red_steps_like_any_batch() {
    let p = share_playbook().await;
    // The dialog that appeared, and Send in it, are what the first batch
    // waits for.
    let q = |role: &str, label: &str| ElementQuerySpec {
        label: Some(label.into()),
        role: Some(role.into()),
        exact: true,
    };
    assert_eq!(
        p.steps[0].then,
        [
            Condition::ElementExists(q("dialog", "Share note")),
            Condition::ElementExists(q("button", "Send")),
        ]
    );

    // Nobody approves: Send is not pressed.
    let r = rig(Arc::new(DenyAllGate));
    r.wait_frames(2).await;
    let rep = replay(&r.engine, &p, &Args::new(), None, BatchCancel::new())
        .await
        .unwrap();
    assert_eq!(rep.outcome, ReplayOutcome::Denied { step: 1 });
    assert_eq!(sent(&r), 0);

    // The user approves the card they are shown.
    let gate = Arc::new(ScriptedGate::new([Scripted::Approve]));
    let r = rig(gate.clone());
    r.wait_frames(2).await;
    let rep = replay(&r.engine, &p, &Args::new(), None, BatchCancel::new())
        .await
        .unwrap();
    assert_eq!(rep.outcome, ReplayOutcome::Completed, "{rep:#?}");
    assert_eq!(sent(&r), 1);
    let asked = gate.requests();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].verdict.tier, RiskTier::Red);
    assert!(asked[0].summary.contains("Send"), "{}", asked[0].summary);
}

#[tokio::test(start_paused = true)]
async fn a_renamed_target_hands_the_task_back_with_the_screen() {
    let r = rig(Arc::new(DenyAllGate));
    r.wait_frames(2).await;
    let mut rec = Recorder::new("open my trip ideas");
    record(&r, &mut rec, vec![press("Trip ideas", "row")]).await;
    let p = rec.finish("trip").unwrap();

    let r = rig(Arc::new(DenyAllGate));
    r.wait_frames(2).await;
    r.sim.rename_note("Trip ideas", "Travel plans");
    let rep = replay(&r.engine, &p, &Args::new(), None, BatchCancel::new())
        .await
        .unwrap();
    let ReplayOutcome::Drifted(d) = &rep.outcome else {
        panic!("{rep:#?}");
    };
    assert_eq!((d.step, d.check, d.kept()), (0, false, 0));
    assert_eq!(d.error.kind(), "not_found");
    assert_eq!(d.what, "press “Trip ideas” (row)");
    // The planner gets the screen as it is now.
    let obs = d.observation.as_ref().expect("a fresh observation");
    assert!(obs.elements.iter().any(|e| e.label == "Travel plans"));
    assert!(
        !r.sim
            .log()
            .iter()
            .any(|l| matches!(l, SimLog::Pressed { label, .. } if label == "Travel plans"))
    );
}

#[tokio::test(start_paused = true)]
async fn a_check_that_fails_is_drift_after_the_step() {
    let mut p = share_playbook().await;
    p.steps[0].then = vec![Condition::ElementExists(ElementQuerySpec {
        label: Some("Export".into()),
        role: Some("dialog".into()),
        exact: true,
    })];
    p.steps[0].within_ms = 400;
    let r = rig(Arc::new(DenyAllGate));
    r.wait_frames(2).await;
    let rep = replay(&r.engine, &p, &Args::new(), None, BatchCancel::new())
        .await
        .unwrap();
    let ReplayOutcome::Drifted(d) = &rep.outcome else {
        panic!("{rep:#?}");
    };
    assert_eq!((d.step, d.check, d.kept()), (0, true, 1));
    assert!(
        matches!(d.error, StepError::Timeout { ms: 400, .. }),
        "{:?}",
        d.error
    );
    assert!(r.sim.sheet_open(), "the step itself ran");
}

#[tokio::test(start_paused = true)]
async fn a_replay_never_acts_in_another_app() {
    let p = share_playbook().await;
    // In front: the terminal. The playbook starts in the notes app.
    let r = rig(Arc::new(DenyAllGate));
    r.wait_frames(2).await;
    r.sim.set_front(TERM_PID);
    let e = replay(&r.engine, &p, &Args::new(), None, BatchCancel::new())
        .await
        .unwrap_err();
    assert!(
        matches!(&e, ReplayError::WrongStart { want, have } if want == "Notes Fixture" && have == "Terminal"),
        "{e}"
    );

    // A step whose target is in another app than the recorded one is
    // not acted on.
    let mut moved = p.clone();
    moved.starts_in = None;
    if let Action::Press { target } = &mut moved.steps[0].action {
        target.app = Some("com.example.other".into());
    }
    let r = rig(Arc::new(DenyAllGate));
    r.wait_frames(2).await;
    let rep = replay(&r.engine, &moved, &Args::new(), None, BatchCancel::new())
        .await
        .unwrap();
    let ReplayOutcome::Drifted(d) = &rep.outcome else {
        panic!("{rep:#?}");
    };
    assert_eq!(d.error.kind(), "label_mismatch");
    assert!(
        d.error.to_string().contains("com.example.other"),
        "{}",
        d.error
    );
    assert!(!r.sim.sheet_open());
}

#[tokio::test(start_paused = true)]
async fn a_typed_password_is_asked_for_each_time_and_never_kept() {
    let r = rig(Arc::new(ScriptedGate::new([Scripted::Approve])));
    r.wait_frames(2).await;
    let mut rec = Recorder::new("unlock the vault");
    record(
        &r,
        &mut rec,
        vec![
            Action::Focus {
                target: Target::label("Vault password"),
            },
            Action::Type {
                text: "hunter2".into(),
                clear_first: false,
                target: None,
            },
        ],
    )
    .await;
    let p = rec.finish("vault").unwrap();
    assert!(!serde_json::to_string(&p).unwrap().contains("hunter2"));
    assert!(p.params.iter().all(|q| q.secret && q.example.is_none()));
    let name = p.params[0].name.clone();
    assert_eq!(name, "vault_password");

    let r = rig(Arc::new(DenyAllGate));
    r.wait_frames(2).await;
    assert_eq!(
        replay(&r.engine, &p, &Args::new(), None, BatchCancel::new())
            .await
            .unwrap_err(),
        ReplayError::MissingParam(name.clone())
    );
    // Given, it is still typed only with the user's approval.
    let given = args(&[(&name, "correct horse")]);
    let rep = replay(&r.engine, &p, &given, None, BatchCancel::new())
        .await
        .unwrap();
    assert_eq!(rep.outcome, ReplayOutcome::Denied { step: 1 });
    let gate = Arc::new(ScriptedGate::new([Scripted::Approve]));
    let r = rig(gate.clone());
    r.wait_frames(2).await;
    let rep = replay(&r.engine, &p, &given, None, BatchCancel::new())
        .await
        .unwrap();
    assert_eq!(rep.outcome, ReplayOutcome::Completed, "{rep:#?}");
    assert!(
        gate.requests()[0]
            .verdict
            .reasons
            .iter()
            .any(|x| x.code == "credential_entry")
    );
}

#[tokio::test(start_paused = true)]
async fn a_stop_ends_the_replay() {
    let p = search_playbook().await;
    let r = rig(Arc::new(DenyAllGate));
    r.wait_frames(2).await;
    let cancel = BatchCancel::new();
    cancel.cancel(deskmage_core::sovereignty::AbortCause::ClientRequest);
    let rep = replay(
        &r.engine,
        &p,
        &args(&[("search", "Trip ideas")]),
        None,
        cancel,
    )
    .await
    .unwrap();
    assert!(
        matches!(rep.outcome, ReplayOutcome::Aborted { .. }),
        "{rep:#?}"
    );
    assert_eq!(r.sim.query(), "");
}

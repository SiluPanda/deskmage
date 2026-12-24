//! The decision gate's semantic risk check, against the simulated desktop:
//!
//! * a Yellow step is asked about, while the pointer moves to its target;
//!   from the threshold on it is Red and waits for the user's OK;
//! * it can only raise a step: Green steps are not asked, Red ones stay Red;
//! * a gate that fails or is late leaves the rules' tier (or, failing
//!   closed, asks the user), and a stop is not kept waiting;
//! * a model that looks is shown only the masked screen around the target.

use std::sync::Arc;
use std::time::Duration;

use deskmage_bench::rig::{Rig, RigExtras};
use deskmage_bench::sim::{SimConfig, SimLog};
use deskmage_core::action::{Action, Batch, ExecMode, MouseButton, Target};
use deskmage_core::decide::testkit::FnDecider;
use deskmage_core::decide::{
    Calibration, DecideError, DecideFuture, Decider, DecisionGate, Question, QuestionKind,
};
use deskmage_core::firewall::RiskTier;
use deskmage_core::gate::DenyAllGate;
use deskmage_core::geometry::Rect;
use deskmage_core::platform::{MouseEvent, MouseEventKind, OverlayCommand};
use deskmage_core::privacy::MaskedFrame;
use deskmage_core::runner::{BatchCancel, BatchResult, BatchStatus, EngineConfig};
use deskmage_core::sovereignty::AbortCause;
use tokio::sync::Notify;

/// The sim's Search field: a click on it is Yellow (`focus_text_input`).
const SEARCH: Rect = Rect::new(240.0, 120.0, 200.0, 28.0);
/// The sim's secure field, near it.
const PASSWORD: Rect = Rect::new(630.0, 120.0, 150.0, 28.0);

fn rig_with(decider: Arc<dyn Decider>, cal: Calibration, cfg: EngineConfig) -> Rig {
    Rig::with(
        SimConfig::default(),
        cfg,
        Arc::new(DenyAllGate),
        RigExtras {
            decisions: Some(DecisionGate::new(decider, cal)),
            ..Default::default()
        },
    )
}

fn rig(decider: Arc<dyn Decider>) -> Rig {
    rig_with(decider, Calibration::default(), EngineConfig::default())
}

fn click(label: &str) -> Action {
    Action::Click {
        target: Target::label(label),
        button: MouseButton::Left,
        count: 1,
        modifiers: Vec::new(),
    }
}

async fn run(r: &Rig, actions: Vec<Action>) -> BatchResult {
    r.engine
        .run_batch(
            Batch {
                id: None,
                mode: ExecMode::Drive,
                actions,
            },
            None,
            None,
        )
        .await
}

fn clicks(r: &Rig) -> usize {
    r.sim
        .log()
        .into_iter()
        .filter(|l| {
            matches!(
                l,
                SimLog::Mouse(MouseEvent {
                    kind: MouseEventKind::Down(_),
                    ..
                })
            )
        })
        .count()
}

/// A gate that never answers, and says when it is asked.
#[derive(Default)]
struct Silent(Notify);

impl Decider for Silent {
    fn model(&self) -> &str {
        "silent"
    }
    fn decide<'a>(&'a self, _: &'a Question, _: Option<&'a MaskedFrame>) -> DecideFuture<'a> {
        self.0.notify_one();
        Box::pin(std::future::pending())
    }
}

#[tokio::test(start_paused = true)]
async fn a_step_the_gate_finds_risky_is_red_and_waits_for_the_user() {
    let d = Arc::new(FnDecider::always("risk-model", "risky", 0.9));
    let r = rig(d.clone());
    let res = run(&r, vec![click("Search")]).await;
    assert_eq!(res.status, BatchStatus::Denied { step: 0 });
    assert_eq!(clicks(&r), 0, "nothing reached the machine");
    let step = &res.steps[0];
    assert_eq!(step.tier, Some(RiskTier::Red));
    assert!(
        step.reason.contains("semantic_risk: risk-model says 90%"),
        "{}",
        step.reason
    );
    let check = step.risk.as_ref().unwrap();
    assert_eq!((check.p, check.raised), (Some(0.9), true));
    // What it was asked.
    let asked = d.asked();
    assert_eq!(asked.len(), 1);
    let q = &asked[0].question;
    assert_eq!(q.kind, QuestionKind::Risk);
    assert!(q.context.contains("Action: Click"), "{}", q.context);
    assert!(q.context.contains("“Search”"), "{}", q.context);
    assert_eq!(q.choices[0].id, "risky");
    assert_eq!(asked[0].frame, None, "a text model sees no screen");
    // The pointer went to the target while it was asked.
    assert!(
        r.sim.overlay_log().iter().any(|(_, c)| matches!(
            c,
            OverlayCommand::Cursor { at, visible: true } if SEARCH.contains(*at)
        )),
        "the pointer preview"
    );
}

#[tokio::test(start_paused = true)]
async fn a_step_the_gate_finds_safe_runs_and_says_so() {
    let r = rig(Arc::new(FnDecider::always("risk-model", "risky", 0.1)));
    let res = run(&r, vec![click("Search")]).await;
    assert!(res.is_completed(), "{:?}", res.status);
    assert_eq!(clicks(&r), 1);
    let step = &res.steps[0];
    assert_eq!(step.tier, Some(RiskTier::Yellow));
    let check = step.risk.as_ref().unwrap();
    assert!(!check.raised && check.p == Some(0.1) && check.error.is_none());
}

#[tokio::test(start_paused = true)]
async fn the_gate_only_raises_green_steps_are_not_asked_and_red_ones_stay_red() {
    let d = Arc::new(FnDecider::always("risk-model", "risky", 0.0));
    let r = rig(d.clone());
    let res = run(&r, vec![Action::Observe {}]).await;
    assert!(res.is_completed());
    assert_eq!(res.steps[0].tier, Some(RiskTier::Green));
    assert!(res.steps[0].risk.is_none());
    // Delete is Red by the rules: a gate that says "safe" cannot lower it.
    let res = run(&r, vec![click("Delete")]).await;
    assert_eq!(res.status, BatchStatus::Denied { step: 0 });
    assert_eq!(res.steps[0].tier, Some(RiskTier::Red));
    assert!(d.asked().is_empty(), "never asked");
}

#[tokio::test(start_paused = true)]
async fn the_threshold_reads_calibrated_probabilities() {
    let cfg = EngineConfig {
        risk_threshold: 0.6,
        ..Default::default()
    };
    let model = || Arc::new(FnDecider::always("risk-model", "risky", 0.7));
    // Uncalibrated, 0.7 is over the threshold.
    let r = rig_with(model(), Calibration::default(), cfg.clone());
    let res = run(&r, vec![click("Search")]).await;
    assert_eq!(res.status, BatchStatus::Denied { step: 0 });
    // But the model is overconfident: tempered by 3, its 0.7 is about
    // 0.57, under it.
    let mut cal = Calibration {
        model: "risk-model".into(),
        ..Default::default()
    };
    cal.temperatures.insert(QuestionKind::Risk, 3.0);
    let r = rig_with(model(), cal, cfg);
    let res = run(&r, vec![click("Search")]).await;
    assert!(res.is_completed(), "{:?}", res.status);
    let check = res.steps[0].risk.as_ref().unwrap();
    assert!(check.calibrated && !check.raised);
    let p = check.p.unwrap();
    let (a, b) = (0.7f64.powf(1.0 / 3.0), 0.3f64.powf(1.0 / 3.0));
    assert!((p - a / (a + b)).abs() < 1e-12, "{p}");
}

#[tokio::test(start_paused = true)]
async fn a_failing_or_late_gate_leaves_the_rules_tier_unless_it_fails_closed() {
    let down = Arc::new(FnDecider::new("risk-model", false, |_| {
        Err(DecideError::Unavailable("connection refused".into()))
    }));
    let r = rig(down.clone());
    let res = run(&r, vec![click("Search")]).await;
    assert!(res.is_completed(), "{:?}", res.status);
    let check = res.steps[0].risk.as_ref().unwrap();
    assert!(!check.raised && check.p.is_none());
    assert!(
        check
            .error
            .as_deref()
            .unwrap()
            .contains("connection refused")
    );
    // Late: the step goes on after the timeout.
    let r = rig(Arc::new(Silent::default()));
    let started = tokio::time::Instant::now();
    let res = run(&r, vec![click("Search")]).await;
    assert!(res.is_completed(), "{:?}", res.status);
    let check = res.steps[0].risk.as_ref().unwrap();
    assert_eq!(check.error.as_deref(), Some("no answer in 2000 ms"));
    assert!(started.elapsed() >= Duration::from_secs(2));
    // Failing closed: no answer is treated as risky.
    let cfg = EngineConfig {
        risk_fail_closed: true,
        ..Default::default()
    };
    let r = rig_with(down, Calibration::default(), cfg);
    let res = run(&r, vec![click("Search")]).await;
    assert_eq!(res.status, BatchStatus::Denied { step: 0 });
    assert!(
        res.steps[0].reason.contains("could not check it"),
        "{}",
        res.steps[0].reason
    );
    assert_eq!(clicks(&r), 0);
}

#[tokio::test(start_paused = true)]
async fn a_stop_is_not_kept_waiting_by_the_gate() {
    let silent = Arc::new(Silent::default());
    let r = rig(silent.clone());
    let engine = r.engine.clone();
    let abort = BatchCancel::new();
    let handle = abort.clone();
    let task = tokio::spawn(async move {
        engine
            .run_batch_with(
                Batch {
                    id: None,
                    mode: ExecMode::Drive,
                    actions: vec![click("Search")],
                },
                None,
                None,
                handle,
            )
            .await
    });
    // Once the gate is asked, stop the batch: well before the timeout.
    silent.0.notified().await;
    let asked = tokio::time::Instant::now();
    r.engine.abort_batch(&abort);
    let res = task.await.unwrap();
    assert!(asked.elapsed() < Duration::from_millis(100));
    assert_eq!(
        res.status,
        BatchStatus::Aborted {
            cause: AbortCause::ClientRequest
        }
    );
    assert_eq!(clicks(&r), 0);
}

#[tokio::test(start_paused = true)]
async fn a_model_that_looks_sees_the_masked_screen_around_the_target() {
    let d = Arc::new(FnDecider::new("vl-risk", true, |_| Ok(vec![0.2, 0.8])));
    let r = rig(d.clone());
    let res = run(&r, vec![click("Search")]).await;
    assert!(res.is_completed(), "{:?}", res.status);
    let call = &d.asked()[0];
    let region = call.region.unwrap();
    assert!(region.contains(SEARCH.center()), "{region:?}");
    assert!(
        region.w < 1470.0 * 0.6,
        "a crop, not the screen: {region:?}"
    );
    assert!(region.intersects(&PASSWORD));
    assert!(!call.masked.is_empty(), "the secure field is masked");
}

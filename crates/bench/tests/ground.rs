//! Described targets (`vla_hint`) against the simulated desktop:
//!
//! * a grounding model finds them on a masked screenshot (a secure field
//!   is black before the model sees a pixel);
//! * its answer is verified: a control under the point is acted on at its
//!   centre, and the firewall judges the description like a label;
//! * with the planner's point, a model that can say "not here" looks in
//!   the region around it first;
//! * a model that looked and did not find it is believed: no guess;
//! * without a model, the quoted text is read off the screen, else the
//!   planner's point is used.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use deskmage_bench::rig::{Rig, RigExtras};
use deskmage_bench::sim::{ID_NEW_NOTE, SimConfig, SimLog};
use deskmage_core::action::{Action, Batch, ExecMode, MouseButton, PointSpec, Target};
use deskmage_core::aim::AimHow;
use deskmage_core::firewall::RiskTier;
use deskmage_core::gate::DenyAllGate;
use deskmage_core::geometry::{Point, Rect};
use deskmage_core::ground::testkit::FnGrounder;
use deskmage_core::ground::{GroundError, GroundFuture, Grounded, Grounder};
use deskmage_core::platform::{MouseEvent, MouseEventKind};
use deskmage_core::privacy::MaskedFrame;
use deskmage_core::runner::{BatchCancel, BatchResult, BatchStatus, EngineConfig, StepError};
use deskmage_core::sovereignty::AbortCause;
use tokio::sync::mpsc;

const SCREEN: Rect = Rect::new(0.0, 0.0, 1470.0, 956.0);
/// The sim's New Note button.
const NEW_NOTE: Rect = Rect::new(120.0, 120.0, 90.0, 28.0);
/// The sim's secure field.
const PASSWORD: Rect = Rect::new(630.0, 120.0, 150.0, 28.0);

fn norm(p: Point) -> PointSpec {
    let n = |v: f64, extent: f64| (v / extent * 1001.0 - 0.5).round().clamp(0.0, 1000.0) as u16;
    PointSpec::Norm {
        x: n(p.x, SCREEN.w),
        y: n(p.y, SCREEN.h),
    }
}

fn described(hint: &str, at: Option<Point>) -> Target {
    Target {
        vla_hint: Some(hint.into()),
        point: at.map(norm),
        ..Default::default()
    }
}

fn click(target: Target) -> Action {
    Action::Click {
        target,
        button: MouseButton::Left,
        count: 1,
        modifiers: Vec::new(),
    }
}

fn rig(grounder: Option<Arc<dyn Grounder>>) -> Rig {
    Rig::with(
        SimConfig::default(),
        EngineConfig::default(),
        Arc::new(DenyAllGate),
        RigExtras {
            grounder,
            ..Default::default()
        },
    )
}

async fn run(r: &Rig, actions: Vec<Action>) -> BatchResult {
    let batch = Batch {
        id: None,
        mode: ExecMode::Drive,
        actions,
    };
    r.engine.run_batch(batch, None, None).await
}

fn mouse_downs(r: &Rig) -> Vec<Point> {
    r.sim
        .log()
        .into_iter()
        .filter_map(|l| match l {
            SimLog::Mouse(MouseEvent {
                kind: MouseEventKind::Down(_),
                at,
                ..
            }) => Some(at),
            _ => None,
        })
        .collect()
}

fn failed_with(res: &BatchResult) -> &StepError {
    match &res.status {
        BatchStatus::Failed { error, .. } | BatchStatus::Diverged { error, .. } => error,
        other => panic!("expected a failure, got {other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn a_grounded_control_is_clicked_at_its_centre_and_reported() {
    // The model finds the button a little off its centre.
    let g = Arc::new(FnGrounder::at("test-vla", Point::new(130.0, 125.0)));
    let r = rig(Some(g.clone()));
    let res = run(&r, vec![click(described("the New Note button", None))]).await;
    assert!(res.is_completed(), "{:?}", res.status);
    assert_eq!(
        mouse_downs(&r),
        [NEW_NOTE.center()],
        "snapped to the control"
    );
    assert!(
        r.sim
            .log()
            .iter()
            .any(|l| matches!(l, SimLog::Pressed { id, .. } if *id == ID_NEW_NOTE)),
        "the click pressed the button"
    );
    let aim = res.steps[0].aim.as_ref().unwrap();
    assert_eq!(aim.how, AimHow::Grounded);
    assert_eq!(aim.model.as_deref(), Some("test-vla"));
    assert_eq!(aim.error_pt, None, "no planner point to compare with");
    let calls = g.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].region, SCREEN, "the whole screen");
    assert_eq!(calls[0].hint, "the New Note button");
    // The secure field was black before the model saw the frame.
    let (fw, fh) = calls[0].size;
    let (sx, sy) = (f64::from(fw) / SCREEN.w, f64::from(fh) / SCREEN.h);
    assert!(
        calls[0].masked.iter().any(|m| {
            f64::from(m.x) <= PASSWORD.x * sx
                && f64::from(m.max_x()) >= PASSWORD.max_x() * sx
                && f64::from(m.y) <= PASSWORD.y * sy
                && f64::from(m.max_y()) >= PASSWORD.max_y() * sy
        }),
        "{:?}",
        calls[0].masked
    );
    let wire = serde_json::to_value(&res.steps[0]).unwrap();
    assert_eq!(wire["aim"]["how"], "grounded");
    assert_eq!(wire["aim"]["model"], "test-vla");
}

#[tokio::test(start_paused = true)]
async fn with_the_planners_point_the_region_around_it_is_searched_first() {
    let g = Arc::new(FnGrounder::at("test-vla", NEW_NOTE.center()));
    let r = rig(Some(g.clone()));
    // The planner's point is 150 pt off: the region still covers the button.
    let aimed = Point::new(NEW_NOTE.center().x + 150.0, NEW_NOTE.center().y + 40.0);
    let res = run(
        &r,
        vec![click(described("the New Note button", Some(aimed)))],
    )
    .await;
    assert!(res.is_completed(), "{:?}", res.status);
    let calls = g.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1, "found in the region: no second look");
    let region = calls[0].region;
    assert!(region.w < 500.0 && region.contains(aimed), "{region:?}");
    let aim = res.steps[0].aim.as_ref().unwrap();
    assert!((aim.error_pt.unwrap() - 155.2).abs() < 0.2, "{aim:?}");
    // Pointed far away: the region misses, the whole screen does not.
    let g = Arc::new(FnGrounder::at("test-vla", NEW_NOTE.center()));
    let r = rig(Some(g.clone()));
    let res = run(
        &r,
        vec![click(described(
            "the New Note button",
            Some(Point::new(1200.0, 800.0)),
        ))],
    )
    .await;
    assert!(res.is_completed(), "{:?}", res.status);
    let calls = g.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].region, SCREEN);
    assert_eq!(mouse_downs(&r), [NEW_NOTE.center()]);
}

#[tokio::test(start_paused = true)]
async fn a_model_that_always_answers_is_never_asked_about_a_region() {
    // Says nothing about "not found": always the whole screen.
    let g = Arc::new(FnGrounder::new("pointer", false, |region, _| {
        Ok(Grounded {
            at: deskmage_core::geometry::NormPoint::from_global(NEW_NOTE.center(), &region)
                .unwrap(),
            confidence: None,
        })
    }));
    let r = rig(Some(g.clone()));
    let res = run(
        &r,
        vec![click(described(
            "the New Note button",
            Some(Point::new(140.0, 160.0)),
        ))],
    )
    .await;
    assert!(res.is_completed(), "{:?}", res.status);
    assert_eq!(g.calls.lock().unwrap()[0].region, SCREEN);
}

#[tokio::test(start_paused = true)]
async fn a_model_that_did_not_find_it_is_believed_over_the_planners_point() {
    let g = Arc::new(FnGrounder::new("test-vla", true, |_, _| {
        Err(GroundError::NotFound)
    }));
    let r = rig(Some(g.clone()));
    let res = run(
        &r,
        vec![click(described(
            "the Export button",
            Some(Point::new(300.0, 300.0)),
        ))],
    )
    .await;
    assert!(matches!(failed_with(&res), StepError::NotFound(h) if h == "the Export button"));
    assert!(
        mouse_downs(&r).is_empty(),
        "no guess at the planner's point"
    );
    // An unsure answer is no answer.
    let unsure = Arc::new(FnGrounder::new("test-vla", true, |region, _| {
        Ok(Grounded {
            at: deskmage_core::geometry::NormPoint::from_global(NEW_NOTE.center(), &region)
                .unwrap(),
            confidence: Some(0.1),
        })
    }));
    let r = rig(Some(unsure));
    let res = run(&r, vec![click(described("the New Note button", None))]).await;
    assert!(matches!(failed_with(&res), StepError::NotFound(_)));
    assert!(mouse_downs(&r).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_description_is_judged_like_a_label_even_on_a_canvas() {
    // A canvas: the model points into the note body, a big text area with
    // no "Delete" anywhere in its accessibility.
    let g = Arc::new(FnGrounder::at("test-vla", Point::new(600.0, 500.0)));
    let r = rig(Some(g));
    let res = run(
        &r,
        vec![click(described("the red Delete account button", None))],
    )
    .await;
    assert_eq!(
        res.status,
        BatchStatus::Denied { step: 0 },
        "Red, and the gate denies"
    );
    assert_eq!(res.steps[0].tier, Some(RiskTier::Red));
    assert!(
        res.steps[0].reason.contains("delete_data"),
        "{}",
        res.steps[0].reason
    );
    assert!(mouse_downs(&r).is_empty());
    // A big element under the point is not a control: no snapping.
    let g = Arc::new(FnGrounder::at("test-vla", Point::new(600.0, 500.0)));
    let r = rig(Some(g));
    let res = run(
        &r,
        vec![click(described("the blue dot on the board", None))],
    )
    .await;
    assert!(res.is_completed(), "{:?}", res.status);
    let at = mouse_downs(&r)[0];
    assert!(
        at.distance(Point::new(600.0, 500.0)) < 1.5,
        "at the point, not a centre: {at:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn an_unavailable_model_falls_back_to_quoted_text_and_then_the_point() {
    let down = Arc::new(FnGrounder::new("test-vla", true, |_, _| {
        Err(GroundError::Unavailable("connection refused".into()))
    }));
    let r = rig(Some(down));
    let game = Rect::new(400.0, 400.0, 120.0, 40.0);
    r.sim.paint_text("Start game", game);
    let res = run(
        &r,
        vec![click(described(r#"the "Start game" button"#, None))],
    )
    .await;
    assert!(res.is_completed(), "{:?}", res.status);
    assert_eq!(mouse_downs(&r), [game.center()], "read off the screen");
    // No quoted text: the planner's point.
    let res = run(
        &r,
        vec![click(described(
            "the blue dot",
            Some(Point::new(700.0, 600.0)),
        ))],
    )
    .await;
    assert!(res.is_completed(), "{:?}", res.status);
    assert!((mouse_downs(&r)[1].x - 700.0).abs() < 1.0);
}

#[tokio::test(start_paused = true)]
async fn without_a_model_quoted_text_is_read_and_anything_else_needs_a_point() {
    let r = rig(None);
    let game = Rect::new(400.0, 400.0, 120.0, 40.0);
    r.sim.paint_text("Start game", game);
    let res = run(
        &r,
        vec![click(described(
            "the “Start game” button",
            Some(Point::new(500.0, 430.0)),
        ))],
    )
    .await;
    assert!(res.is_completed(), "{:?}", res.status);
    assert_eq!(res.steps[0].aim.as_ref().unwrap().how, AimHow::Ocr);
    assert_eq!(mouse_downs(&r), [game.center()]);
    let res = run(&r, vec![click(described("the blue dot", None))]).await;
    let e = failed_with(&res);
    assert!(
        matches!(e, StepError::Unsupported(m) if m.contains("deskmage models")),
        "{e}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_label_nothing_carries_is_looked_for_by_its_description() {
    let g = Arc::new(FnGrounder::at("test-vla", NEW_NOTE.center()));
    let r = rig(Some(g.clone()));
    let target = Target {
        label: Some("Compose".into()),
        vla_hint: Some("the pencil icon for a new note".into()),
        ..Default::default()
    };
    let res = run(&r, vec![Action::Press { target }]).await;
    assert!(res.is_completed(), "{:?}", res.status);
    assert!(
        r.sim
            .log()
            .iter()
            .any(|l| matches!(l, SimLog::Pressed { id, .. } if *id == ID_NEW_NOTE))
    );
    assert_eq!(g.calls.lock().unwrap().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn quoted_text_on_the_screen_counts_even_after_the_model_missed() {
    let missed = Arc::new(FnGrounder::new("test-vla", true, |_, _| {
        Err(GroundError::NotFound)
    }));
    let r = rig(Some(missed));
    let game = Rect::new(400.0, 400.0, 120.0, 40.0);
    r.sim.paint_text("Start game", game);
    let res = run(&r, vec![click(described("the “Start game” button", None))]).await;
    assert!(res.is_completed(), "{:?}", res.status);
    assert_eq!(mouse_downs(&r), [game.center()]);
    // Quoted text that is not there: not found, whatever the point says.
    let res = run(
        &r,
        vec![click(described(
            "the “Quit” button",
            Some(Point::new(500.0, 420.0)),
        ))],
    )
    .await;
    assert!(matches!(failed_with(&res), StepError::NotFound(_)));
    assert_eq!(mouse_downs(&r).len(), 1, "no guess");
}

#[tokio::test(start_paused = true)]
async fn a_model_that_is_down_says_so_when_nothing_else_can_find_the_target() {
    let down = Arc::new(FnGrounder::new("test-vla", true, |_, _| {
        Err(GroundError::Unavailable("connection refused".into()))
    }));
    let r = rig(Some(down));
    let res = run(&r, vec![click(described("the blue dot", None))]).await;
    let e = failed_with(&res);
    assert!(
        matches!(e, StepError::Unsupported(m) if m.contains("not available (connection refused)")),
        "{e}"
    );
    // Without a model, quoted text that is not on the screen is not found.
    let r = rig(None);
    let res = run(&r, vec![click(described("the “Quit” button", None))]).await;
    assert!(matches!(failed_with(&res), StepError::NotFound(_)));
    assert!(mouse_downs(&r).is_empty());
}

/// A model that never answers. It says when it is asked, and its call
/// marks when it is dropped.
struct Stalled {
    asked: mpsc::UnboundedSender<()>,
    dropped: Arc<AtomicBool>,
}

struct MarkOnDrop(Arc<AtomicBool>);

impl Drop for MarkOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl Grounder for Stalled {
    fn model(&self) -> &str {
        "stalled"
    }
    fn ground<'a>(&'a self, _: &'a MaskedFrame, _: &'a str) -> GroundFuture<'a> {
        let _ = self.asked.send(());
        let mark = MarkOnDrop(self.dropped.clone());
        Box::pin(async move {
            let _mark = mark;
            std::future::pending().await
        })
    }
}

#[tokio::test(start_paused = true)]
async fn a_stop_ends_the_wait_for_a_grounding_model() {
    let (asked, mut was_asked) = mpsc::unbounded_channel();
    let dropped = Arc::new(AtomicBool::new(false));
    let r = rig(Some(Arc::new(Stalled {
        asked,
        dropped: dropped.clone(),
    })));
    let engine = r.engine.clone();
    let abort = BatchCancel::new();
    let handle = abort.clone();
    let task = tokio::spawn(async move {
        let batch = Batch {
            id: None,
            mode: ExecMode::Drive,
            actions: vec![click(described("the blue dot", None))],
        };
        engine.run_batch_with(batch, None, None, handle).await
    });
    was_asked.recv().await.expect("the model was asked");
    r.engine.abort_batch(&abort);
    let res = tokio::time::timeout(std::time::Duration::from_secs(60), task)
        .await
        .expect("the stop ended the batch")
        .unwrap();
    assert_eq!(
        res.status,
        BatchStatus::Aborted {
            cause: AbortCause::ClientRequest
        }
    );
    assert!(
        dropped.load(Ordering::SeqCst),
        "the model's call was dropped"
    );
    assert!(mouse_downs(&r).is_empty());
}

//! Aim verification against the simulated desktop.
//!
//! * A named target snaps to the real control, however far off the
//!   model's point is (PLAN.md §1.4: 240–440 pt).
//! * The point chooses between controls that share a name, and only when
//!   it clearly does.
//! * Text that no element carries is found by on-device recognition. The
//!   pixels are masked before they are read, and the firewall judges the
//!   text.
//! * Each screen's landmarks correct the model's bare points on that
//!   screen, and only on it.

use deskmage_bench::rig::Rig;
use deskmage_bench::sim::{ID_NEW_NOTE, ID_SHARE, ROW_BASE, SimConfig, SimLog, TERM_PID};
use deskmage_core::action::{Action, Batch, ExecMode, MouseButton, PointSpec, Target};
use deskmage_core::aim::AimHow;
use deskmage_core::firewall::RiskTier;
use deskmage_core::geometry::{Point, Rect};
use deskmage_core::platform::{MouseEvent, MouseEventKind};
use deskmage_core::runner::{BatchResult, BatchStatus, StepError, StepOutcome};
use deskmage_core::snapshot::Snapshot;

/// The simulated screen (`SimConfig::default`).
const SCREEN: Rect = Rect::new(0.0, 0.0, 1470.0, 956.0);

/// Where a model with a systematic aim error points when it means `p`:
/// 10 % wide, 15 % short and well below (about 220–280 pt off here).
fn misaim(p: Point) -> Point {
    Point::new(1.1 * p.x - 150.0, 0.85 * p.y + 260.0)
}

/// `p` as a model sends it: 0–1000 on each axis.
fn norm(p: Point) -> PointSpec {
    let n = |v: f64, extent: f64| (v / extent * 1001.0 - 0.5).round().clamp(0.0, 1000.0) as u16;
    PointSpec::Norm {
        x: n(p.x, SCREEN.w),
        y: n(p.y, SCREEN.h),
    }
}

fn aimed(label: &str, at: Point) -> Target {
    Target {
        label: Some(label.into()),
        point: Some(norm(at)),
        ..Default::default()
    }
}

fn bare(at: Point) -> Target {
    Target {
        point: Some(norm(at)),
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

async fn run(r: &Rig, actions: Vec<Action>) -> BatchResult {
    let batch = Batch {
        id: None,
        mode: ExecMode::Drive,
        actions,
    };
    r.engine.run_batch(batch, None, None).await
}

fn frame_of(snap: &Snapshot, label: &str) -> Rect {
    snap.elements
        .iter()
        .find(|e| e.label == label)
        .unwrap_or_else(|| panic!("{label:?} is on screen"))
        .frame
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

fn pressed_ids(r: &Rig) -> Vec<u64> {
    r.sim
        .log()
        .into_iter()
        .filter_map(|l| match l {
            SimLog::Pressed { id, .. } => Some(id),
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
async fn named_targets_snap_to_the_control_however_far_off_the_aim() {
    let r = Rig::basic(SimConfig::default());
    let snap = r.engine.observe().await.unwrap();
    let targets = [
        ("New Note", ID_NEW_NOTE),
        ("Share", ID_SHARE),
        ("Groceries", ROW_BASE + 1),
        ("Q4 revenue deck", ROW_BASE + 2),
        ("Trip ideas", ROW_BASE + 3),
    ];
    let mut actions = Vec::new();
    for (i, (label, _)) in targets.iter().enumerate() {
        // 240–440 pt off, each time in another direction.
        let c = frame_of(&snap, label).center();
        let angle = (i as f64 * 97.0).to_radians();
        let off = 240.0 + (i as f64 * 53.0) % 200.0;
        // Reflected where it would leave the screen: as far off, on it.
        let reflect = |c: f64, d: f64, extent: f64| {
            if (0.0..extent).contains(&(c + d)) {
                c + d
            } else {
                c - d
            }
        };
        let p = Point::new(
            reflect(c.x, off * angle.cos(), SCREEN.w),
            reflect(c.y, off * angle.sin(), SCREEN.h),
        );
        assert!(SCREEN.contains(p));
        actions.push(Action::Press {
            target: aimed(label, p),
        });
    }
    let res = run(&r, actions).await;
    assert!(res.is_completed(), "{:?}", res.status);
    let want: Vec<u64> = targets.iter().map(|(_, id)| *id).collect();
    assert_eq!(pressed_ids(&r), want, "every named control, none other");
    for s in &res.steps {
        let aim = s.aim.as_ref().expect("an aim report");
        assert_eq!(aim.how, AimHow::Snapped);
        let e = aim.error_pt.unwrap();
        assert!((238.0..=442.0).contains(&e), "missed by {e} pt");
    }
}

#[tokio::test(start_paused = true)]
async fn the_aim_picks_between_controls_that_share_a_name_only_when_it_is_clear() {
    let r = Rig::basic(SimConfig::default());
    r.sim.rename_note("Trip ideas", "Groceries");
    let snap = r.engine.observe().await.unwrap();
    let rows: Vec<Rect> = snap
        .elements
        .iter()
        .filter(|e| e.label == "Groceries")
        .map(|e| e.frame)
        .collect();
    assert_eq!(rows.len(), 2);

    // Just below the second row: that one.
    let near_second = Point::new(rows[1].center().x, rows[1].max_y() + 12.0);
    let res = run(
        &r,
        vec![Action::Press {
            target: aimed("Groceries", near_second),
        }],
    )
    .await;
    assert!(res.is_completed(), "{:?}", res.status);
    assert_eq!(pressed_ids(&r), [ROW_BASE + 3]);
    assert_eq!(res.steps[0].aim.as_ref().unwrap().how, AimHow::Picked);

    // No point, or one halfway between the rows: no guess.
    let halfway = Point::new(rows[0].center().x, (rows[0].max_y() + rows[1].y) / 2.0);
    for target in [Target::label("Groceries"), aimed("Groceries", halfway)] {
        let res = run(&r, vec![Action::Press { target }]).await;
        assert!(
            matches!(failed_with(&res), StepError::Ambiguous { count: 2, .. }),
            "{:?}",
            res.status
        );
    }
    assert_eq!(pressed_ids(&r), [ROW_BASE + 3], "nothing else was pressed");
}

#[tokio::test(start_paused = true)]
async fn text_no_element_carries_is_found_by_recognition_of_masked_pixels() {
    let r = Rig::basic(SimConfig::default());
    let play = Rect::new(420.0, 600.0, 60.0, 24.0);
    r.sim.paint_text("Play", play);
    // Painted inside the password field: blacked out before it is read.
    r.sim
        .paint_text("Hidden", Rect::new(640.0, 124.0, 60.0, 20.0));
    r.engine.observe().await.unwrap();

    let res = run(&r, vec![click(aimed("Play", misaim(play.center())))]).await;
    assert!(res.is_completed(), "{:?}", res.status);
    let down = *mouse_downs(&r).last().expect("a click");
    assert!(play.contains(down), "clicked {down:?}");
    assert_eq!(res.steps[0].aim.as_ref().unwrap().how, AimHow::Ocr);

    let res = run(&r, vec![click(Target::label("Hidden"))]).await;
    assert!(
        matches!(failed_with(&res), StepError::NotFound(l) if l == "Hidden"),
        "{:?}",
        res.status
    );
    // A role cannot be checked on pixels.
    let res = run(&r, vec![click(Target::label_role("Play", "button"))]).await;
    assert!(matches!(failed_with(&res), StepError::NotFound(_)));
    assert_eq!(mouse_downs(&r).len(), 1, "only the first click happened");
}

#[tokio::test(start_paused = true)]
async fn no_picture_is_taken_where_text_cannot_be_read_off_it() {
    // On GNOME's Wayland the first one brings a question for the user, which
    // nothing gets past until it is answered.
    for reads_text in [true, false] {
        let r = Rig::basic(SimConfig {
            reads_text,
            ..SimConfig::default()
        });
        r.engine.observe().await.unwrap();
        let res = run(&r, vec![click(Target::label("Not there"))]).await;
        assert!(
            matches!(failed_with(&res), StepError::NotFound(l) if l == "Not there"),
            "{:?}",
            res.status
        );
        assert_eq!(r.sim.pictures_taken() > 0, reads_text);
    }
}

#[tokio::test(start_paused = true)]
async fn the_firewall_judges_text_found_by_recognition() {
    let r = Rig::basic(SimConfig::default());
    let danger = Rect::new(420.0, 560.0, 140.0, 24.0);
    r.sim.paint_text("Delete forever", danger);
    r.engine.observe().await.unwrap();
    // The element under the text is the note's body: only the text says
    // what the click would do.
    let res = run(&r, vec![click(Target::label("Delete forever"))]).await;
    assert_eq!(res.status, BatchStatus::Denied { step: 0 });
    assert_eq!(res.steps[0].tier, Some(RiskTier::Red));
    assert_eq!(res.steps[0].outcome, StepOutcome::Denied);
    assert!(mouse_downs(&r).is_empty(), "nothing was clicked");
}

#[tokio::test(start_paused = true)]
async fn landmarks_correct_bare_points_on_their_own_screen_only() {
    let r = Rig::basic(SimConfig::default());
    let snap = r.engine.observe().await.unwrap();
    // The model names controls while it works. It misses each by ~250 pt,
    // but the names decide, and each snap is a landmark.
    let named = [
        "New Note",
        "Search",
        "Share",
        "Groceries",
        "Trip ideas",
        "Notes list",
    ];
    let landmarks: Vec<Action> = named
        .iter()
        .map(|l| Action::Highlight {
            target: aimed(l, misaim(frame_of(&snap, l).center())),
            label: None,
        })
        .collect();
    let res = run(&r, landmarks).await;
    assert!(res.is_completed(), "{:?}", res.status);

    // An unlabeled 8×8 board: the model can only point, a few points off
    // its usual error each time.
    let cells: Vec<Rect> = (0..64)
        .map(|i| {
            Rect::new(
                400.0 + f64::from(i % 8) * 50.0,
                200.0 + f64::from(i / 8) * 50.0,
                50.0,
                50.0,
            )
        })
        .collect();
    let aim_at = |i: usize, c: &Rect| {
        let p = misaim(c.center());
        let jitter = |k: usize| ((k % 9) as f64) - 4.0;
        Point::new(p.x + jitter(i * 37), p.y + jitter(i * 53))
    };
    let clicks: Vec<Action> = cells
        .iter()
        .enumerate()
        .map(|(i, c)| click(bare(aim_at(i, c))))
        .collect();
    let before = mouse_downs(&r).len();
    let res = run(&r, clicks).await;
    assert!(res.is_completed(), "{:?}", res.status);
    let downs = mouse_downs(&r)[before..].to_vec();
    assert_eq!(downs.len(), 64);
    let hits = downs
        .iter()
        .zip(&cells)
        .filter(|(p, c)| c.contains(**p))
        .count();
    assert!(hits >= 62, "calibrated: {hits}/64 cells hit");
    for s in &res.steps {
        let aim = s.aim.as_ref().expect("corrected");
        assert_eq!((aim.how, aim.landmarks), (AimHow::Calibrated, Some(6)));
    }

    // Another screen: nothing carries over, and the raw aim misses.
    r.sim.set_front(TERM_PID);
    r.engine.observe().await.unwrap();
    let before = mouse_downs(&r).len();
    let res = run(
        &r,
        cells[..16]
            .iter()
            .enumerate()
            .map(|(i, c)| click(bare(aim_at(i, c))))
            .collect(),
    )
    .await;
    assert!(res.is_completed(), "{:?}", res.status);
    assert!(res.steps.iter().all(|s| s.aim.is_none()), "uncorrected");
    let downs = mouse_downs(&r)[before..].to_vec();
    let raw_hits = downs
        .iter()
        .zip(&cells)
        .filter(|(p, c)| c.contains(**p))
        .count();
    assert_eq!(raw_hits, 0, "the raw aim misses every cell");
    eprintln!("aim: calibrated {hits}/64 cells hit; uncalibrated {raw_hits}/16");
}

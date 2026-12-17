//! Phase 3 scenarios against the simulated desktop: what each new layer of
//! the cascade saves.
//!
//! * [`muscle_memory`]: a task the planner did once, then replayed from its
//!   playbook with no model.
//! * [`escalation`]: tasks that go well, that claim "done" too soon, and
//!   that are stuck. A one-pass check confirms each "done", and the
//!   advisor wakes only for a task that went wrong.
//! * [`aim`]: clicks the planner aims 240–440 pt off (PLAN.md §1.4), on a
//!   named control and on canvas text that no element carries.
//! * [`shadow`]: one edit to twelve notes, through the app's GUI and as
//!   one tool call on the notes' files.
//!
//! The models are scripted: no network, no keys, no weights. What is
//! measured is opendive's own work, on the simulator's modeled platform
//! latencies (and, for the shadow tools, real file input and output).
//! Model time is not measured. Where it decides a comparison it is
//! modeled (`planner_rtt_ms` per planner call), and the report says so.

use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use opendive_brain::advisor::{Advisor, EscalationPolicy};
use opendive_brain::planner::mock::ScriptedPlanner;
use opendive_brain::task::{Saved, Task, TaskConfig, TaskOutcome, TaskReport};
use opendive_core::action::{Action, Batch, ExecMode, MouseButton, PointSpec, Target};
use opendive_core::decide::DecisionGate;
use opendive_core::decide::calibrate::Calibration;
use opendive_core::decide::testkit::FnDecider;
use opendive_core::gate::DenyAllGate;
use opendive_core::geometry::{NormPoint, Point, Rect};
use opendive_core::ground::testkit::FnGrounder;
use opendive_core::ground::{GroundError, Grounded, Grounder};
use opendive_core::platform::{MouseEvent, MouseEventKind};
use opendive_core::playbook::{Args, PlaybookStore};
use opendive_core::runner::EngineConfig;
use opendive_core::shadow::ShadowTools;
use opendive_core::telemetry::{Clock, LatencyStats, TurnClocks};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::report::cell;
use crate::rig::{Rig, RigExtras};
use crate::rng::SplitMix64;
use crate::scenarios::BenchConfig;
use crate::sim::{SimConfig, SimLog};

/// Everything the Phase 3 scenarios measured.
#[derive(Clone, Debug, Serialize)]
pub struct Phase3 {
    pub muscle_memory: MuscleMemory,
    pub escalation: Vec<Episode>,
    pub aim: Vec<AimRow>,
    pub shadow: ShadowRun,
}

pub async fn run_all(cfg: &BenchConfig, sim: &SimConfig) -> Phase3 {
    Phase3 {
        muscle_memory: muscle_memory(cfg, sim).await,
        escalation: escalation(sim).await,
        aim: aim(cfg, sim).await,
        shadow: shadow(cfg, sim).await,
    }
}

async fn ready(sim: &SimConfig, extras: RigExtras) -> Rig {
    let mut r = Rig::with(
        sim.clone(),
        EngineConfig::default(),
        Arc::new(DenyAllGate),
        extras,
    );
    r.start_frames();
    r.wait_frames(2).await;
    r
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn action(v: Value) -> Action {
    serde_json::from_value(v).expect("a valid action")
}

/// Runs a batch; whether it completed, how long it took, and its clocks
/// (from the batch's start).
async fn timed(r: &Rig, mode: ExecMode, actions: Vec<Action>) -> (bool, f64, Arc<TurnClocks>) {
    let t = Instant::now();
    let clocks = Arc::new(TurnClocks::new(t));
    let res = r
        .engine
        .run_batch(
            Batch {
                id: None,
                mode,
                actions,
            },
            Some(clocks.clone()),
            None,
        )
        .await;
    (res.is_completed(), ms(t.elapsed()), clocks)
}

impl Phase3 {
    /// The generated report's Phase 3 section: what each layer saves.
    /// Every conclusion in it is computed from the runs.
    pub fn markdown(&self, cfg: &BenchConfig) -> String {
        let mut s = String::new();
        section(&mut s, self, cfg);
        s
    }
}

fn section(s: &mut String, p: &Phase3, cfg: &BenchConfig) {
    let _ = writeln!(s, "\n### Phase 3: what each layer saves\n");
    let _ = writeln!(
        s,
        "The models here are scripted (no network, keys or weights), so these tables measure opendive's own work on the simulator's modeled platform latencies. \
         A real model's time is not measured. Where it decides a comparison, a planner call is modeled at {:.0} ms, as in the micro-batch table.\n",
        cfg.planner_rtt_ms
    );

    let m = &p.muscle_memory;
    let _ = writeln!(
        s,
        "**Muscle memory.** \"find my Trip ideas note\", {} runs each way: by the planner ({} calls: a search, then \"done\"), and by the playbook that an earlier planner run kept.\n",
        m.runs, m.planner_calls
    );
    let _ = writeln!(
        s,
        "| way | model calls | text tokens (≈ characters / 4) | on the simulator, p50 / p90 | with the model's time (modeled), p50 |"
    );
    let _ = writeln!(s, "|---|---:|---:|---:|---:|");
    let planned = LatencyStats::from_samples(&m.planned_ms);
    let replayed = LatencyStats::from_samples(&m.replayed_ms);
    let model_ms = f64::from(m.planner_calls) * cfg.planner_rtt_ms;
    if let (Some(pl), Some(re)) = (planned, replayed) {
        let _ = writeln!(
            s,
            "| planner | {} | {} | {} ms | {:.0} ms |",
            m.planner_calls,
            m.planner_tokens,
            cell(planned),
            pl.p50 + model_ms
        );
        let _ = writeln!(
            s,
            "| playbook | 0 | {} | {} ms | {:.0} ms |",
            m.replay_tokens,
            cell(replayed),
            re.p50
        );
        let sim_ratio = pl.p50 / re.p50;
        let sim_line = if (0.9..=1.1).contains(&sim_ratio) {
            format!(
                "On the simulator alone the two ways take about as long ({sim_ratio:.2}×): the playbook replays the same steps, after one look at the screen to check that it starts in the right app. The difference is the model."
            )
        } else {
            format!("On the simulator alone the planner's way took {sim_ratio:.2}× as long.")
        };
        let _ = writeln!(
            s,
            "\n{sim_line} With each planner call modeled at {:.0} ms, the playbook did the task {:.1}× faster end to end, and with {} fewer tokens.",
            cfg.planner_rtt_ms,
            (pl.p50 + model_ms) / re.p50,
            m.planner_tokens.saturating_sub(m.replay_tokens)
        );
    }
    if m.failed > 0 {
        let _ = writeln!(s, "{} runs did not end with the note open.", m.failed);
    }

    let _ = writeln!(
        s,
        "\n**Escalation.** Three runs of \"open my Groceries note\", with the \"done\" check (a one-pass decision gate) and the advisor both on:\n"
    );
    let _ = writeln!(
        s,
        "| task | what happens | outcome | planner turns | \"done\" checks | advisor calls |"
    );
    let _ = writeln!(s, "|---|---|---|---:|---:|---:|");
    for e in &p.escalation {
        let _ = writeln!(
            s,
            "| `{}` | {} | {} | {} | {} | {} |",
            e.name, e.what, e.outcome, e.planner_calls, e.gate_calls, e.advisor_calls
        );
    }
    let turns: u32 = p.escalation.iter().map(|e| e.planner_calls).sum();
    let advice: u32 = p.escalation.iter().map(|e| e.advisor_calls).sum();
    let checks: u32 = p.escalation.iter().map(|e| e.gate_calls).sum();
    let chars = p
        .escalation
        .iter()
        .map(|e| e.question_chars)
        .max()
        .unwrap_or(0);
    let quiet = p
        .escalation
        .iter()
        .filter(|e| e.outcome == "done" && e.planner_calls == 1)
        .all(|e| e.advisor_calls == 0);
    let _ = writeln!(
        s,
        "\nThe advisor was called {advice} times in {turns} planner turns{}. Asking the advisor on every turn would have taken {turns} calls. \
         Each of the {checks} \"done\" claims was checked in one forward pass of the decision model (at most {chars} characters in, one token out), not in another planner turn.",
        if quiet {
            ", never in a task that went to plan"
        } else {
            ""
        }
    );
    for e in p.escalation.iter().filter(|e| e.outcome == "stuck") {
        let _ = writeln!(
            s,
            "The `{}` task stopped as stuck after {} turns, with {} advisor calls of the {} its policy allows.",
            e.name, e.planner_calls, e.advisor_calls, e.advisor_budget
        );
    }

    let trials = p.aim.first().map_or(0, |a| a.trials);
    let _ = writeln!(
        s,
        "\n**Aim.** The planner's point is 240–440 pt off target (a little less where the screen's edge stops it), {trials} trials each, on canvas text no element carries and on a named control:\n"
    );
    let _ = writeln!(
        s,
        "| target, and how it is found | on target | found, pointer sent: p50 / p90 |"
    );
    let _ = writeln!(s, "|---|---:|---:|");
    for a in &p.aim {
        let _ = writeln!(
            s,
            "| {} | {}/{} | {} ms |",
            a.what,
            a.hits,
            a.trials,
            cell(LatencyStats::from_samples(&a.found_ms))
        );
    }
    let _ = writeln!(
        s,
        "\n**found** runs from the batch's start until the pointer is sent to the target, so it is what finding the target cost. The pointer's glide, the click, and the app's answer come after it. \
         On the simulator, OCR reads painted text exactly. Apple Vision's real latency is in the device section's OCR table. \
         The grounding model is a stand-in. Its row measures the path around a model, not a model's accuracy: the masked frame, the point mapped back to the screen, the check, and the click. No model weights are downloaded."
    );

    let sh = &p.shadow;
    let _ = writeln!(
        s,
        "\n**Shadow tools.** One line added to each of {} notes, {} runs each way. Through the app's GUI: select the note, wait for its text, then set the new text, all in one batch (the GUI's best case, with no planner turns between notes). And as one `replace_text` call over the same notes, kept as files in a workspace folder (real file input and output, with an undo record).\n",
        sh.notes, sh.runs
    );
    let _ = writeln!(s, "| way | actions | p50 / p90 |");
    let _ = writeln!(s, "|---|---:|---:|");
    let gui = LatencyStats::from_samples(&sh.gui_ms);
    let tool = LatencyStats::from_samples(&sh.tool_ms);
    let _ = writeln!(
        s,
        "| the app's GUI | {} | {} ms |",
        sh.gui_actions,
        cell(gui)
    );
    let _ = writeln!(
        s,
        "| one tool call | {} | {} ms |",
        sh.tool_actions,
        cell(tool)
    );
    let flush = LatencyStats::from_samples(&sh.flush_ms);
    let _ = writeln!(
        s,
        "| the {} files written the tool's way, and nothing else | — | {} ms |",
        sh.notes,
        cell(flush)
    );
    if let (Some(g), Some(t)) = (gui, tool) {
        let _ = writeln!(
            s,
            "\nThe tool call made the same edit {:.0}× faster, in 1 action instead of {}.",
            g.p50 / t.p50,
            sh.gui_actions
        );
    }
    if let (Some(t), Some(f)) = (tool, flush) {
        let _ = writeln!(
            s,
            "Most of the tool's time is the disk: it writes each note to a temporary file, flushes it to the SSD (`F_FULLFSYNC`), and renames it over the note, so a crash leaves every note whole. \
             Those writes alone took {:.0}% of the tool's p50 ({:.1} of {:.1} ms).",
            100.0 * f.p50 / t.p50,
            f.p50,
            t.p50
        );
    }
    if sh.failed > 0 {
        let _ = writeln!(s, "{} runs left a note without the new line.", sh.failed);
    }
}

// ------------------------------------------------------------ muscle memory

/// The search, by label, as a planner sends it.
const SEARCH: &str = r#"{"op": "focus_or_click", "target": {"label": "Search", "role": "search_field"}}
{"op": "type", "text": "QUERY", "clear_first": true}
{"op": "key", "combo": "Return"}
{"op": "wait_for", "any": [{"ax_changed": true}, {"frame_diff_pct": 1.5}], "timeout_ms": 1500}
"#;

fn search(query: &str) -> String {
    SEARCH.replace("QUERY", query)
}

/// A planner that finds the note in two turns: the search, then "done".
fn finds(query: &str) -> ScriptedPlanner {
    ScriptedPlanner::replies(
        "planner",
        [
            format!("Searching.\n{}", search(query)),
            format!("Done: the {query} note is open"),
        ],
    )
}

fn plain() -> TaskConfig {
    TaskConfig {
        screenshots: None,
        ..TaskConfig::default()
    }
}

fn opened(r: &Rig, report: &TaskReport, title: &str) -> bool {
    report.is_done() && r.sim.selected_title().as_deref() == Some(title)
}

/// A task by the planner, and the same task by the playbook a planner
/// run kept.
#[derive(Clone, Debug, Default, Serialize)]
pub struct MuscleMemory {
    pub runs: u32,
    /// The planner's way, on the simulator. The scripted planner answers
    /// at once, so a real model's time is not in it.
    pub planned_ms: Vec<f64>,
    /// Planner calls in one run, and their text tokens (estimated as
    /// characters / 4; screenshots off).
    pub planner_calls: u32,
    pub planner_tokens: u64,
    /// The playbook's way.
    pub replayed_ms: Vec<f64>,
    /// Tokens over every replay (none expected).
    pub replay_tokens: u64,
    /// Runs that did not end with the note open (the teaching run too).
    pub failed: u32,
}

pub async fn muscle_memory(cfg: &BenchConfig, sim: &SimConfig) -> MuscleMemory {
    let dir = tempfile::tempdir().expect("a temporary folder");
    let store = PlaybookStore::new(dir.path().join("playbooks"));
    let secrets = Args::new();
    let mut out = MuscleMemory {
        runs: cfg.runs,
        ..MuscleMemory::default()
    };
    // Taught once: a planner run, kept as a playbook.
    let teach = TaskConfig {
        record: Some(String::new()),
        ..plain()
    };
    let r = ready(sim, RigExtras::default()).await;
    let planner = finds("Groceries");
    let report = Task {
        planner: Some(&planner),
        store: Some(&store),
        ..Task::new(&r.engine, &teach, &secrets)
    }
    .run("find my Groceries note")
    .await;
    if !opened(&r, &report, "Groceries") || !matches!(report.saved, Some(Saved::Recorded { .. })) {
        out.failed += 1;
    }
    let task_cfg = plain();
    for _ in 0..cfg.runs {
        // The planner's way: no playbooks.
        let r = ready(sim, RigExtras::default()).await;
        let planner = finds("Trip ideas");
        let t = Instant::now();
        let report = Task {
            planner: Some(&planner),
            ..Task::new(&r.engine, &task_cfg, &secrets)
        }
        .run("find my Trip ideas note")
        .await;
        out.planned_ms.push(ms(t.elapsed()));
        out.planner_calls = report.usage.planner_calls;
        out.planner_tokens = report.usage.input_tokens + report.usage.output_tokens;
        out.failed += u32::from(!opened(&r, &report, "Trip ideas"));
        // The playbook's way: no planner.
        let r = ready(sim, RigExtras::default()).await;
        let t = Instant::now();
        let report = Task {
            store: Some(&store),
            ..Task::new(&r.engine, &task_cfg, &secrets)
        }
        .run("find my Trip ideas note")
        .await;
        out.replayed_ms.push(ms(t.elapsed()));
        out.replay_tokens += report.usage.tokens();
        out.failed += u32::from(!opened(&r, &report, "Trip ideas") || report.playbook.is_none());
    }
    out
}

// --------------------------------------------------------------- escalation

/// One task of the escalation mix.
#[derive(Clone, Debug, Serialize)]
pub struct Episode {
    pub name: &'static str,
    pub what: &'static str,
    pub outcome: String,
    pub planner_calls: u32,
    /// "Done" checks: one forward pass each.
    pub gate_calls: u32,
    pub advisor_calls: u32,
    pub advisor_tokens: u64,
    /// The longest done question (context, question and choices), in
    /// characters: what one pass reads.
    pub question_chars: usize,
    /// The most advisor calls the task's policy allows.
    pub advisor_budget: u32,
    pub ms: f64,
}

/// A gate that finds "done" with these probabilities in turn (the last one
/// from then on).
fn judge(ps: &'static [f64]) -> (Arc<FnDecider>, DecisionGate) {
    let n = AtomicUsize::new(0);
    let d = Arc::new(FnDecider::new("judge", false, move |q| {
        let p = ps[n.fetch_add(1, Ordering::SeqCst).min(ps.len() - 1)];
        let i = q.index_of("done").expect("a done question");
        let rest = (1.0 - p) / (q.choices.len().max(2) - 1) as f64;
        Ok((0..q.choices.len())
            .map(|j| if j == i { p } else { rest })
            .collect())
    }));
    (d.clone(), DecisionGate::new(d, Calibration::default()))
}

fn outcome_name(o: &TaskOutcome) -> String {
    serde_json::to_value(o)
        .ok()
        .and_then(|v| v["outcome"].as_str().map(str::to_string))
        .unwrap_or_default()
}

pub async fn escalation(sim: &SimConfig) -> Vec<Episode> {
    let half = search("Groceries")
        .lines()
        .take(2)
        .collect::<Vec<_>>()
        .join("\n");
    let missing = r#"{"op": "press", "target": {"label": "Archive", "role": "button"}}"#;
    let cases: [(&'static str, &'static str, Vec<String>, &'static [f64]); 3] = [
        (
            "on_track",
            "searches; the screen shows the note open",
            vec![format!(
                "{}\nDone: the Groceries note is open",
                search("Groceries")
            )],
            &[0.9],
        ),
        (
            "done_too_soon",
            "says \"done\" before the search ran; the check refuses it, advice, then done",
            vec![
                format!("{half}\nDone: the Groceries note is open"),
                "{\"op\": \"key\", \"combo\": \"Return\"}\nDone: the Groceries note is open".into(),
            ],
            &[0.1, 0.9],
        ),
        (
            "stuck",
            "presses a button that is not there, again and again",
            vec![missing.to_string(); 16],
            &[0.9],
        ),
    ];
    let mut out = Vec::new();
    for (name, what, replies, ps) in cases {
        let r = ready(sim, RigExtras::default()).await;
        let planner = ScriptedPlanner::replies("planner", replies);
        let (decider, gate) = judge(ps);
        let advisor_model = Arc::new(ScriptedPlanner::replies(
            "advisor",
            ["Check what the screen shows before you go on: the last step did not do it."; 4],
        ));
        let policy = EscalationPolicy::default();
        let advisor = Advisor::new(advisor_model, &policy);
        let cfg = TaskConfig {
            escalation: policy,
            ..plain()
        };
        let secrets = Args::new();
        let t = Instant::now();
        let report = Task {
            planner: Some(&planner),
            gate: Some(&gate),
            advisor: Some(&advisor),
            ..Task::new(&r.engine, &cfg, &secrets)
        }
        .run("open my Groceries note")
        .await;
        out.push(Episode {
            name,
            what,
            outcome: outcome_name(&report.outcome),
            planner_calls: report.usage.planner_calls,
            gate_calls: report.usage.gate_calls,
            advisor_calls: report.usage.advisor_calls,
            advisor_tokens: report.usage.advisor_tokens,
            question_chars: decider
                .asked()
                .iter()
                .map(|c| {
                    let q = &c.question;
                    q.context.len()
                        + q.instructions.len()
                        + q.choices
                            .iter()
                            .map(|ch| ch.id.len() + ch.description.len())
                            .sum::<usize>()
                })
                .max()
                .unwrap_or(0),
            advisor_budget: policy.max_calls,
            ms: ms(t.elapsed()),
        });
    }
    out
}

// --------------------------------------------------------------------- aim

/// Canvas text no element carries, as a game or a drawing app shows it.
const CANVAS: [(&str, Rect); 4] = [
    ("Start game", Rect::new(400.0, 400.0, 120.0, 40.0)),
    ("Level 2", Rect::new(980.0, 260.0, 100.0, 36.0)),
    ("Undo move", Rect::new(1080.0, 700.0, 130.0, 36.0)),
    ("Hint", Rect::new(700.0, 820.0, 80.0, 32.0)),
];
/// The sim's New Note button.
const NEW_NOTE: Rect = Rect::new(120.0, 120.0, 90.0, 28.0);

/// One way of aiming, over its trials.
#[derive(Clone, Debug, Serialize)]
pub struct AimRow {
    pub name: &'static str,
    pub what: &'static str,
    pub trials: u32,
    /// Clicks that landed on the target.
    pub hits: u32,
    /// From the batch's start until the target was found and the pointer
    /// sent to it: what finding the target cost (the click itself, and the
    /// app's answer to it, come after).
    pub found_ms: Vec<f64>,
}

impl AimRow {
    fn new(name: &'static str, what: &'static str) -> Self {
        Self {
            name,
            what,
            trials: 0,
            hits: 0,
            found_ms: Vec::new(),
        }
    }

    fn add(&mut self, (hit, found_ms): (bool, Option<f64>)) {
        self.trials += 1;
        self.hits += u32::from(hit);
        self.found_ms.extend(found_ms);
    }
}

fn norm(p: Point, screen: Rect) -> PointSpec {
    let n = |v: f64, extent: f64| (v / extent * 1001.0 - 0.5).round().clamp(0.0, 1000.0) as u16;
    PointSpec::Norm {
        x: n(p.x - screen.x, screen.w),
        y: n(p.y - screen.y, screen.h),
    }
}

/// The planner's point for `at`: 240–440 pt off in any direction, kept on
/// the screen (so a little less near its edges).
fn misaim(at: Point, rng: &mut SplitMix64, screen: Rect) -> Point {
    let d = rng.range_f64(240.0, 440.0);
    let a = rng.range_f64(0.0, std::f64::consts::TAU);
    Point::new(
        (at.x + d * a.cos()).clamp(screen.x + 1.0, screen.max_x() - 1.0),
        (at.y + d * a.sin()).clamp(screen.y + 1.0, screen.max_y() - 1.0),
    )
}

fn click(target: Target) -> Action {
    Action::Click {
        target,
        button: MouseButton::Left,
        count: 1,
        modifiers: Vec::new(),
    }
}

/// Where the last click went down.
fn last_down(r: &Rig) -> Option<Point> {
    r.sim.log().into_iter().rev().find_map(|l| match l {
        SimLog::Mouse(MouseEvent {
            kind: MouseEventKind::Down(_),
            at,
            ..
        }) => Some(at),
        _ => None,
    })
}

/// One click on a fresh desktop with `text` painted at `rect`: whether it
/// landed in `on`, and when the pointer was sent.
async fn aim_once(
    sim: &SimConfig,
    grounder: Option<Arc<dyn Grounder>>,
    canvas: (&str, Rect),
    target: Target,
    on: Rect,
) -> (bool, Option<f64>) {
    let r = ready(
        sim,
        RigExtras {
            grounder,
            ..RigExtras::default()
        },
    )
    .await;
    r.sim.paint_text(canvas.0, canvas.1);
    let (done, _, clocks) = timed(&r, ExecMode::Drive, vec![click(target)]).await;
    (
        done && last_down(&r).is_some_and(|p| on.contains(p)),
        clocks.get(Clock::Pointer).map(|us| us as f64 / 1000.0),
    )
}

pub async fn aim(cfg: &BenchConfig, sim: &SimConfig) -> Vec<AimRow> {
    let screen = sim.screen;
    let mut point = AimRow::new("point", "canvas text, by the planner's point alone");
    let mut named = AimRow::new(
        "named",
        "a named control (New Note): the point snaps to the control with that name",
    );
    let mut read = AimRow::new(
        "read",
        "canvas text the description quotes, read off the screen on-device, with no model",
    );
    let mut grounded = AimRow::new(
        "grounded",
        "a canvas target described in words, found by a grounding model (a stand-in that answers within ±8 pt)",
    );
    let mut rng = SplitMix64::new(cfg.seed ^ 0xA1A1_A1A1);
    for trial in 0..cfg.runs {
        let canvas = CANVAS[trial as usize % CANVAS.len()];
        let (text, rect) = canvas;
        let off = misaim(rect.center(), &mut rng, screen);
        let found = Point::new(
            rect.center().x + rng.range_f64(-8.0, 8.0),
            rect.center().y + rng.range_f64(-8.0, 8.0),
        );
        let at = Some(norm(off, screen));
        let result = aim_once(
            sim,
            None,
            canvas,
            Target {
                point: at,
                ..Target::default()
            },
            rect,
        )
        .await;
        point.add(result);
        let result = aim_once(
            sim,
            None,
            canvas,
            Target {
                label: Some("New Note".into()),
                point: Some(norm(misaim(NEW_NOTE.center(), &mut rng, screen), screen)),
                ..Target::default()
            },
            NEW_NOTE,
        )
        .await;
        named.add(result);
        let result = aim_once(
            sim,
            None,
            canvas,
            Target {
                vla_hint: Some(format!("the \"{text}\" button")),
                point: at,
                ..Target::default()
            },
            rect,
        )
        .await;
        read.add(result);
        let model: Arc<dyn Grounder> =
            Arc::new(FnGrounder::new("stand-in", true, move |region, _| {
                NormPoint::from_global(found, &region)
                    .map(|at| Grounded {
                        at,
                        confidence: Some(0.9),
                    })
                    .ok_or(GroundError::NotFound)
            }));
        let result = aim_once(
            sim,
            Some(model),
            canvas,
            Target {
                vla_hint: Some(format!("the {} button", text.to_lowercase())),
                point: at,
                ..Target::default()
            },
            rect,
        )
        .await;
        grounded.add(result);
    }
    vec![point, named, read, grounded]
}

// ------------------------------------------------------------ shadow tools

/// Nine more notes, so the list holds twelve.
const MORE_NOTES: [(&str, &str); 9] = [
    ("Book club", "next: The Dispossessed"),
    ("Gift ideas", "a scarf for Sam"),
    ("Recipes", "lentil soup, 40 min"),
    ("Car service", "due in March"),
    ("Garden", "plant the tulips"),
    ("Movies", "watch Perfect Days"),
    ("Podcast", "episode 12 notes"),
    ("Running", "5k on Sunday"),
    ("Plants", "water the fern"),
];

/// The line the edit adds to every note.
const STAMP: &str = "Reviewed in December";

/// One edit to every note: through the app, and as one tool call on the
/// notes' files.
#[derive(Clone, Debug, Default, Serialize)]
pub struct ShadowRun {
    pub notes: usize,
    pub runs: u32,
    /// For each note: select it, wait for its text, set the new text.
    pub gui_actions: usize,
    pub gui_ms: Vec<f64>,
    /// One `replace_text` over the folder.
    pub tool_actions: usize,
    pub tool_ms: Vec<f64>,
    /// The same twelve files written the way the tool writes them (a
    /// temporary file, flushed to the disk, renamed over the note), and
    /// nothing else: the floor of the tool's time.
    pub flush_ms: Vec<f64>,
    /// Runs whose notes did not all end with the new line.
    pub failed: u32,
}

/// What a GUI agent sends to add the line to each note.
fn through_the_app(notes: &[(String, String)]) -> Vec<Action> {
    let body = json!({"label": "Note body", "role": "text_area"});
    notes
        .iter()
        .flat_map(|(title, text)| {
            [
                action(json!({"op": "press", "target": {"label": title, "role": "row"}})),
                action(json!({
                    "op": "wait_for",
                    "all": [{"value_equals": {"target": body, "value": text}}],
                    "timeout_ms": 1000
                })),
                action(
                    json!({"op": "set_value", "target": body, "value": format!("{text}\n{STAMP}")}),
                ),
            ]
        })
        .collect()
}

pub async fn shadow(cfg: &BenchConfig, sim: &SimConfig) -> ShadowRun {
    let mut out = ShadowRun {
        runs: cfg.runs,
        tool_actions: 1,
        ..ShadowRun::default()
    };
    for _ in 0..cfg.runs {
        // Through the app.
        let r = ready(sim, RigExtras::default()).await;
        for (title, text) in MORE_NOTES {
            r.sim.add_note(title, text);
        }
        let notes = r.sim.notes();
        let actions = through_the_app(&notes);
        out.notes = notes.len();
        out.gui_actions = actions.len();
        let (done, took, _) = timed(&r, ExecMode::Background, actions).await;
        out.gui_ms.push(took);
        let edited = r
            .sim
            .notes()
            .iter()
            .zip(&notes)
            .all(|((_, now), (_, was))| *now == format!("{was}\n{STAMP}"));
        out.failed += u32::from(!done || !edited);

        // The same notes as files, and one tool call.
        let dir = tempfile::tempdir().expect("a temporary folder");
        for (title, text) in &notes {
            std::fs::write(dir.path().join(format!("{title}.md")), text).expect("written");
        }
        let tools = ShadowTools::open(dir.path()).expect("a workspace");
        let r = ready(
            sim,
            RigExtras {
                tools: Some(tools),
                ..RigExtras::default()
            },
        )
        .await;
        let step = action(json!({"op": "tool", "tool": {
            "name": "replace_text",
            "path": ".",
            "glob": "*.md",
            "find": "\\z",
            "replace": format!("\n{STAMP}"),
            "regex": true
        }}));
        let (done, took, _) = timed(&r, ExecMode::Background, vec![step]).await;
        out.tool_ms.push(took);
        let edited = notes.iter().all(|(title, was)| {
            std::fs::read_to_string(dir.path().join(format!("{title}.md")))
                .is_ok_and(|now| now == format!("{was}\n{STAMP}"))
        });
        out.failed += u32::from(!done || !edited);
        let files: Vec<_> = notes
            .iter()
            .map(|(title, was)| (format!("{title}.md"), format!("{was}\n{STAMP}")))
            .collect();
        let flushed = tokio::task::spawn_blocking(move || flushed_writes(&files))
            .await
            .expect("the writes ran");
        out.flush_ms.push(flushed);
    }
    out
}

/// Writes each file the way the tool replaces one: a temporary file,
/// flushed to the disk (`sync_all`, which is `F_FULLFSYNC` on macOS), then
/// renamed over the old one. Milliseconds for all of them.
fn flushed_writes(files: &[(String, String)]) -> f64 {
    use std::io::Write;
    let dir = tempfile::tempdir().expect("a temporary folder");
    for (name, _) in files {
        std::fs::write(dir.path().join(name), "").expect("written");
    }
    let t = std::time::Instant::now();
    for (name, text) in files {
        let tmp = dir.path().join(format!(".{name}.tmp"));
        let mut f = std::fs::File::create_new(&tmp).expect("created");
        f.write_all(text.as_bytes()).expect("written");
        f.sync_all().expect("flushed");
        drop(f);
        std::fs::rename(&tmp, dir.path().join(name)).expect("renamed");
    }
    t.elapsed().as_secs_f64() * 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(runs: u32) -> BenchConfig {
        BenchConfig {
            runs,
            ..BenchConfig::default()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_playbook_does_the_task_the_planner_taught_with_no_model() {
        let m = muscle_memory(&cfg(2), &SimConfig::default()).await;
        assert_eq!(m.failed, 0, "{m:?}");
        assert_eq!((m.planner_calls, m.replay_tokens), (2, 0), "{m:?}");
        assert!(m.planner_tokens > 0);
        assert_eq!((m.planned_ms.len(), m.replayed_ms.len()), (2, 2));
    }

    #[tokio::test(start_paused = true)]
    async fn advice_and_checks_go_only_where_the_task_needs_them() {
        let e = escalation(&SimConfig::default()).await;
        let by = |n: &str| e.iter().find(|x| x.name == n).unwrap();
        let ok = by("on_track");
        assert_eq!(ok.outcome, "done", "{ok:?}");
        assert_eq!(
            (ok.planner_calls, ok.gate_calls, ok.advisor_calls),
            (1, 1, 0)
        );
        let soon = by("done_too_soon");
        assert_eq!(soon.outcome, "done", "{soon:?}");
        assert_eq!(
            (soon.planner_calls, soon.gate_calls, soon.advisor_calls),
            (2, 2, 1)
        );
        let stuck = by("stuck");
        assert_eq!(stuck.outcome, "stuck", "{stuck:?}");
        assert_eq!(stuck.gate_calls, 0);
        assert!(
            stuck.advisor_calls >= 1 && stuck.advisor_calls < stuck.planner_calls,
            "{stuck:?}"
        );
        assert!(ok.question_chars > 0);
        assert!(stuck.advisor_calls <= stuck.advisor_budget, "{stuck:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn the_point_alone_misses_and_every_check_finds_the_target() {
        let rows = aim(&cfg(4), &SimConfig::default()).await;
        let by = |n: &str| rows.iter().find(|x| x.name == n).unwrap();
        assert_eq!(by("point").hits, 0, "{:?}", by("point"));
        for n in ["named", "read", "grounded"] {
            assert_eq!(by(n).hits, 4, "{:?}", by(n));
        }
        for row in &rows {
            assert_eq!(
                row.found_ms.len(),
                4,
                "every click sent the pointer: {row:?}"
            );
        }
    }

    /// Real time: the tool's file work runs on blocking threads, which a
    /// paused clock would not wait for.
    #[test]
    fn one_tool_call_edits_every_note_faster_than_the_app() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let s = rt.block_on(shadow(&cfg(1), &SimConfig::default()));
        assert_eq!(s.failed, 0, "{s:?}");
        assert_eq!((s.notes, s.gui_actions, s.tool_actions), (12, 36, 1));
        assert!(s.tool_ms[0] < s.gui_ms[0], "{s:?}");
        assert!(
            s.flush_ms[0] > 0.0 && s.flush_ms[0] <= s.tool_ms[0],
            "{s:?}"
        );
    }
}

//! Benchmark scenarios.
//!
//! Voice scenarios measure one full turn: synthetic audio → endpointer →
//! (Tier 0 plan) → real runner against the simulated desktop → settle →
//! done, on the 6 clocks relative to the **true** end of speech. The
//! endpoint clock comes from sample-accurate endpointer decisions plus a
//! modeled microphone buffer and the measured per-hop processing time;
//! everything after the endpoint is measured in real time.

use std::sync::Arc;
use std::time::Duration;

use deskmage_brain::instant::{Grammar, KeyStyle, Route, Tier0};
use deskmage_core::action::{Action, Batch, Condition, ExecMode, Target};
use deskmage_core::endpoint::{Endpointer, EndpointerConfig, NaiveEnergyVad};
use deskmage_core::frame::BusyConfig;
use deskmage_core::gate::DenyAllGate;
use deskmage_core::keys::{Key, KeyCombo, Modifier, NamedKey};
use deskmage_core::runner::{BatchStatus, EngineConfig};
use deskmage_core::sovereignty::{AbortCause, RawInputEvent, RawInputKind, SovereigntySignal};
use deskmage_core::telemetry::{Clock, ClockRecord, TurnClocks};
use serde::Serialize;
use tokio::time::Instant;

use crate::audio::{self, Fixture, Noise, Transcript};
use crate::rig::Rig;
use crate::sim::{SimConfig, SimLog};

#[derive(Clone, Debug)]
pub struct BenchConfig {
    pub runs: u32,
    pub seed: u64,
    /// Modeled streaming-ASR lag behind the audio (partials for the hold).
    pub asr_lag_ms: f64,
    /// Modeled microphone buffer latency added to every endpoint.
    pub mic_buffer_ms: f64,
    /// Modeled planner round trip for the micro-batch comparison.
    pub planner_rtt_ms: f64,
    /// Runs per level of the (audio-only, cheap) endpointing noise sweep.
    pub sweep_runs: u32,
}

impl Default for BenchConfig {
    fn default() -> Self {
        Self {
            runs: 20,
            seed: 1,
            asr_lag_ms: 150.0,
            mic_buffer_ms: 10.0,
            planner_rtt_ms: 600.0,
            sweep_runs: 100,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Variant {
    pub name: String,
    pub records: Vec<ClockRecord>,
}

impl Variant {
    pub fn successes(&self) -> usize {
        self.records
            .iter()
            .filter(|r| r.notes.get("status").and_then(|v| v.as_str()) == Some("ok"))
            .count()
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ScenarioReport {
    pub name: String,
    pub description: String,
    pub variants: Vec<Variant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VadKind {
    /// Our endpointer, with the transcript the live APIs give (no word
    /// timings).
    Ours,
    /// Our endpointer, with a transcript that gives word timings.
    OursTimed,
    Naive,
}

#[derive(Clone, Copy)]
struct VoiceSpec {
    name: &'static str,
    description: &'static str,
    words: &'static [&'static str],
    noise: Noise,
    pause_after: Option<(usize, f64)>,
    cough: Option<(f64, f64)>,
    busy_banner: bool,
    batch: fn() -> Batch,
    expect: fn(&Rig) -> bool,
}

fn press_new_note() -> Batch {
    Batch {
        id: Some("new-note".into()),
        mode: ExecMode::Background,
        actions: vec![Action::Press {
            target: Target::label_role("New Note", "button"),
        }],
    }
}

fn new_note_created(r: &Rig) -> bool {
    r.sim.note_titles().first().map(String::as_str) == Some("New Note")
}

fn search_trip() -> Batch {
    Batch {
        id: Some("search".into()),
        mode: ExecMode::Background,
        actions: vec![
            Action::FocusOrClick {
                target: Target::label_role("Search", "search_field"),
            },
            Action::Type {
                text: "trip ideas".into(),
                clear_first: true,
                target: None,
            },
            Action::Key {
                combo: KeyCombo::named(NamedKey::Return),
                target: None,
            },
            Action::WaitFor {
                any: vec![Condition::AxChanged(true)],
                all: vec![],
                timeout_ms: 1_000,
            },
        ],
    }
}

fn trip_selected(r: &Rig) -> bool {
    r.sim.selected_title().as_deref() == Some("Trip ideas")
}

/// What Tier 0 makes of `said`, run in the background.
fn tier0(said: &str) -> Batch {
    match Tier0::new(Grammar::new(KeyStyle::Mac)).route(said) {
        Route::Run { actions, .. } => Batch {
            id: Some(said.replace(' ', "_")),
            mode: ExecMode::Background,
            actions,
        },
        other => panic!("{said:?} is an instant command, not {other:?}"),
    }
}

fn tier0_scroll_down() -> Batch {
    tier0("scroll down")
}

fn tier0_new_tab() -> Batch {
    tier0("new tab")
}

/// ⌘T reached the app.
fn new_tab_pressed(r: &Rig) -> bool {
    r.sim.log().iter().any(|l| {
        matches!(
            l,
            SimLog::Key {
                key: Key::Char('t'),
                down: true,
                ..
            }
        )
    })
}

fn scrolled(r: &Rig) -> bool {
    r.sim
        .log()
        .iter()
        .any(|l| matches!(l, SimLog::Scroll { .. }))
}

const SPECS: &[VoiceSpec] = &[
    VoiceSpec {
        name: "quiet_screen",
        description: "\"click new note\" in a quiet room on a static screen (Tier 0 plan: press the New Note button in the background)",
        words: &["click", "new", "note"],
        noise: Noise::Room { dbfs: -65.0 },
        pause_after: None,
        cough: None,
        busy_banner: false,
        batch: press_new_note,
        expect: new_note_created,
    },
    VoiceSpec {
        name: "busy_banner",
        description: "same command while an animated banner changes every frame; ui_settled must ignore the banner",
        words: &["click", "new", "note"],
        noise: Noise::Room { dbfs: -65.0 },
        pause_after: None,
        cough: None,
        busy_banner: true,
        batch: press_new_note,
        expect: new_note_created,
    },
    VoiceSpec {
        name: "fan_endpointing",
        description: "same command over a steady -38 dBFS fan",
        words: &["click", "new", "note"],
        noise: Noise::Fan { dbfs: -38.0 },
        pause_after: None,
        cough: None,
        busy_banner: false,
        batch: press_new_note,
        expect: new_note_created,
    },
    VoiceSpec {
        name: "cough_endpointing",
        description: "same command, then a cough 80 ms after the last word",
        words: &["click", "new", "note"],
        noise: Noise::Room { dbfs: -65.0 },
        pause_after: None,
        cough: Some((80.0, 220.0)),
        busy_banner: false,
        batch: press_new_note,
        expect: new_note_created,
    },
    VoiceSpec {
        name: "mid_sentence_pause",
        description: "\"search for … trip ideas\" with a 600 ms thinking pause after \"for\" (4-step batch: focus, type, Return, wait_for)",
        words: &["search", "for", "trip", "ideas"],
        noise: Noise::Room { dbfs: -65.0 },
        pause_after: Some((1, 600.0)),
        cough: None,
        busy_banner: false,
        batch: search_trip,
        expect: trip_selected,
    },
    VoiceSpec {
        name: "instant_command",
        description: "\"scroll down\", a whole Tier 0 command, in a quiet room: the grammar's own actions run as soon as the turn ends, with no model call",
        words: &["scroll", "down"],
        noise: Noise::Room { dbfs: -65.0 },
        pause_after: None,
        cough: None,
        busy_banner: false,
        batch: tier0_scroll_down,
        expect: scrolled,
    },
    VoiceSpec {
        name: "quick_command",
        description: "\"new tab\", a Tier 0 command no more words can change, in a quiet room. With word timings, the transcript shows the turn is over, and the quick pause (150 ms) ends it.",
        words: &["new", "tab"],
        noise: Noise::Room { dbfs: -65.0 },
        pause_after: None,
        cough: None,
        busy_banner: false,
        batch: tier0_new_tab,
        expect: new_tab_pressed,
    },
];

fn engine_cfg(busy_suppression: bool) -> EngineConfig {
    let mut c = EngineConfig::default();
    if !busy_suppression {
        c.busy = BusyConfig {
            on_rate: f32::INFINITY,
            ..BusyConfig::default()
        };
    }
    c
}

fn status_of(s: &BatchStatus) -> &'static str {
    match s {
        BatchStatus::Completed => "ok",
        BatchStatus::Aborted { .. } => "aborted",
        BatchStatus::Failed { .. } => "failed",
        BatchStatus::Diverged { .. } => "diverged",
        BatchStatus::Denied { .. } => "denied",
        BatchStatus::Rejected { .. } => "rejected",
    }
}

async fn voice_turn(
    spec: &VoiceSpec,
    cfg: &BenchConfig,
    run: u32,
    vad: VadKind,
    busy_suppression: bool,
    sim_cfg: &SimConfig,
) -> ClockRecord {
    let seed = cfg
        .seed
        .wrapping_mul(1_000_003)
        .wrapping_add(u64::from(run) * 7919 + spec.name.len() as u64);
    let fx: Fixture = audio::scene(spec.words, spec.noise, spec.pause_after, spec.cough, seed);
    let ep = match vad {
        VadKind::Ours | VadKind::OursTimed => audio::run_vad(
            &mut Endpointer::new(EndpointerConfig::default()),
            &fx,
            if vad == VadKind::OursTimed {
                Transcript::Timed
            } else {
                Transcript::Words
            },
            cfg.asr_lag_ms,
        ),
        VadKind::Naive => audio::run_vad(
            &mut NaiveEnergyVad::new(audio::SR, -40.0, 300),
            &fx,
            Transcript::None,
            cfg.asr_lag_ms,
        ),
    };

    let mut rig = Rig::new(
        SimConfig {
            busy_banner: spec.busy_banner,
            ..sim_cfg.clone()
        },
        engine_cfg(busy_suppression),
        Arc::new(DenyAllGate),
    );
    rig.start_frames();
    let _ = rig.engine.observe().await;
    // Let the capture stream run on the idle screen (busy-region learning
    // needs ~12 frames of history).
    rig.wait_frames(if spec.busy_banner { 24 } else { 4 }).await;

    let Some(latency_ms) = ep.latency_ms else {
        return TurnClocks::new(Instant::now())
            .record(spec.name, run)
            .note("status", "no_endpoint")
            .note(
                "detail",
                "endpointer never fired (utterance hangs until a max-length timeout)",
            );
    };
    let endpoint = Duration::from_secs_f64(
        (latency_ms.max(0.0) + cfg.mic_buffer_ms + ep.cpu_max_us / 1000.0) / 1000.0,
    );
    let now = Instant::now();
    let clocks = Arc::new(TurnClocks::new(now.checked_sub(endpoint).unwrap_or(now)));
    clocks.mark(Clock::Endpoint);
    if ep.premature || ep.transcript_at_endpoint != fx.transcript() {
        return clocks
            .record(spec.name, run)
            .note("status", "premature")
            .note(
                "detail",
                format!("cut off at {:?}", ep.transcript_at_endpoint),
            );
    }
    let result = rig
        .engine
        .run_batch((spec.batch)(), Some(clocks.clone()), None)
        .await;
    let ok = result.is_completed() && (spec.expect)(&rig);
    clocks
        .record(spec.name, run)
        .note("status", if ok { "ok" } else { status_of(&result.status) })
        .note(
            "endpoint_cpu_mean_us",
            (ep.cpu_mean_us * 100.0).round() / 100.0,
        )
        .note("steps", result.steps.len())
}

/// One spoken command from the report, end to end.
#[derive(Clone, Debug)]
pub struct SpokenTurn {
    /// What was said.
    pub words: &'static [&'static str],
    pub description: &'static str,
    /// The six clocks, from the end of the speech. Its `status` note is
    /// `ok` when the command did what it asked.
    pub clocks: ClockRecord,
}

/// One turn of the voice scenario `name`, as the report runs it with
/// deskmage's endpointer: the synthetic speech, the end of the turn, and
/// the command's batch on a fresh simulated desktop. `None` if no scenario
/// has that name.
pub async fn spoken_turn(name: &str, cfg: &BenchConfig, sim: &SimConfig) -> Option<SpokenTurn> {
    let spec = SPECS.iter().find(|s| s.name == name)?;
    // The quick pause needs word timings; it is only measured with them.
    let vad = if name == "quick_command" {
        VadKind::OursTimed
    } else {
        VadKind::Ours
    };
    Some(SpokenTurn {
        words: spec.words,
        description: spec.description,
        clocks: voice_turn(spec, cfg, 0, vad, true, sim).await,
    })
}

async fn voice_scenario(
    spec: &VoiceSpec,
    cfg: &BenchConfig,
    sim_cfg: &SimConfig,
) -> ScenarioReport {
    const NAIVE: (&str, VadKind, bool) = (
        "naive energy VAD (-40 dBFS, 300 ms hangover)",
        VadKind::Naive,
        true,
    );
    const TIMED: (&str, VadKind, bool) = (
        "deskmage, transcript with word timings",
        VadKind::OursTimed,
        true,
    );
    let mut runs: Vec<(&str, VadKind, bool)> = vec![("deskmage", VadKind::Ours, true)];
    match spec.name {
        "fan_endpointing" | "cough_endpointing" => runs.push(NAIVE),
        // Word timings must not cut "search" from "for trip ideas".
        "mid_sentence_pause" => runs.extend([TIMED, NAIVE]),
        "busy_banner" => runs.push(("no busy-region suppression", VadKind::Ours, false)),
        "quick_command" => {
            runs = vec![
                TIMED,
                (
                    "transcript without word timings (the live APIs)",
                    VadKind::Ours,
                    true,
                ),
            ];
        }
        _ => {}
    }
    let mut variants = Vec::new();
    for (name, vad, busy) in runs {
        let mut recs = Vec::new();
        for run in 0..cfg.runs {
            recs.push(voice_turn(spec, cfg, run, vad, busy, sim_cfg).await);
        }
        variants.push(Variant {
            name: name.into(),
            records: recs,
        });
    }
    ScenarioReport {
        name: spec.name.into(),
        description: spec.description.into(),
        variants,
    }
}

fn esc(at_ns: u64) -> RawInputEvent {
    RawInputEvent {
        kind: RawInputKind::KeyDown {
            key: Key::Named(NamedKey::Escape),
            autorepeat: false,
        },
        at_ns,
        synthetic: false,
    }
}

/// Esc×2 during a drive-mode drag that holds Option and the mouse button.
async fn kill_switch_run(run: u32, sim_cfg: &SimConfig) -> ClockRecord {
    let mut rig = Rig::new(
        sim_cfg.clone(),
        EngineConfig::default(),
        Arc::new(DenyAllGate),
    );
    rig.start_frames();
    let _ = rig.engine.observe().await;
    let batch = Batch {
        id: Some("drag".into()),
        mode: ExecMode::Drive,
        actions: vec![Action::Drag {
            from: Target::label_role("Groceries", "row"),
            to: Target::label_role("Trip ideas", "row"),
            modifiers: vec![Modifier::Alt],
            duration_ms: 2_000,
        }],
    };
    let engine = rig.engine.clone();
    let task = tokio::spawn(async move { engine.run_batch(batch, None, None).await });
    // Wait (on bus frames, i.e. event-driven) until the drag is underway.
    loop {
        rig.wait_frames(1).await;
        if !rig.sim.os_held_buttons().is_empty() {
            break;
        }
    }
    rig.wait_frames(6 + u64::from(run % 5)).await;
    let held_before = rig.sim.os_held_keys().len() + rig.sim.os_held_buttons().len();
    let mut wd = rig.engine.watchdog();
    // The first Esc only hushes speech; the second aborts.
    assert!(matches!(
        wd.on_event(&esc(1_000_000_000)),
        Some(SovereigntySignal::Hush)
    ));
    let t0 = std::time::Instant::now();
    let signal = wd.on_event(&esc(1_150_000_000));
    let release = t0.elapsed();
    let released_ok = rig.sim.os_held_keys().is_empty() && rig.sim.os_held_buttons().is_empty();
    let posted_after = rig.sim.log().len();
    let result = task.await.expect("runner task");
    let abort = t0.elapsed();
    let drag_moves_after = rig.sim.log()[posted_after..]
        .iter()
        .filter(|l| matches!(l, SimLog::Mouse(m) if !matches!(m.kind, deskmage_core::platform::MouseEventKind::Up(_))))
        .count();
    let latched_reject = matches!(
        rig.engine
            .run_batch(press_new_note(), None, None)
            .await
            .status,
        BatchStatus::Rejected { .. }
    );
    let ok = signal.is_some()
        && released_ok
        && drag_moves_after == 0
        && latched_reject
        && matches!(
            result.status,
            BatchStatus::Aborted {
                cause: AbortCause::DoubleEscape
            }
        );
    let cause = match &result.status {
        BatchStatus::Aborted { cause } => format!("{cause:?}"),
        other => format!("not aborted: {other:?}"),
    };
    TurnClocks::new(Instant::now())
        .record("kill_switch", run)
        .note("status", if ok { "ok" } else { "failed" })
        .note("watchdog_fired", signal.is_some())
        .note("all_released", released_ok)
        .note("pointer_events_after_release", drag_moves_after)
        .note("next_batch_refused", latched_reject)
        .note("abort_cause", cause)
        .note("held_before", held_before)
        .note("release_us", release.as_secs_f64() * 1e6)
        .note("abort_us", abort.as_secs_f64() * 1e6)
}

async fn micro_batch_run(run: u32, cfg: &BenchConfig, sim_cfg: &SimConfig) -> ClockRecord {
    let mut rig = Rig::new(
        sim_cfg.clone(),
        EngineConfig::default(),
        Arc::new(DenyAllGate),
    );
    rig.start_frames();
    let snap = rig.engine.observe().await.expect("observe");
    rig.wait_frames(4).await;
    let search = snap
        .elements
        .iter()
        .find(|e| e.label == "Search")
        .expect("search field")
        .token;
    let batch = Batch {
        id: Some("plan-md-example".into()),
        mode: ExecMode::Background,
        actions: vec![
            Action::FocusOrClick {
                target: Target {
                    element: Some(search),
                    label: Some("Search".into()),
                    ..Default::default()
                },
            },
            Action::Type {
                text: "Q4 revenue deck".into(),
                clear_first: true,
                target: None,
            },
            Action::Key {
                combo: KeyCombo::named(NamedKey::Return),
                target: None,
            },
            Action::WaitFor {
                any: vec![Condition::AxChanged(true), Condition::FrameDiffPct(1.5)],
                all: vec![],
                timeout_ms: 1_500,
            },
        ],
    };
    let clocks = Arc::new(TurnClocks::new(Instant::now()));
    let result = rig
        .engine
        .run_batch(batch, Some(clocks.clone()), None)
        .await;
    let ok =
        result.is_completed() && rig.sim.selected_title().as_deref() == Some("Q4 revenue deck");
    let exec_ms = clocks.get(Clock::Done).unwrap_or(0) as f64 / 1000.0;
    let steps: Vec<f64> = result
        .steps
        .iter()
        .map(|s| s.elapsed_us as f64 / 1000.0)
        .collect();
    let n = steps.len() as f64;
    // Modeled comparison: one planner round trip for the whole batch versus
    // one round trip per step (classic observe → act → observe loop).
    let batched = cfg.planner_rtt_ms + exec_ms;
    let per_step = n * cfg.planner_rtt_ms + exec_ms;
    clocks
        .record("micro_batch", run)
        .note("status", if ok { "ok" } else { status_of(&result.status) })
        .note("step_ms", serde_json::to_value(&steps).unwrap_or_default())
        .note("modeled_batched_ms", batched)
        .note("modeled_per_step_ms", per_step)
}

/// Outcomes of one VAD over a sweep row.
#[derive(Clone, Debug, Default, Serialize)]
pub struct SweepOutcome {
    /// Ended the turn after the speaker finished.
    pub ok: u32,
    /// Ended the turn while the speaker was still talking (cut them off).
    pub early: u32,
    /// Never ended the turn.
    pub never: u32,
    /// Decision latency after the true end of speech, in sample time.
    pub latency_ms: Vec<f64>,
}

impl SweepOutcome {
    fn add(&mut self, r: &audio::EndpointRun) {
        match r.latency_ms {
            None => self.never += 1,
            Some(_) if r.premature => self.early += 1,
            Some(ms) => {
                self.ok += 1;
                self.latency_ms.push(ms);
            }
        }
    }
}

/// One fan level of the endpointing noise sweep.
#[derive(Clone, Debug, Serialize)]
pub struct SweepRow {
    pub fan_dbfs: f32,
    /// Nominal SNR: the speech active level (-24 dBFS) minus the fan level.
    pub snr_db: f32,
    pub runs: u32,
    pub ours: SweepOutcome,
    pub naive: SweepOutcome,
}

/// Speech active level used by the sweep (each run varies it by ±2 dB).
pub const SWEEP_SPEECH_DBFS: f32 = -24.0;
pub const SWEEP_FAN_DBFS: [f32; 8] = [-50.0, -44.0, -41.0, -38.0, -35.0, -32.0, -29.0, -26.0];

/// Endpointing under a steady fan from ~26 dB down to ~2 dB nominal SNR,
/// for our endpointer and the naive baseline on identical audio.
pub fn endpoint_sweep(cfg: &BenchConfig) -> Vec<SweepRow> {
    SWEEP_FAN_DBFS
        .iter()
        .map(|&fan| {
            let mut row = SweepRow {
                fan_dbfs: fan,
                snr_db: SWEEP_SPEECH_DBFS - fan,
                runs: cfg.sweep_runs,
                ours: SweepOutcome::default(),
                naive: SweepOutcome::default(),
            };
            for run in 0..cfg.sweep_runs {
                let seed = cfg
                    .seed
                    .wrapping_mul(7_777_777)
                    .wrapping_add(u64::from(run));
                let fx = audio::scene(
                    &["click", "new", "note"],
                    Noise::Fan { dbfs: fan },
                    None,
                    None,
                    seed,
                );
                row.ours.add(&audio::run_vad(
                    &mut Endpointer::new(EndpointerConfig::default()),
                    &fx,
                    Transcript::Words,
                    cfg.asr_lag_ms,
                ));
                row.naive.add(&audio::run_vad(
                    &mut NaiveEnergyVad::new(audio::SR, -40.0, 300),
                    &fx,
                    Transcript::None,
                    cfg.asr_lag_ms,
                ));
            }
            row
        })
        .collect()
}

/// Pauses after "new tab", before the user goes on ("… and reload"), in
/// the sweep of what the quick pause costs.
pub const QUICK_PAUSES_MS: [u32; 6] = [100, 150, 200, 250, 300, 400];

/// One pause length of the quick-pause sweep.
#[derive(Clone, Debug, Serialize)]
pub struct QuickRow {
    pub pause_ms: u32,
    pub runs: u32,
    /// With the transcript the live APIs give (no word timings).
    pub words: SweepOutcome,
    /// With a transcript that gives word timings: the quick pause.
    pub timed: SweepOutcome,
}

/// What the quick pause costs. The user says "new tab", pauses, then goes
/// on ("and reload"), in a quiet room. A turn that ends in the pause cuts
/// them off.
pub fn quick_sweep(cfg: &BenchConfig) -> Vec<QuickRow> {
    let ep = || Endpointer::new(EndpointerConfig::default());
    QUICK_PAUSES_MS
        .iter()
        .map(|&pause_ms| {
            let mut row = QuickRow {
                pause_ms,
                runs: cfg.sweep_runs,
                words: SweepOutcome::default(),
                timed: SweepOutcome::default(),
            };
            for run in 0..cfg.sweep_runs {
                let seed = cfg
                    .seed
                    .wrapping_mul(5_555_555)
                    .wrapping_add(u64::from(run));
                let fx = audio::scene(
                    &["new", "tab", "and", "reload"],
                    Noise::Room { dbfs: -65.0 },
                    Some((1, f64::from(pause_ms))),
                    None,
                    seed,
                );
                let words = audio::run_vad(&mut ep(), &fx, Transcript::Words, cfg.asr_lag_ms);
                row.words.add(&words);
                let timed = audio::run_vad(&mut ep(), &fx, Transcript::Timed, cfg.asr_lag_ms);
                row.timed.add(&timed);
            }
            row
        })
        .collect()
}

/// Run every scenario.
pub async fn run_all(cfg: &BenchConfig, sim_cfg: &SimConfig) -> Vec<ScenarioReport> {
    let mut out = Vec::new();
    for spec in SPECS {
        out.push(voice_scenario(spec, cfg, sim_cfg).await);
    }
    let mut ks = Vec::new();
    for run in 0..cfg.runs {
        ks.push(kill_switch_run(run, sim_cfg).await);
    }
    out.push(ScenarioReport {
        name: "kill_switch".into(),
        description: "Simulated physical Esc×2 — fed to the same watchdog entry point the CGEventTap callback uses — during a drive-mode drag holding Option and the left button".into(),
        variants: vec![Variant { name: "deskmage".into(), records: ks }],
    });
    let mut mb = Vec::new();
    for run in 0..cfg.runs {
        mb.push(micro_batch_run(run, cfg, sim_cfg).await);
    }
    out.push(ScenarioReport {
        name: "micro_batch".into(),
        description: "The PLAN.md 4-step batch (focus_or_click by ref, type, Return, wait_for ax_changed | frame_diff_pct)".into(),
        variants: vec![Variant { name: "deskmage".into(), records: mb }],
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The quick pause cuts no one off who pauses briefly, and its cost
    /// shows: a pause between the quick pause and the usual one cuts the
    /// turn only with word timings.
    #[test]
    fn the_quick_pause_cuts_off_only_a_longer_pause() {
        let cfg = BenchConfig {
            sweep_runs: 10,
            ..BenchConfig::default()
        };
        let rows = quick_sweep(&cfg);
        let row = |ms| rows.iter().find(|r| r.pause_ms == ms).unwrap();
        for r in &rows {
            assert_eq!(r.words.never + r.timed.never, 0, "{r:?}");
        }
        assert_eq!((row(100).words.early, row(100).timed.early), (0, 0));
        assert_eq!((row(200).words.early, row(200).timed.early), (0, 10));
        assert_eq!((row(400).words.early, row(400).timed.early), (10, 10));
    }

    /// The kill-switch scenario in real time on a multi-threaded runtime,
    /// exactly as the benchmark runs it: every run must pass every check.
    #[test]
    fn kill_switch_passes_every_check_in_real_time() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let sim = SimConfig::default();
        let mut failures = Vec::new();
        for run in 0..40 {
            let rec = rt.block_on(kill_switch_run(run, &sim));
            let v = serde_json::to_value(&rec).unwrap();
            if v["notes"]["status"] != "ok" {
                failures.push(v["notes"].clone());
            }
        }
        assert!(
            failures.is_empty(),
            "{} failing runs: {failures:#?}",
            failures.len()
        );
    }
}

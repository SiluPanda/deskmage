//! Tasks on the simulated desktop: a playbook first, the planner where it
//! drifted or where none matches, the decision gate on "done", advice
//! when the planner is stuck, and what is kept. Planners and the advisor
//! are scripted: no network, no keys. Time is tokio's paused clock.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use deskmage_bench::rig::Rig;
use deskmage_bench::sim::{ID_BODY, ID_SEARCH, ID_SHELL, SimConfig, SimLog, TERM_PID};
use deskmage_brain::advisor::{Advisor, EscalationPolicy};
use deskmage_brain::planner::compact::{CompactPlanner, OS};
use deskmage_brain::planner::mock::ScriptedPlanner;
use deskmage_brain::planner::{Part, PlanFuture, PlanRequest, Planner, StopReason, Turn};
use deskmage_brain::task::{Progress, Saved, Task, TaskConfig, TaskOutcome, TaskStop, TurnReport};
use deskmage_core::action::{Action, Batch, ExecMode, Target};
use deskmage_core::decide::calibrate::Calibration;
use deskmage_core::decide::testkit::FnDecider;
use deskmage_core::decide::{DecideFuture, Decider, DecisionGate, Question};
use deskmage_core::events::AxNotification;
use deskmage_core::gate::{ConfirmationGate, DenyAllGate, Scripted, ScriptedGate};
use deskmage_core::platform::{KeyDest, PlatformInput};
use deskmage_core::playbook::{Args, PlaybookStore, Recorder, ReplayOutcome, replay};
use deskmage_core::privacy::MaskedFrame;
use deskmage_core::runner::{BatchCancel, EngineConfig};
use deskmage_core::snapshot::ElementSource;
use deskmage_core::sovereignty::AbortCause;
use tokio::sync::Notify;

fn rig(gate: Arc<dyn ConfirmationGate>) -> Rig {
    let mut r = Rig::new(SimConfig::default(), EngineConfig::default(), gate);
    r.start_frames();
    r
}

async fn ready() -> Rig {
    let r = rig(Arc::new(DenyAllGate));
    r.wait_frames(2).await;
    r
}

fn config() -> TaskConfig {
    TaskConfig {
        screenshots: None,
        ..TaskConfig::default()
    }
}

/// The search, by label, as a planner might send it.
const SEARCH: &str = r#"{"op": "focus_or_click", "target": {"label": "Search", "role": "search_field"}}
{"op": "type", "text": "QUERY", "clear_first": true}
{"op": "key", "combo": "Return"}
{"op": "wait_for", "any": [{"ax_changed": true}, {"frame_diff_pct": 1.5}], "timeout_ms": 1500}
"#;

fn search(query: &str) -> String {
    SEARCH.replace("QUERY", query)
}

/// The text of a request's last user turn.
fn last_user_text(req: &PlanRequest) -> String {
    match req.turns.last() {
        Some(Turn::User(parts)) => parts
            .iter()
            .filter_map(|p| match p {
                Part::Text(t) => Some(t.as_str()),
                Part::Image(_) => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        other => panic!("the last turn is the user's: {other:?}"),
    }
}

fn store() -> (tempfile::TempDir, PlaybookStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = PlaybookStore::new(dir.path().join("playbooks"));
    (dir, store)
}

/// A planner that must not be asked.
fn no_planner() -> ScriptedPlanner {
    ScriptedPlanner::replies("unused", Vec::<String>::new())
}

#[tokio::test(start_paused = true)]
async fn a_planner_run_becomes_a_playbook_the_next_request_replays_with_no_model() {
    let (_dir, store) = store();
    let cfg = TaskConfig {
        record: Some(String::new()),
        ..config()
    };
    let r = ready().await;
    let planner = ScriptedPlanner::replies(
        "planner",
        [
            format!("Searching.\n{}", search("Groceries")),
            "Done: the Groceries note is open".into(),
        ],
    );
    let secrets = Args::new();
    let task = Task {
        planner: Some(&planner),
        store: Some(&store),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    let report = task.run("find my Groceries note").await;
    assert_eq!(
        report.outcome,
        TaskOutcome::Done {
            summary: "the Groceries note is open".into()
        },
        "{report:#?}"
    );
    assert_eq!(r.sim.selected_title().as_deref(), Some("Groceries"));
    assert_eq!(report.turns.len(), 2);
    assert_eq!(report.usage.planner_calls, 2);
    assert!(report.usage.input_tokens > 0);
    assert_eq!(
        report.saved,
        Some(Saved::Recorded {
            name: "find-my-groceries-note".into(),
            version: 1
        })
    );
    // The planner saw the result of its batch and the screen after it.
    let second = last_user_text(&planner.requests()[1]);
    assert!(second.contains("The batch ended: {"), "{second}");
    assert!(second.contains("The screen (snapshot s"), "{second}");
    let p = store.load("find-my-groceries-note").unwrap();
    assert_eq!(p.triggers, ["find my {search} note"]);

    // Next time: the playbook, and no model at all.
    let r = ready().await;
    let planner = no_planner();
    let task = Task {
        planner: Some(&planner),
        store: Some(&store),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    let report = task.run("Find my Trip ideas note").await;
    assert!(report.is_done(), "{report:#?}");
    assert_eq!(r.sim.selected_title().as_deref(), Some("Trip ideas"));
    assert!(planner.requests().is_empty());
    assert_eq!(report.usage.tokens(), 0);
    let run = report.playbook.as_ref().unwrap();
    assert_eq!(run.name, "find-my-groceries-note");
    assert_eq!(
        run.replay.as_ref().unwrap().outcome,
        ReplayOutcome::Completed
    );
    assert_eq!(store.load(&run.name).unwrap().stats.completed, 1);
}

#[tokio::test(start_paused = true)]
async fn the_planner_finishes_where_a_playbook_drifted_and_heals_it() {
    let (_dir, store) = store();
    // Recorded when the note was "Trip ideas".
    let r = ready().await;
    let mut rec = Recorder::new("open my trip ideas");
    let b = Batch {
        id: None,
        mode: ExecMode::Background,
        actions: vec![Action::Press {
            target: Target::label_role("Trip ideas", "row"),
        }],
    };
    let before = r.engine.observe().await.unwrap();
    let res = r.engine.run_batch(b.clone(), None, None).await;
    let after = r.engine.observe().await.unwrap();
    rec.batch(&b, &res, Some(before), Some(after));
    store.save(&rec.finish("trip").unwrap()).unwrap();

    // It has been renamed since.
    let r = ready().await;
    r.sim.rename_note("Trip ideas", "Travel plans");
    let planner = ScriptedPlanner::replies(
        "planner",
        [
            "{\"op\": \"press\", \"target\": {\"label\": \"Travel plans\", \"role\": \"row\"}}\nDone: opened Travel plans",
        ],
    );
    let cfg = TaskConfig::default();
    let secrets = Args::new();
    let (tx, mut progress) = tokio::sync::mpsc::unbounded_channel();
    let task = Task {
        planner: Some(&planner),
        store: Some(&store),
        progress: Some(tx),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    let report = task.run("open my trip ideas").await;
    assert!(report.is_done(), "{report:#?}");
    assert_eq!(r.sim.selected_title().as_deref(), Some("Travel plans"));
    let run = report.playbook.as_ref().unwrap();
    assert!(matches!(
        run.replay.as_ref().unwrap().outcome,
        ReplayOutcome::Drifted(_)
    ));
    // The planner was told where the playbook stopped, with the screen
    // as it is now, and a masked screenshot of it.
    let reqs = planner.requests();
    assert_eq!(reqs.len(), 1);
    let first = last_user_text(&reqs[0]);
    assert!(
        first.contains("It stopped at step 1 (press “Trip ideas” (row))"),
        "{first}"
    );
    assert!(first.contains("Travel plans"), "{first}");
    let Some(Turn::User(parts)) = reqs[0].turns.last() else {
        unreachable!()
    };
    assert!(
        parts
            .iter()
            .any(|p| matches!(p, Part::Image(a) if a.mime == "image/jpeg"))
    );

    // What the planner did heals the playbook.
    assert_eq!(
        report.saved,
        Some(Saved::Healed {
            name: "trip".into(),
            version: 2
        })
    );
    let healed = store.load("trip").unwrap();
    assert_eq!(healed.steps.len(), 1);
    assert_eq!(healed.steps[0].summary(), "press “Travel plans” (row)");
    assert_eq!(healed.stats.drifted, 1);
    assert_eq!(healed.stats.healed, 1);
    let mut seen = Vec::new();
    while let Ok(p) = progress.try_recv() {
        seen.push(p);
    }
    assert_eq!(
        seen[0],
        Progress::Playbook {
            name: "trip".into()
        }
    );
    assert!(seen.contains(&Progress::Saved {
        name: "trip".into(),
        version: 2
    }));

    // The healed playbook replays on the renamed note.
    let r = ready().await;
    r.sim.rename_note("Trip ideas", "Travel plans");
    let rep = replay(&r.engine, &healed, &Args::new(), None, BatchCancel::new())
        .await
        .unwrap();
    assert_eq!(rep.outcome, ReplayOutcome::Completed, "{rep:#?}");
}

/// A gate that answers "not done", then "done".
fn judge(first_p: f64, then_p: f64) -> (Arc<FnDecider>, DecisionGate) {
    let n = AtomicUsize::new(0);
    let d = Arc::new(FnDecider::new("judge", false, move |q| {
        let p = if n.fetch_add(1, Ordering::SeqCst) == 0 {
            first_p
        } else {
            then_p
        };
        let i = q.index_of("done").expect("a done question");
        Ok((0..q.choices.len())
            .map(|j| if j == i { p } else { 1.0 - p })
            .collect())
    }));
    let gate = DecisionGate::new(d.clone(), Calibration::default());
    (d, gate)
}

#[tokio::test(start_paused = true)]
async fn a_done_the_screen_does_not_show_gets_advice_and_another_turn() {
    let r = ready().await;
    // Typed, but the search never ran: the screen does not show the note.
    let half = SEARCH
        .replace("QUERY", "Groceries")
        .lines()
        .take(2)
        .collect::<Vec<_>>()
        .join("\n");
    let planner = ScriptedPlanner::replies(
        "planner",
        [
            format!("{half}\nDone: Groceries is open"),
            "{\"op\": \"key\", \"combo\": \"Return\"}\nDone: Groceries is open".into(),
        ],
    );
    let (decider, gate) = judge(0.1, 0.9);
    let advisor_model = Arc::new(ScriptedPlanner::replies(
        "advisor-model",
        ["Press Return in the search field: the search has not run."],
    ));
    let advisor = Advisor::new(advisor_model.clone(), &EscalationPolicy::default());
    let cfg = config();
    let secrets = Args::new();
    let task = Task {
        planner: Some(&planner),
        gate: Some(&gate),
        advisor: Some(&advisor),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    let report = task.run("open my Groceries note").await;
    assert!(report.is_done(), "{report:#?}");
    assert_eq!(r.sim.selected_title().as_deref(), Some("Groceries"));
    // Checked twice: refused, then confirmed.
    assert_eq!(report.checks.len(), 2);
    assert!((report.checks[0].p_done.unwrap() - 0.1).abs() < 1e-9);
    assert!(report.checks[1].p_done.unwrap() > 0.5);
    assert_eq!(decider.asked().len(), 2);
    let q = &decider.asked()[0].question;
    assert!(
        q.context.contains("Goal: open my Groceries note"),
        "{}",
        q.context
    );
    // The advisor was asked once, and the planner heard it.
    assert_eq!(report.advice.len(), 1);
    assert_eq!(advisor_model.requests().len(), 1);
    let second = last_user_text(&planner.requests()[1]);
    assert!(
        second.contains("does not show the task done (it gives it 10%)"),
        "{second}"
    );
    assert!(
        second.contains("Advice from a second model, because it said the goal was reached"),
        "{second}"
    );
    assert!(
        second.contains("Press Return in the search field"),
        "{second}"
    );
    assert_eq!(report.usage.advisor_calls, 1);
    assert_eq!(report.usage.gate_calls, 2);
    assert!(report.usage.advisor_tokens > 0);
    // The advisor was told what was tried, never what was typed.
    let asked = last_user_text(&advisor_model.requests()[0]);
    let tried = asked
        .split("What it tried, oldest first:\n")
        .nth(1)
        .and_then(|t| t.split("\n\n").next())
        .unwrap_or_else(|| panic!("{asked}"));
    assert!(tried.contains("turn 1: type 9 characters: done"), "{tried}");
    assert!(!tried.contains("Groceries"), "{tried}");
}

#[tokio::test(start_paused = true)]
async fn the_same_failure_wakes_the_advisor_once_then_the_task_stops() {
    let r = ready().await;
    let missing = "{\"op\": \"press\", \"target\": {\"label\": \"Archive\", \"role\": \"button\"}}";
    let planner = ScriptedPlanner::replies("planner", [missing; 6]);
    let advisor_model = Arc::new(ScriptedPlanner::replies(
        "advisor-model",
        ["There is no Archive button: use the File menu."],
    ));
    let policy = EscalationPolicy {
        max_calls: 1,
        ..EscalationPolicy::default()
    };
    let advisor = Advisor::new(advisor_model.clone(), &policy);
    let cfg = TaskConfig {
        escalation: policy,
        ..config()
    };
    let secrets = Args::new();
    let task = Task {
        planner: Some(&planner),
        advisor: Some(&advisor),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    let report = task.run("archive the note").await;
    // Failures 1 and 2: advice. 3 and 4: the budget is spent.
    match &report.outcome {
        TaskOutcome::Stuck { reason } => {
            assert_eq!(reason, "acting on Archive failed 2 times in a row");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(planner.requests().len(), 4);
    assert_eq!(advisor_model.requests().len(), 1);
    let asked = last_user_text(&advisor_model.requests()[0]);
    assert!(asked.contains("turn 2: press “Archive”: failed"), "{asked}");
}

/// Whoever plans it, a model or a task saved earlier: if the request says not to
/// send something, what does so asks first.
#[tokio::test(start_paused = true)]
async fn a_request_not_to_send_something_asks_before_what_does() {
    let (_dir, store) = store();
    let cfg = TaskConfig {
        record: Some(String::new()),
        ..config()
    };
    let secrets = Args::new();
    let run = async |planner: ScriptedPlanner, gate: Arc<dyn ConfirmationGate>, request: &str| {
        let r = rig(gate);
        r.wait_frames(2).await;
        let task = Task {
            planner: Some(&planner),
            store: Some(&store),
            ..Task::new(&r.engine, &cfg, &secrets)
        };
        let outcome = task.run(request).await.outcome;
        let is_share = |l: &SimLog| matches!(l, SimLog::Pressed { label, .. } if label == "Share");
        (outcome, r.sim.log().iter().any(is_share))
    };
    let model = || {
        let shares = r#"{"op": "press", "target": {"label": "Share", "role": "button"}}"#;
        ScriptedPlanner::replies("planner", [shares, "Done: it is open"])
    };
    let nobody = || Arc::new(DenyAllGate);
    let (outcome, shared) = run(model(), nobody(), "show who can see the note").await;
    assert!(matches!(outcome, TaskOutcome::Done { .. }), "{outcome:?}");
    assert!(shared);
    let held = "show who can see the note, but don't share it yet";
    let (outcome, shared) = run(model(), nobody(), held).await;
    assert!(matches!(outcome, TaskOutcome::Denied { .. }), "{outcome:?}");
    assert!(!shared);
    // Once it was approved, it is saved. It needs no model then, but asks.
    let approves = Arc::new(ScriptedGate::new([Scripted::Approve]));
    let (outcome, shared) = run(model(), approves, held).await;
    assert!(matches!(outcome, TaskOutcome::Done { .. }), "{outcome:?}");
    assert!(shared);
    let (outcome, shared) = run(no_planner(), nobody(), held).await;
    assert!(matches!(outcome, TaskOutcome::Denied { .. }), "{outcome:?}");
    assert!(!shared);
}

#[tokio::test(start_paused = true)]
async fn a_declined_step_ends_the_task_without_another_plan() {
    let r = ready().await;
    let planner = ScriptedPlanner::replies(
        "planner",
        [
            concat!(
                r#"{"op": "press", "target": {"label": "Share", "role": "button"}}"#,
                "\n",
                r#"{"op": "wait_for", "any": [{"element_exists": {"label": "Send", "role": "button"}}], "timeout_ms": 1500}"#,
                "\n",
                r#"{"op": "press", "target": {"label": "Send", "role": "button"}}"#,
            ),
            "{\"op\": \"key\", \"combo\": \"cmd+return\"}",
        ],
    );
    let cfg = config();
    let secrets = Args::new();
    let task = Task {
        planner: Some(&planner),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    let report = task.run("send the groceries note").await;
    assert_eq!(
        report.outcome,
        TaskOutcome::Denied { turn: 1, step: 2 },
        "{}",
        serde_json::to_string_pretty(&report).unwrap()
    );
    // The planner is not asked to find another way.
    assert_eq!(planner.requests().len(), 1);
    assert!(
        !r.sim
            .log()
            .iter()
            .any(|l| matches!(l, SimLog::MessageSent(_)))
    );
}

#[tokio::test(start_paused = true)]
async fn a_question_goes_to_the_user_and_a_stop_ends_the_task() {
    let r = ready().await;
    let planner = ScriptedPlanner::replies(
        "planner",
        ["Question: which of your three Q4 notes do you mean?"],
    );
    let cfg = config();
    let secrets = Args::new();
    let task = Task {
        planner: Some(&planner),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    assert_eq!(
        task.run("open the Q4 note").await.outcome,
        TaskOutcome::NeedsUser {
            question: "which of your three Q4 notes do you mean?".into()
        }
    );

    // Stopped before it starts: nothing is asked or done.
    let planner = no_planner();
    let stop = TaskStop::new();
    stop.stop(AbortCause::ClientRequest);
    let task = Task {
        planner: Some(&planner),
        stop,
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    assert_eq!(
        task.run("open the Q4 note").await.outcome,
        TaskOutcome::Stopped {
            cause: AbortCause::ClientRequest
        }
    );
    assert!(planner.requests().is_empty());

    // With no planner and no playbook, there is nothing to do it with.
    let task = Task::new(&r.engine, &cfg, &secrets);
    assert!(matches!(
        task.run("open the Q4 note").await.outcome,
        TaskOutcome::GaveUp { .. }
    ));
}

#[tokio::test(start_paused = true)]
async fn a_reply_that_breaks_off_or_says_nothing_is_never_a_done() {
    let r = ready().await;
    let planner = ScriptedPlanner::replies(
        "planner",
        [
            // Not an action: nothing runs, and the planner hears why.
            "{\"op\": \"fly\", \"to\": \"the moon\"}",
            // Nothing at all.
            "",
            "Done: nothing was needed",
        ],
    );
    let cfg = config();
    let secrets = Args::new();
    let task = Task {
        planner: Some(&planner),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    let report = task.run("tidy the notes").await;
    assert_eq!(
        report.outcome,
        TaskOutcome::Done {
            summary: "nothing was needed".into()
        },
        "{report:#?}"
    );
    let reqs = planner.requests();
    assert_eq!(reqs.len(), 3);
    let second = last_user_text(&reqs[1]);
    assert!(
        second.contains("Your reply could not be read after 0 actions"),
        "{second}"
    );
    let third = last_user_text(&reqs[2]);
    assert!(
        third.contains("Your reply had no actions and no answer"),
        "{third}"
    );
    assert!(report.turns[0].error.is_some());
}

#[tokio::test(start_paused = true)]
async fn a_reply_cut_off_before_any_action_or_with_no_words_is_never_a_done() {
    let r = ready().await;
    let planner = ScriptedPlanner::replies(
        "planner",
        [
            // Prose, cut off at the output limit before its first action.
            "I need to open System Settings first, then find the",
            // An empty plan.
            "```json\n[]\n```\n",
            // A claim cut short is still a claim.
            "Done: nothing was needed, as the notes were tidy alr",
        ],
    )
    .stopping([
        StopReason::MaxTokens,
        StopReason::Done,
        StopReason::MaxTokens,
    ]);
    let cfg = config();
    let secrets = Args::new();
    let task = Task {
        planner: Some(&planner),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    let report = task.run("tidy the notes").await;
    assert_eq!(
        report.outcome,
        TaskOutcome::Done {
            summary: "nothing was needed, as the notes were tidy alr".into()
        },
        "{report:#?}"
    );
    let reqs = planner.requests();
    assert_eq!(reqs.len(), 3);
    let second = last_user_text(&reqs[1]);
    assert!(
        second.contains("Your reply was cut off before any action"),
        "{second}"
    );
    let third = last_user_text(&reqs[2]);
    assert!(
        third.contains("Your reply had no actions and no answer"),
        "{third}"
    );

    // A question cut short is put to nobody: the planner asks again.
    let planner = ScriptedPlanner::replies(
        "planner",
        ["Question: which of the two acc", "Question: which account?"],
    )
    .stopping([StopReason::MaxTokens]);
    let task = Task {
        planner: Some(&planner),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    assert_eq!(
        task.run("tidy the notes").await.outcome,
        TaskOutcome::NeedsUser {
            question: "which account?".into()
        }
    );
}

/// A model that never answers, and says when it is asked: an advisor or a
/// decision gate whose server has hung.
#[derive(Default)]
struct Silent(Notify);

impl Planner for Silent {
    fn name(&self) -> &'static str {
        "silent"
    }
    fn model(&self) -> &str {
        "silent"
    }
    fn plan<'a>(&'a self, _: &'a PlanRequest) -> PlanFuture<'a> {
        self.0.notify_one();
        Box::pin(std::future::pending())
    }
}

impl Decider for Silent {
    fn model(&self) -> &str {
        "silent"
    }
    fn decide<'a>(&'a self, _: &'a Question, _: Option<&'a MaskedFrame>) -> DecideFuture<'a> {
        self.0.notify_one();
        Box::pin(std::future::pending())
    }
}

/// Long past any stop (tokio's paused clock: no real wait).
const STOPPED_WITHIN: Duration = Duration::from_secs(10);

#[tokio::test(start_paused = true)]
async fn a_stop_never_waits_for_the_advisor_or_the_done_gate() {
    let r = ready().await;
    let cfg = config();
    let secrets = Args::new();

    // Stopped while the gate checks a "done": stopped, not done.
    let silent = Arc::new(Silent::default());
    let gate = DecisionGate::new(silent.clone(), Calibration::default());
    let planner = ScriptedPlanner::replies("planner", ["Done: it was already tidy"]);
    let stop = TaskStop::new();
    let task = Task {
        planner: Some(&planner),
        gate: Some(&gate),
        stop: stop.clone(),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    let stopping = async {
        silent.0.notified().await;
        stop.stop(AbortCause::ClientRequest);
    };
    let (report, ()) = tokio::time::timeout(STOPPED_WITHIN, async {
        tokio::join!(task.run("tidy up"), stopping)
    })
    .await
    .expect("the stop ended the task while the gate was asked");
    assert_eq!(
        report.outcome,
        TaskOutcome::Stopped {
            cause: AbortCause::ClientRequest
        }
    );

    // Stopped by the menu's Stop while the advisor is asked (the gate does
    // not see the "done"): by that name.
    let (_, gate) = judge(0.1, 0.1);
    let silent = Arc::new(Silent::default());
    let advisor = Advisor::new(silent.clone(), &EscalationPolicy::default());
    let planner = ScriptedPlanner::replies("planner", ["Done: it was already tidy"]);
    let task = Task {
        planner: Some(&planner),
        gate: Some(&gate),
        advisor: Some(&advisor),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    let stopping = async {
        silent.0.notified().await;
        r.engine.kill_switch().panic(AbortCause::PanicHotkey);
    };
    let (report, ()) = tokio::time::timeout(STOPPED_WITHIN, async {
        tokio::join!(task.run("tidy up"), stopping)
    })
    .await
    .expect("the stop ended the task while the advisor was asked");
    assert_eq!(
        report.outcome,
        TaskOutcome::Stopped {
            cause: AbortCause::PanicHotkey
        }
    );

    // Latched before the task starts: by the switch's cause too, not as
    // Esc×2.
    let planner = no_planner();
    let task = Task {
        planner: Some(&planner),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    assert_eq!(
        task.run("tidy up").await.outcome,
        TaskOutcome::Stopped {
            cause: AbortCause::PanicHotkey
        }
    );
    assert!(planner.requests().is_empty());
}

#[tokio::test(start_paused = true)]
async fn esc_esc_while_the_planner_writes_ends_the_task() {
    let r = ready().await;
    // The engine's kill switch trips before the plan is read.
    r.engine.kill_switch().panic(AbortCause::DoubleEscape);
    let planner = ScriptedPlanner::replies(
        "planner",
        ["{\"op\": \"press\", \"target\": {\"label\": \"Share\", \"role\": \"button\"}}"],
    );
    let cfg = config();
    let secrets = Args::new();
    let task = Task {
        planner: Some(&planner),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    assert_eq!(
        task.run("share the note").await.outcome,
        TaskOutcome::Stopped {
            cause: AbortCause::DoubleEscape
        }
    );
    assert!(
        planner.requests().is_empty(),
        "a latched engine is not planned for"
    );
    assert!(!r.sim.sheet_open());
}

// ------------------------------------------------- the short prompt

/// The number of the element whose line in a compact prompt starts with
/// `what` (`row "Groceries"`).
fn number_of(prompt: &str, what: &str) -> Option<usize> {
    prompt.lines().find_map(|l| {
        let (n, rest) = l.split_once(' ')?;
        rest.starts_with(what).then(|| n.parse().ok())?
    })
}

#[tokio::test(start_paused = true)]
async fn a_small_model_works_from_a_short_prompt_and_one_step_per_line() {
    let (_dir, store) = store();
    let cfg = TaskConfig {
        record: Some(String::new()),
        ..config()
    };
    let r = ready().await;
    // What a small model would do, from nothing but the text it gets.
    let small = Arc::new(ScriptedPlanner::new("small", |req| {
        let text = last_user_text(req);
        assert_eq!(req.turns.len(), 1, "each prompt stands alone");
        let turn = text.matches("\n- ").count();
        Ok(match turn {
            // It counts wrong, but names what it wants.
            0 => "press 999 \"Trip ideas\"\nnote \"it was there\"".into(),
            1.. if !text.contains("set \"Search\"") => {
                let n = number_of(&text, "search_field \"Search\"").expect("a search field");
                format!("set {n} \"Search\" = \"Groceries\"\nkey Return\n")
            }
            _ => match number_of(&text, "row \"Groceries\"") {
                Some(n) if !text.contains("press \"Groceries\"") => {
                    format!("press {n} \"Groceries\"")
                }
                _ => "done The Groceries note is open.".into(),
            },
        })
    }));
    let planner = CompactPlanner::new(small.clone());
    let secrets = Args::new();
    let task = Task {
        planner: Some(&planner),
        store: Some(&store),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    let report = task.run("open my Groceries note").await;
    let prompts: Vec<String> = small.requests().iter().map(last_user_text).collect();
    assert_eq!(
        report.outcome,
        TaskOutcome::Done {
            summary: "The Groceries note is open.".into()
        },
        "{report:#?}\n{}",
        prompts.join("\n\n")
    );
    assert_eq!(r.sim.selected_title().as_deref(), Some("Groceries"));
    // The history tells each step in the model's own words.
    let last = prompts.last().unwrap();
    for line in [
        "- note \"it was there\"\n- press \"Trip ideas\"\n",
        "- set \"Search\" = \"Groceries\"\n- key Return\n",
        // The search had opened it, and it was open at first.
        "- press \"Groceries\" -> nothing changed\nHint: You were here before. From here you did: press \"Trip ideas\".\nScreen: ",
    ] {
        assert!(last.contains(line), "{line:?} is not in\n{last}");
    }
    // It stays small however long the task runs.
    assert!(last.len() < 3000, "{} bytes", last.len());
    // What it did is kept like any other planner's work.
    assert!(
        matches!(report.saved, Some(Saved::Recorded { .. })),
        "{:?}",
        report.saved
    );
}

/// What a small model pressed twice on a screen that is there once more is
/// not on it the third time, so it does not go to and fro until the end.
#[tokio::test(start_paused = true)]
async fn a_small_model_that_goes_to_and_fro_has_to_try_something_else() {
    let r = ready().await;
    let small = Arc::new(ScriptedPlanner::new("small", |req| {
        let text = last_user_text(req);
        let (groceries, trip) = ("row \"Groceries\"", "row \"Trip ideas\"");
        let is_open = text.contains("\"Notes — Groceries\"");
        let (name, row) = if is_open {
            ("Trip ideas", trip)
        } else {
            ("Groceries", groceries)
        };
        Ok(match number_of(&text, row) {
            Some(n) => format!("press {n} \"{name}\""),
            None => "done There is nothing else to open.".into(),
        })
    }));
    let planner = CompactPlanner::new(small.clone());
    let cfg = config();
    let secrets = Args::new();
    let task = Task {
        planner: Some(&planner),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    let report = task.run("find the recipe").await;
    let prompts: Vec<String> = small.requests().iter().map(last_user_text).collect();
    assert!(report.is_done(), "{report:#?}\n{}", prompts.join("\n\n"));
    assert_eq!(prompts.len(), 5, "{}", prompts.join("\n\n"));
    // It is at the note that was open first, for the third time.
    for (row, there) in [("row \"Trip ideas\"", false), ("row \"Groceries\"", true)] {
        assert!(number_of(&prompts[2], row).is_some(), "{}", prompts[2]);
        let now = number_of(&prompts[4], row).is_some();
        assert_eq!(now, there, "{}", prompts[4]);
    }
}

/// A person said yes to the deletion, so a small model does not get the button
/// that takes it back, unless that is what it was asked for.
#[tokio::test(start_paused = true)]
async fn a_small_model_does_not_take_back_what_a_person_said_yes_to() {
    for (request, stays_deleted) in [
        ("delete this note", true),
        ("delete this note, then undo that", false),
    ] {
        let sim = SimConfig {
            undoes_deletions: true,
            ..SimConfig::default()
        };
        let approves = Arc::new(ScriptedGate::new([Scripted::Approve]));
        let mut r = Rig::new(sim, EngineConfig::default(), approves);
        r.start_frames();
        r.wait_frames(2).await;
        let all = r.sim.note_titles();
        let small = Arc::new(ScriptedPlanner::new("small", |req| {
            let text = last_user_text(req);
            let deleted = text.contains("press \"Delete\"");
            let button = if deleted { "Undo" } else { "Delete" };
            let there = number_of(&text, &format!("button \"{button}\""));
            Ok(match there.filter(|_| !text.contains("press \"Undo\"")) {
                Some(n) => format!("press {n} \"{button}\""),
                None => "done That is done.".into(),
            })
        }));
        let planner = CompactPlanner::new(small.clone());
        let (cfg, secrets) = (config(), Args::new());
        let task = Task {
            planner: Some(&planner),
            ..Task::new(&r.engine, &cfg, &secrets)
        };
        let report = task.run(request).await;
        let prompts: Vec<String> = small.requests().iter().map(last_user_text).collect();
        let prompts = prompts.join("\n\n");
        assert!(report.is_done(), "{report:#?}\n{prompts}");
        assert!(prompts.contains("\"Deleted 1 note\""), "{prompts}");
        let left = r.sim.note_titles().len();
        let want = all.len() - usize::from(stays_deleted);
        assert_eq!(left, want, "{request}\n{prompts}");
    }
}

/// At the end of a page there is nothing more to scroll to. A small model that
/// goes on all the same is asked for something else, and is not given up.
#[tokio::test(start_paused = true)]
async fn a_small_model_that_scrolls_on_at_the_end_is_asked_for_something_else() {
    let r = ready().await;
    let small = Arc::new(ScriptedPlanner::new("small", |req| {
        let text = last_user_text(req);
        let open = text.contains("\"Notes — Trip ideas\"");
        Ok(
            match (&req.grammar, number_of(&text, "row \"Trip ideas\"")) {
                (None, _) if open => "done It is open.".into(),
                (Some(_), Some(n)) => format!("press {n} \"Trip ideas\""),
                _ => "scroll down".into(),
            },
        )
    }));
    let planner = CompactPlanner::new(small.clone());
    let cfg = config();
    let secrets = Args::new();
    let task = Task {
        planner: Some(&planner),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    let report = task.run("find the trip").await;
    let asked = small.requests();
    let prompts: Vec<String> = asked.iter().map(last_user_text).collect();
    assert!(report.is_done(), "{report:#?}\n{}", prompts.join("\n\n"));
    let more: Vec<bool> = asked.iter().map(|r| r.grammar.is_some()).collect();
    assert_eq!(
        more,
        [false, false, true, false],
        "{}",
        prompts.join("\n\n")
    );
    let line = "- scroll down -> nothing changed\n";
    assert!(prompts[1].contains(line), "{}", prompts[1]);
    assert_eq!(prompts[1], prompts[2]);
}

/// A small model does what it did before when it sees what it saw before.
/// So it is told that nothing changed, and what to try where that is plain.
#[tokio::test(start_paused = true)]
async fn a_small_model_is_told_that_nothing_changed_and_stopped_when_it_goes_on() {
    let r = ready().await;
    let small = Arc::new(ScriptedPlanner::new("small", |req| {
        let n = number_of(&last_user_text(req), "row \"Groceries\"").expect("a row");
        Ok(format!("press {n} \"Groceries\""))
    }));
    let planner = CompactPlanner::new(small.clone());
    let cfg = config();
    let secrets = Args::new();
    let task = Task {
        planner: Some(&planner),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    let report = task.run("open my Groceries note").await;
    let TaskOutcome::Stuck { reason } = &report.outcome else {
        panic!("{report:#?}")
    };
    assert_eq!(
        reason,
        "it tried the same thing 3 times, and nothing came of it"
    );
    // The note was selected before. After one press it may be what was
    // wanted, after two something else is.
    let prompts: Vec<String> = small.requests().iter().map(last_user_text).collect();
    assert_eq!(prompts.len(), 3);
    let line = "- press \"Groceries\" -> nothing changed\n";
    assert!(
        prompts[1].contains(&format!("Did:\n{line}Screen: ")),
        "{}",
        prompts[1]
    );
    let told = format!("Did:\n{line}{line}Hint: Double-click “Groceries”.\nScreen: ");
    assert!(prompts[2].contains(&told), "{}", prompts[2]);
}

/// Many apps show nothing when they save, so once is well. A small model
/// saved a text fourteen times that it was to change.
#[tokio::test(start_paused = true)]
async fn a_small_model_that_saves_again_and_again_is_stopped() {
    let r = ready().await;
    let small = Arc::new(ScriptedPlanner::new("small", |_| Ok("key cmd+s".into())));
    let planner = CompactPlanner::new(small.clone());
    let cfg = config();
    let secrets = Args::new();
    let task = Task {
        planner: Some(&planner),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    let report = task.run("change it and save it").await;
    let reason = "it tried the same thing 3 times, and nothing came of it".into();
    assert_eq!(report.outcome, TaskOutcome::Stuck { reason }, "{report:#?}");
    let last = last_user_text(small.requests().last().unwrap());
    let (once, again) = ("- key cmd+s\n", "- key cmd+s -> nothing changed\n");
    let told = format!("Did:\n{once}{again}{again}Screen: ");
    assert!(last.contains(&told), "{last}");
}

/// What an app can do is often in none of its windows. A small model is shown
/// the commands of the closed menus that have to do with the request.
#[tokio::test(start_paused = true)]
async fn a_small_model_is_shown_the_menu_commands_that_fit_and_presses_one() {
    let sim = SimConfig {
        closed_menus: true,
        ..SimConfig::default()
    };
    let mut r = Rig::new(sim, EngineConfig::default(), Arc::new(DenyAllGate));
    r.start_frames();
    r.wait_frames(2).await;
    r.engine.observe().await.unwrap();
    let search = Batch {
        id: None,
        mode: ExecMode::Background,
        actions: vec![Action::SetValue {
            target: Target::label("Search"),
            value: "Groceries".into(),
        }],
    };
    assert!(r.engine.run_batch(search, None, None).await.is_completed());
    let small = Arc::new(ScriptedPlanner::new("small", |req| {
        let text = last_user_text(req);
        if text.contains("menu_item \"Clear Search\" disabled") {
            return Ok("done All notes are listed again.".into());
        }
        let n = number_of(&text, "menu_item \"Clear Search\"").expect("the command");
        Ok(format!("press {n} \"Clear Search\""))
    }));
    let planner = CompactPlanner::new(small.clone());
    let cfg = config();
    let secrets = Args::new();
    let task = Task {
        planner: Some(&planner),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    let report = task.run("clear the search").await;
    let prompts: Vec<String> = small.requests().iter().map(last_user_text).collect();
    assert!(report.is_done(), "{report:#?}\n{}", prompts.join("\n\n"));
    assert_eq!(prompts.len(), 2);
    assert!(r.sim.query().is_empty() && r.sim.visible_rows().len() > 1);
    // They come last, and only what has to do with it does.
    let screen: Vec<&str> = prompts[0].lines().collect();
    let last = &screen[screen.len() - 2..];
    assert!(last[0].ends_with(" menu \"Edit\""), "{last:?}");
    assert!(last[1].ends_with(" menu_item \"Clear Search\""), "{last:?}");
    assert!(!prompts[0].contains("menu_item \"New Note\""));
    // The pointer had no part in it, and later looks do not list them.
    let mouse = |l: &SimLog| matches!(l, SimLog::Mouse(_));
    assert!(!r.sim.log().iter().any(mouse));
    let after = r.engine.observe().await.unwrap().to_compact_text();
    assert!(!after.contains("menu"), "{after}");
}

/// An app takes a press at once and shows what came of it later. Whoever
/// looks in between sees the old screen, and does the same thing again.
#[tokio::test(start_paused = true)]
async fn the_next_plan_is_made_for_what_a_slow_app_shows_in_the_end() {
    let sim = SimConfig {
        app_reaction: Duration::from_millis(250),
        ..SimConfig::default()
    };
    let mut r = Rig::new(sim, EngineConfig::default(), Arc::new(DenyAllGate));
    r.start_frames();
    r.wait_frames(2).await;
    let small = Arc::new(ScriptedPlanner::new("small", |req| {
        let text = last_user_text(req);
        Ok(match number_of(&text, "row \"Trip ideas\"") {
            Some(n) if !text.contains("Did:") => format!("press {n} \"Trip ideas\""),
            _ => "done The Trip ideas note is open.".into(),
        })
    }));
    let planner = CompactPlanner::new(small.clone());
    let cfg = config();
    let secrets = Args::new();
    let task = Task {
        planner: Some(&planner),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    let report = task.run("open my Trip ideas note").await;
    assert!(report.is_done(), "{report:#?}");
    let prompts: Vec<String> = small.requests().iter().map(last_user_text).collect();
    let open = "\"Notes — Trip ideas\"\n";
    assert!(!prompts[0].contains(open), "{}", prompts[0]);
    assert!(prompts[1].contains(open), "{}", prompts[1]);
    assert!(!prompts[1].contains("nothing changed"), "{}", prompts[1]);
}

/// "Tomorrow" means nothing to a model that does not know the date.
#[tokio::test(start_paused = true)]
async fn a_planner_is_told_what_day_it_is() {
    let r = ready().await;
    let cfg = config();
    let secrets = Args::new();
    let small = Arc::new(ScriptedPlanner::replies("small", ["done Nothing to do."]));
    let planner = CompactPlanner::new(small.clone());
    let task = Task {
        planner: Some(&planner),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    assert!(task.run("what day is it?").await.is_done());
    let prompt = last_user_text(&small.requests()[0]);
    assert!(
        prompt.contains("\nToday: Thursday, December 24, 2026\n"),
        "{prompt}"
    );

    let large = ScriptedPlanner::replies("large", ["Done: it is Thursday"]);
    let task = Task {
        planner: Some(&large),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    assert!(task.run("what day is it?").await.is_done());
    let first = last_user_text(&large.requests()[0]);
    let told = format!("Task: what day is it?\nSystem: {OS}\nToday: Thursday, December 24, 2026\n");
    assert!(first.starts_with(&told), "{first}");
}

/// Which apps there are, a planner learns when it asks for one there is not.
#[tokio::test(start_paused = true)]
async fn a_small_model_that_asks_for_a_missing_app_sees_the_ones_there_are() {
    let r = ready().await;
    let small = Arc::new(ScriptedPlanner::replies(
        "small",
        ["open \"Evernote\"", "open \"Notes\"", "done Notes is open."],
    ));
    let planner = CompactPlanner::new(small.clone());
    let cfg = config();
    let secrets = Args::new();
    let task = Task {
        planner: Some(&planner),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    let report = task.run("open my notes").await;
    assert!(report.is_done(), "{report:#?}");
    let prompts: Vec<String> = small.requests().iter().map(last_user_text).collect();
    let told = "Installed: Notes, Terminal\nDid:\n- open \"Evernote\" -> failed: no app has \
                that name\n";
    assert!(prompts[1].contains(told), "{}", prompts[1]);
    assert!(!prompts[0].contains("Installed:"), "{}", prompts[0]);
    assert!(!prompts[2].contains("Installed:"), "{}", prompts[2]);
}

/// The desktop may know the app by another name than the one asked for. The
/// history gives the one that is on the screen.
#[tokio::test(start_paused = true)]
async fn a_small_model_reads_an_app_it_opened_by_the_name_it_has_here() {
    let r = ready().await;
    let small = Arc::new(ScriptedPlanner::replies(
        "small",
        ["open \"Sticky Notes\"", "done Notes is open."],
    ));
    let planner = CompactPlanner::new(small.clone());
    let cfg = config();
    let secrets = Args::new();
    let task = Task {
        planner: Some(&planner),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    let report = task.run("open my sticky notes").await;
    assert!(report.is_done(), "{report:#?}");
    let last = last_user_text(small.requests().last().unwrap());
    assert!(last.contains("Did:\n- open \"Notes Fixture\""), "{last}");
    assert!(last.contains("\nScreen: \"Notes Fixture\""), "{last}");
}

/// Each turn changes the screen, so nothing looks wrong with one.
#[tokio::test(start_paused = true)]
async fn a_small_model_that_goes_round_in_circles_is_stopped() {
    let r = ready().await;
    let small = Arc::new(ScriptedPlanner::new("small", |req| {
        let text = last_user_text(req);
        let n = number_of(&text, "search_field \"Search\"").expect("a search field");
        let what = ["Groceries", "Trip"][text.matches("\n- key").count() % 2];
        Ok(format!("set {n} \"Search\" = \"{what}\"\nkey Return"))
    }));
    let planner = CompactPlanner::new(small.clone());
    let cfg = config();
    let secrets = Args::new();
    let task = Task {
        planner: Some(&planner),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    let report = task.run("find it").await;
    let reason = "it did the same steps twice, and was about to do them again".into();
    assert_eq!(report.outcome, TaskOutcome::Stuck { reason }, "{report:#?}");
    // Twice each, and the fifth was not done.
    assert_eq!(small.requests().len(), 5);
    assert_eq!(report.turns.last().unwrap().actions, 0);
}

/// It went back from a wrong turn and took it again: its history did not tell
/// it that it was where it had started.
#[tokio::test(start_paused = true)]
async fn a_small_model_is_told_when_it_was_here_before() {
    let r = ready().await;
    // Opens one note after the other until it is told that it was there.
    let small = Arc::new(ScriptedPlanner::new("small", |req| {
        let text = last_user_text(req);
        if text.contains("Hint: You were here before.") {
            return Ok("done It is in neither of them.".into());
        }
        let next = match text.contains("\"Notes — Trip ideas\"\n") {
            true => "Groceries",
            false => "Trip ideas",
        };
        let n = number_of(&text, &format!("row \"{next}\"")).expect("a row");
        Ok(format!("press {n} \"{next}\""))
    }));
    let planner = CompactPlanner::new(small.clone());
    let cfg = config();
    let secrets = Args::new();
    let task = Task {
        planner: Some(&planner),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    let report = task.run("which note has the phone number?").await;
    assert!(report.is_done(), "{report:#?}");
    let prompts: Vec<String> = small.requests().iter().map(last_user_text).collect();
    assert_eq!(prompts.len(), 3, "{}", prompts.join("\n\n"));
    let told = "Did:\n- press \"Trip ideas\"\n- press \"Groceries\"\nHint: You were here before. From here you did: press \"Trip ideas\".\nScreen: ";
    assert!(prompts[2].contains(told), "{}", prompts[2]);
}

/// The app itself opened the days of a form, and when the form was there again, a
/// small model read that it had been here before and had done so.
#[tokio::test(start_paused = true)]
async fn what_was_done_without_the_model_is_not_told_as_its_own() {
    for (unasked, told) in [(0..0, true), (0..1, false)] {
        let r = ready().await;
        let press = |row| format!(r#"{{"op":"press","target":{{"label":"{row}","role":"row"}}}}"#);
        let replies = [press("Trip ideas"), press("Groceries"), "Done: no".into()];
        let planner = ScriptedPlanner::replies("planner", replies).unasked(unasked);
        let cfg = config();
        let secrets = Args::new();
        let task = Task {
            planner: Some(&planner),
            ..Task::new(&r.engine, &cfg, &secrets)
        };
        let report = task.run("which note has the phone number?").await;
        assert!(report.is_done(), "{report:#?}");
        let prompts: Vec<String> = planner.requests().iter().map(last_user_text).collect();
        assert_eq!(prompts.len(), 3);
        let here = "You were here before. From here you did: press \"Trip ideas\".";
        assert_eq!(prompts[2].contains(here), told, "{}", prompts[2]);
    }
}

/// The pages of a month are turned without asking the model, so that takes
/// none of its turns.
#[tokio::test(start_paused = true)]
async fn a_turn_that_asks_no_model_is_extra() {
    for (unasked, done) in [(1..5, true), (1..4, false)] {
        let r = ready().await;
        let keys = ["down", "up", "down", "up", "down"];
        let steps = keys.map(|k| format!(r#"{{"op":"key","combo":"{k}"}}"#));
        let replies = steps.into_iter().chain(["Done: it is there".into()]);
        let planner = ScriptedPlanner::replies("planner", replies).unasked(unasked);
        let cfg = TaskConfig {
            max_turns: Some(2),
            ..config()
        };
        let secrets = Args::new();
        let task = Task {
            planner: Some(&planner),
            ..Task::new(&r.engine, &cfg, &secrets)
        };
        let report = task.run("look for it").await;
        let is_done = matches!(report.outcome, TaskOutcome::Done { .. });
        assert_eq!(is_done, done, "{report:#?}");
        let of_the_model = |t: &&TurnReport| t.model.is_some();
        assert_eq!(report.turns.iter().filter(of_the_model).count(), 2);
        assert_eq!(report.usage.planner_calls, 2);
    }
}

/// It said that it was done, and the text was not saved. What to do then
/// needs no model.
#[tokio::test(start_paused = true)]
async fn what_was_to_be_saved_is_saved_before_it_is_done() {
    let r = ready().await;
    let small = Arc::new(ScriptedPlanner::new("small", |req| {
        let text = last_user_text(req);
        let n = number_of(&text, "search_field \"Search\"").expect("a search field");
        Ok(match text.contains("\n- set") {
            false => format!("set {n} \"Search\" = \"Groceries\""),
            true => "done Groceries is in it.".into(),
        })
    }));
    let planner = CompactPlanner::new(small.clone());
    let cfg = config();
    let secrets = Args::new();
    let task = Task {
        planner: Some(&planner),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    let report = task.run("write Groceries there and save it").await;
    let summary = "Groceries is in it.".into();
    assert_eq!(report.outcome, TaskOutcome::Done { summary }, "{report:#?}");
    // Written, "done", (saved), done.
    let asked = small.requests();
    assert_eq!(asked.len(), 3);
    assert_eq!(report.turns.len(), 4);
    let last = last_user_text(&asked[2]);
    let keys = if cfg!(target_os = "macos") {
        "cmd+s"
    } else {
        "ctrl+s"
    };
    let did = format!("= \"Groceries\"\n- key {keys}\n");
    assert!(last.contains(&did), "{last}");
}

/// It hears that it gave up what it had filled in, and says again that it is
/// done. Then the user must not read only that.
#[tokio::test(start_paused = true)]
async fn what_a_small_model_says_against_the_screen_is_not_the_last_word() {
    let r = ready().await;
    let small = Arc::new(ScriptedPlanner::new("small", |req| {
        let text = last_user_text(req);
        let press = |what: &str| {
            let n = number_of(&text, &format!("button \"{what}\""));
            format!("press {} \"{what}\"", n.expect("the button"))
        };
        Ok(if text.contains("\n- press \"Cancel\"") {
            "done Anna has it.".into()
        } else if text.contains("\n- set") {
            press("Cancel")
        } else if text.contains("\n- press \"Share\"") {
            let n = number_of(&text, "text_area \"Note body\"").expect("the note");
            format!("set {n} \"Note body\" = \"Buy milk\"")
        } else {
            press("Share")
        })
    }));
    let planner = CompactPlanner::new(small.clone());
    let cfg = config();
    let secrets = Args::new();
    let task = Task {
        planner: Some(&planner),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    let report = task.run("write Buy milk for Anna").await;
    let want = TaskOutcome::Unconfirmed {
        summary: "Anna has it.".into(),
        p_done: Some(0.0),
    };
    assert_eq!(report.outcome, want, "{report:#?}");
    let last = last_user_text(small.requests().last().expect("a question"));
    let heard = "- done -> failed: the screen does not show it\n";
    assert!(last.contains(heard), "{last}");
}

#[tokio::test(start_paused = true)]
async fn a_small_model_that_repeats_a_step_that_failed_is_stopped() {
    let r = ready().await;
    let small = Arc::new(ScriptedPlanner::new("small", |_| {
        Ok("press 0 \"No such button\"\nkey Return".into())
    }));
    let planner = CompactPlanner::new(small.clone());
    let cfg = config();
    let secrets = Args::new();
    let task = Task {
        planner: Some(&planner),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    let report = task.run("open it").await;
    assert_eq!(
        report.outcome,
        TaskOutcome::Stuck {
            reason: "it tried the same thing 3 times, and nothing came of it".into()
        },
    );
    assert_eq!(small.requests().len(), 3);
}

#[tokio::test(start_paused = true)]
async fn a_small_model_hears_why_a_step_failed_and_that_it_was_not_done() {
    let r = ready().await;
    let small = Arc::new(ScriptedPlanner::replies(
        "small",
        [
            "press 0 \"No such button\"\nkey Return",
            "Let me think.",
            "done All set.",
            "ask Which note do you mean?",
        ],
    ));
    let planner = CompactPlanner::new(small.clone());
    let (_judge, doubt) = judge(0.05, 0.05);
    let cfg = config();
    let secrets = Args::new();
    let task = Task {
        planner: Some(&planner),
        gate: Some(&doubt),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    let report = task.run("open it").await;
    assert_eq!(
        report.outcome,
        TaskOutcome::NeedsUser {
            question: "Which note do you mean?".into()
        },
        "{report:#?}"
    );
    let last = last_user_text(small.requests().last().unwrap());
    let did = "Did:\n- press \"No such button\" -> failed: it is not there\n\
               - Let me think. -> failed: not a step\n\
               - done -> failed: the screen does not show it\nScreen: ";
    assert!(last.contains(did), "{last}");
}

/// The steps are named in the terminal, which is a change on the screen for
/// everyone else. The apps are still given time for theirs.
#[tokio::test(start_paused = true)]
async fn a_task_does_not_wait_for_the_lines_it_prints() {
    let run = async |asked_in_terminal: bool| {
        let r = ready().await;
        r.sim.set_front(TERM_PID);
        let planner =
            ScriptedPlanner::replies("large", [r#"{"op":"open_app","name":"Notes Fixture"}"#]);
        let cfg = TaskConfig {
            asked_in_terminal,
            max_turns: Some(1),
            ..config()
        };
        let secrets = Args::new();
        let task = Task {
            planner: Some(&planner),
            ..Task::new(&r.engine, &cfg, &secrets)
        };
        let start = tokio::time::Instant::now();
        let prints = async || -> Duration {
            let mut at = start;
            loop {
                at += Duration::from_millis(50);
                tokio::time::sleep_until(at).await;
                let n = AxNotification::ValueChanged;
                r.engine
                    .router()
                    .ax_notification(ElementSource::Ax, n, None, Some(TERM_PID));
            }
        };
        tokio::select! {
            _ = task.run("open my notes") => start.elapsed(),
            t = prints() => t,
        }
    };
    let (own, other) = (run(true).await, run(false).await);
    assert!(
        own + Duration::from_millis(500) < other,
        "{own:?} {other:?}"
    );
}

/// A small model on a slow computer thinks for a minute. If a box closes in
/// that time, the Return that was for it would open something else.
#[tokio::test(start_paused = true)]
async fn a_key_is_not_sent_when_the_focus_went_elsewhere_while_the_model_thought() {
    for (goes, app) in [(ID_BODY, 0), (ID_SEARCH, 0), (ID_SHELL, TERM_PID)] {
        let r = ready().await;
        r.sim.set_focus(ID_SEARCH);
        let sim = r.sim.clone();
        let small = Arc::new(ScriptedPlanner::new("small", move |req| {
            if last_user_text(req).contains("Did:") {
                return Ok("done It is there.".into());
            }
            if app != 0 {
                sim.set_front(app);
            }
            sim.set_focus(goes);
            Ok("key Return\nkey Tab".into())
        }));
        let planner = CompactPlanner::new(small.clone());
        let cfg = config();
        let secrets = Args::new();
        let task = Task {
            planner: Some(&planner),
            ..Task::new(&r.engine, &cfg, &secrets)
        };
        let report = task.run("look for it").await;
        assert!(report.is_done(), "{report:#?}");
        let log = r.sim.log();
        let keys = log
            .iter()
            .filter(|l| matches!(l, SimLog::Key { down: true, .. }));
        let asked: Vec<String> = small.requests().iter().map(last_user_text).collect();
        if goes == ID_SEARCH {
            assert_eq!(keys.count(), 2);
            assert!(asked[1].contains("- key Return\n"), "{}", asked[1]);
        } else {
            assert_eq!(keys.count(), 0);
            let told = "Did:\n- key Return -> failed: the screen changed\n";
            assert!(asked[1].contains(told), "{}", asked[1]);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn the_terminal_a_request_was_typed_into_is_not_read_to_the_models() {
    // What it shows is the shell's: here, the end of an earlier request.
    let old = "user % The file is now called Shopping.txt.";
    let run = async |asked_in_terminal: bool, first: &str| {
        let r = ready().await;
        r.sim.set_front(TERM_PID);
        r.sim.set_focus(ID_SHELL);
        r.sim.post_text(old, KeyDest::Pid(TERM_PID)).unwrap();
        let small = Arc::new(ScriptedPlanner::replies(
            "small",
            [first.to_string(), "done It is open.".into()],
        ));
        let planner = CompactPlanner::new(small.clone());
        let cfg = TaskConfig {
            asked_in_terminal,
            ..config()
        };
        let secrets = Args::new();
        let task = Task {
            planner: Some(&planner),
            ..Task::new(&r.engine, &cfg, &secrets)
        };
        let report = task.run("open my notes").await;
        assert!(report.is_done(), "{report:#?}");
        let asked: Vec<String> = small.requests().iter().map(last_user_text).collect();
        assert_eq!(asked.len(), 2, "{asked:?}");
        asked
    };
    let notes = r#"open "Notes Fixture""#;
    let asked = run(true, notes).await;
    assert!(
        asked[0].ends_with("Screen: \"Terminal\" \"\""),
        "{}",
        asked[0]
    );
    assert!(asked[1].contains("\"New Note\""), "{}", asked[1]);
    assert!(!asked.concat().contains("Shopping"), "{asked:?}");
    // Asked elsewhere (the command bar), a terminal is an app like others.
    assert!(run(false, notes).await[0].contains("Shopping"));
    // And so is one that a step opened.
    let asked = run(true, r#"open "Terminal""#).await;
    assert!(!asked[0].contains("Shopping"), "{}", asked[0]);
    assert!(asked[1].contains("Shopping"), "{}", asked[1]);

    // A larger model is told why it sees nothing.
    let r = ready().await;
    r.sim.set_front(TERM_PID);
    r.sim.set_focus(ID_SHELL);
    r.sim.post_text(old, KeyDest::Pid(TERM_PID)).unwrap();
    let planner = ScriptedPlanner::replies("large", ["Question: which note?"]);
    let cfg = TaskConfig {
        asked_in_terminal: true,
        ..config()
    };
    let secrets = Args::new();
    let task = Task {
        planner: Some(&planner),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    task.run("open my note").await;
    let said = last_user_text(&planner.requests()[0]);
    assert!(said.contains("The terminal this was asked from"), "{said}");
    assert!(!said.contains("Shopping"), "{said}");
}

/// How often Notes came to the front.
fn notes_came(r: &Rig) -> usize {
    let came = |l: &&SimLog| matches!(l, SimLog::AppActivated(a) if a == "Notes Fixture");
    r.sim.log().iter().filter(came).count()
}

#[tokio::test(start_paused = true)]
async fn to_open_an_app_takes_no_model() {
    let r = ready().await;
    let cfg = TaskConfig {
        record: Some(String::new()),
        asked_in_terminal: true,
        ..config()
    };
    let secrets = Args::new();
    let unused = no_planner();
    let task = Task {
        planner: Some(&unused),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    let report = task.run("Open Terminal, please.").await;
    assert!(report.is_done(), "{report:#?}");
    assert_eq!(report.instant.as_ref().map(|i| i.rule), Some("open_app"));
    assert_eq!(r.engine.observe().await.unwrap().apps[0].1.name, "Terminal");
    assert!(unused.requests().is_empty() && report.turns.is_empty());
    // To keep it as a playbook would add nothing.
    assert!(matches!(report.saved, Some(Saved::Skipped { .. })));

    // No planner is needed for it, either.
    let report = Task::new(&r.engine, &cfg, &secrets).run("open notes").await;
    assert!(report.is_done(), "{report:#?}");
    let front = r.engine.observe().await.unwrap().apps[0].1.name.clone();
    assert_eq!(front, "Notes Fixture");
}

/// A model would only try it again.
#[tokio::test(start_paused = true)]
async fn why_a_plain_command_failed_is_said_at_once() {
    let r = ready().await;
    let (cfg, secrets) = (config(), Args::new());
    let unused = no_planner();
    let task = Task {
        planner: Some(&unused),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    // This desktop has no browser.
    let report = task.run("go to example.com").await;
    let TaskOutcome::Failed { error } = &report.outcome else {
        panic!("{report:#?}")
    };
    assert!(error.contains("https://example.com"), "{error}");
    assert!(unused.requests().is_empty() && report.turns.is_empty());
}

/// "Open trip ideas" reads like "open Safari", and it is a note.
#[tokio::test(start_paused = true)]
async fn what_is_no_app_is_left_to_the_planner() {
    let r = ready().await;
    let (cfg, secrets) = (config(), Args::new());
    let planner = ScriptedPlanner::replies(
        "planner",
        [
            "{\"op\": \"press\", \"target\": {\"label\": \"Trip ideas\", \"role\": \"row\"}}",
            "Done: your trip ideas are open",
        ],
    );
    let task = Task {
        planner: Some(&planner),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    let report = task.run("open trip ideas").await;
    assert!(report.is_done(), "{report:#?}");
    assert_eq!(r.sim.selected_title().as_deref(), Some("Trip ideas"));
    assert!(report.instant.is_some_and(|i| i.found_no_app()));
    // It is asked as it always was.
    let first = last_user_text(&planner.requests()[0]);
    assert!(!first.contains("no app"), "{first}");

    let report = Task::new(&r.engine, &cfg, &secrets)
        .run("open trip ideas")
        .await;
    let TaskOutcome::Failed { error } = &report.outcome else {
        panic!("{report:#?}")
    };
    assert!(error.contains("no app is called \"trip ideas\""), "{error}");
}

/// A desktop where Notes tells nothing, like a browser on Linux when the
/// desktop's accessibility is off. A terminal is in front.
async fn silent_notes() -> Rig {
    let sim = SimConfig {
        notes_is_silent: true,
        ..SimConfig::default()
    };
    let mut r = Rig::new(sim, EngineConfig::default(), Arc::new(DenyAllGate));
    r.start_frames();
    r.wait_frames(2).await;
    r.sim.set_front(TERM_PID);
    r
}

/// An app can be open and tell nothing. A small model then sees what it saw
/// before the step, and would open it again until its turns run out.
#[tokio::test(start_paused = true)]
async fn a_task_that_cannot_see_what_it_opened_says_so() {
    const OPEN: &str = "open \"Notes Fixture\"";
    // It opens the app, and then says the same in every turn.
    let run = async |then: &'static str| {
        let r = silent_notes().await;
        let small = Arc::new(ScriptedPlanner::new("small", move |req| {
            let text = last_user_text(req);
            let says = if text.contains("Did:") { then } else { OPEN };
            Ok(says.into())
        }));
        let planner = CompactPlanner::new(small.clone());
        let (cfg, secrets) = (config(), Args::new());
        let task = Task {
            planner: Some(&planner),
            ..Task::new(&r.engine, &cfg, &secrets)
        };
        let report = task.run("look up my newest note").await;
        (report.outcome, small.requests().len(), notes_came(&r))
    };
    let unseen = TaskOutcome::Unseen {
        opened: "Notes Fixture".into(),
    };
    // It is opened once.
    assert_eq!(run(OPEN).await, (unseen.clone(), 2, 1));
    // An app may be about to show itself. That is waited for, a while.
    assert_eq!(run("wait").await, (unseen, 3, 1));
    // The model's own word stands.
    let done = TaskOutcome::Done {
        summary: "Notes is open.".into(),
    };
    assert_eq!(run("done Notes is open.").await, (done, 2, 1));
}

/// What a larger model says beside such a step is no answer, either. What
/// it does after the step is done.
#[tokio::test(start_paused = true)]
async fn a_plan_that_opens_what_is_open_goes_on_from_there() {
    let open = "Opening Notes.\n{\"op\": \"open_app\", \"name\": \"Notes Fixture\"}\n";
    let run = async |second: String| {
        let r = silent_notes().await;
        let planner = ScriptedPlanner::replies("large", [open.to_string(), second]);
        let (cfg, secrets) = (config(), Args::new());
        let task = Task {
            planner: Some(&planner),
            ..Task::new(&r.engine, &cfg, &secrets)
        };
        let report = task.run("look up my newest note").await;
        (report.outcome, notes_came(&r))
    };
    let unseen = TaskOutcome::Unseen {
        opened: "Notes Fixture".into(),
    };
    assert_eq!(run(open.into()).await, (unseen, 1));
    let then = format!("{open}{{\"op\": \"open_app\", \"name\": \"Terminal\"}}\nDone: it is open");
    let done = TaskOutcome::Done {
        summary: "it is open".into(),
    };
    assert_eq!(run(then).await, (done, 1));
}

#[tokio::test(start_paused = true)]
async fn a_task_that_sees_nothing_and_opens_nothing_ends() {
    let r = ready().await;
    r.sim.set_front(0);
    let small = Arc::new(ScriptedPlanner::new("small", |_| Ok("wait".into())));
    let planner = CompactPlanner::new(small.clone());
    let (cfg, secrets) = (config(), Args::new());
    let task = Task {
        planner: Some(&planner),
        ..Task::new(&r.engine, &cfg, &secrets)
    };
    let report = task.run("press the blue button").await;
    let TaskOutcome::Stuck { reason } = &report.outcome else {
        panic!("{report:#?}")
    };
    assert_eq!(reason, "what is on the screen cannot be read");
    assert_eq!(small.requests().len(), 2);
}

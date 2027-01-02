//! A task: a request in words, carried out on the computer.
//!
//! The request goes down the cascade only as far as it must:
//!
//! 1. **Muscle memory.** A playbook whose trigger matches the request,
//!    and that starts where the screen is, replays with no model
//!    ([`deskmage_core::playbook`]). Its own checks verify each batch.
//! 2. **The built-in rules.** To open an app or a page takes no model
//!    either, if the request says no more than that
//!    ([`crate::instant::anywhere`]).
//! 3. **The planner.** A turn-based model reads the masked screen and
//!    streams a micro-batch; each action runs the moment its line closes
//!    ([`stream_plan`]). The batch's result and the fresh screen go back,
//!    turn after turn, until the planner says the task is done. When a
//!    playbook drifted, the planner takes over where it stopped, and what
//!    it does heals the playbook. A clean run can be kept as a new one.
//! 4. **The check, and advice.** A "done" is checked by the decision gate
//!    in one pass against the screen. A planner that is stuck (one target
//!    failing again, batches that change nothing, a "done" the screen does
//!    not show) gets advice from a frontier model, within a strict budget
//!    per task ([`crate::advisor`]).
//!
//! This module only decides what to try next. Whether a step may run is
//! the engine's call: every step, replayed or planned, passes the
//! firewall. A step the user declines ends the task, in code: the planner
//! is not given the chance to try another way. And one that sends a form
//! waits once while fields of it are empty ([`empty`]).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use deskmage_core::action::{Action, Batch, ExecMode, MAX_BATCH_LEN, MouseButton, Target};
use deskmage_core::decide::{Choice, DecisionGate, Question, QuestionKind};
use deskmage_core::firewall::endings::may_end;
use deskmage_core::firewall::normalize::label_key;
use deskmage_core::firewall::{
    RiskTier, Sending, is_file_manager, is_for_a_person, is_terminal, names_a_search,
    names_terminal, sends,
};
use deskmage_core::keys::{Key, NamedKey};
use deskmage_core::playbook::{
    Args, Drift, Playbook, PlaybookStore, Recorder, Replay, ReplayOutcome, replay, slug_of,
};
use deskmage_core::runner::{
    BatchCancel, BatchEvent, BatchResult, BatchStatus, Engine, KeysGoTo, StepError, StepOutcome,
    StepReport,
};
use deskmage_core::snapshot::{
    AppContext, ChangedFields, Element, Role, Snapshot, SnapshotDelta, TokenError, diff,
};
use deskmage_core::sovereignty::AbortCause;
use serde::Serialize;
use tokio::sync::{mpsc, watch};

use crate::advisor::{
    AdviceRequest, Advisor, Escalate, Escalation, EscalationPolicy, Signal, Stuck,
};
use crate::live::Attachment;
use crate::planner::compact::{OS, in_page, interactive, loading, upward};
use crate::planner::{
    Did, Part, PlanRequest, PlanTurn, Planner, Reply, StopReason, TaskView, Turn, TurnError, Usage,
    prompt, stream_plan,
};
use crate::stream::PumpError;
use crate::unsent::{says_not_to_send, sending, unquoted};
use crate::voice::JpegOptions;
use crate::voice::tools::batch_response;

pub(crate) mod agreed;
pub(crate) mod been;
pub(crate) mod days;
mod doubts;
pub(crate) mod empty;
mod files;
pub(crate) mod hours;
mod page;
mod searching;
#[cfg(test)]
mod tests;

use agreed::Agreed;
use been::Been;
use doubts::{Doubt, Doubts};
use empty::Forms;
use searching::Searching;

/// The answer a "done" check is asked about.
const DONE: &str = "done";
/// How much of what happened a [`TaskView`] tells.
pub(crate) const MAX_DID: usize = 40;
/// A plan that comes to nothing this many times in a row ends the task: a
/// small model would go on with it until its turns run out.
const SAME_PLAN: u32 = 3;
/// How many turns in a row the planner may see nothing at all, and open
/// nothing new, before the task ends. An app that starts can be read by then.
const MAX_BLIND: u32 = 2;

/// How a task runs.
#[derive(Clone, Debug)]
pub struct TaskConfig {
    /// How the planner's batches run: in the background, with the pointer
    /// only where an app offers no other way, unless told otherwise.
    pub mode: ExecMode,
    /// Planner turns before the task is given up (`None`: as many as suit
    /// the planner, [`Planner::turns`]).
    pub max_turns: Option<u32>,
    /// The longest planner reply, in tokens.
    pub max_tokens: u32,
    /// Masked screenshots sent with each turn (`None`: the outline only).
    pub screenshots: Option<JpegOptions>,
    /// A "done" stands when the gate gives it at least this probability.
    pub done_threshold: f64,
    pub escalation: EscalationPolicy,
    /// Keep a clean planner run as a playbook of this name (empty: named
    /// after the request). A drifted playbook is healed either way.
    pub record: Option<String>,
    /// Appended to the planner's instructions (a skills index).
    pub instructions: Option<String>,
    /// The request was typed into a terminal. What that terminal shows is
    /// then left out of what the models read, until a step opens one: it
    /// is no part of the task, it holds the request and what earlier ones
    /// came to (which a small model takes for this one's result), and
    /// whatever else was on it is nobody's business.
    pub asked_in_terminal: bool,
}

impl Default for TaskConfig {
    fn default() -> Self {
        TaskConfig {
            mode: ExecMode::Auto,
            max_turns: None,
            max_tokens: 4096,
            screenshots: Some(JpegOptions::default()),
            done_threshold: 0.5,
            escalation: EscalationPolicy::default(),
            record: None,
            instructions: None,
            asked_in_terminal: false,
        }
    }
}

/// Stops a task: its running batch at once, and the planner's request.
#[derive(Clone, Debug)]
pub struct TaskStop {
    batch: BatchCancel,
    tx: Arc<watch::Sender<Option<AbortCause>>>,
}

impl Default for TaskStop {
    fn default() -> Self {
        Self::new()
    }
}

impl TaskStop {
    pub fn new() -> Self {
        TaskStop {
            batch: BatchCancel::new(),
            tx: Arc::new(watch::channel(None).0),
        }
    }

    /// Stop the task. The first cause wins.
    pub fn stop(&self, cause: AbortCause) {
        self.batch.cancel(cause);
        self.tx.send_if_modified(|c| {
            let first = c.is_none();
            if first {
                *c = Some(cause);
            }
            first
        });
    }

    pub fn cause(&self) -> Option<AbortCause> {
        self.batch.cause()
    }

    /// The handle the task's batches run with (a stop reaches them all).
    pub fn batch_cancel(&self) -> BatchCancel {
        self.batch.clone()
    }

    /// Once it is stopped.
    pub async fn wait(&self) {
        Self::stopped(&mut self.tx.subscribe()).await;
    }

    async fn stopped(rx: &mut watch::Receiver<Option<AbortCause>>) {
        let _ = rx.wait_for(Option::is_some).await;
    }
}

/// What the user sees of a task as it goes.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "progress", rename_all = "snake_case")]
pub enum Progress {
    /// A playbook is replaying.
    Playbook { name: String },
    /// The planner is asked (turn 1, 2, …).
    Planning { turn: u32 },
    /// A line the planner wrote for the user.
    Note { text: String },
    /// The decision gate is checking a "done".
    Checking,
    /// The advisor is asked.
    Advising { why: String },
    /// A playbook was written.
    Saved { name: String, version: u32 },
}

/// How a task ended.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum TaskOutcome {
    Done {
        summary: String,
    },
    /// It is done, as far as the planner knows, and the screen does not show
    /// it. The user should look.
    Unconfirmed {
        /// What the planner says it did. If it saw by itself that nothing
        /// shows it, that is in here, and what to look at.
        summary: String,
        /// How sure the check was that it is done, if that is what does not
        /// see it. (The advice budget is spent then.) 0 if Deskmage saw on the
        /// screen that it is not, and the planner said so again.
        #[serde(skip_serializing_if = "Option::is_none")]
        p_done: Option<f64>,
    },
    /// The planner needs the user: a choice, or something only they know.
    NeedsUser {
        question: String,
    },
    /// What was opened last ("Firefox", "the page") does not tell what it
    /// shows, so that nothing can be done or checked there. The user should
    /// look.
    Unseen {
        opened: String,
    },
    /// The user declined a step: the task ends there. `turn` 0 is the
    /// playbook's replay (its step) or the built-in rules' batch; others are
    /// the planner's turns (the step in that turn's batch).
    Denied {
        turn: u32,
        step: usize,
    },
    Stopped {
        cause: AbortCause,
    },
    /// Stuck, with the advice budget spent.
    Stuck {
        reason: String,
    },
    GaveUp {
        reason: String,
    },
    /// The planner declined the task.
    Refused {
        #[serde(skip_serializing_if = "Option::is_none")]
        category: Option<String>,
    },
    Failed {
        error: String,
    },
}

impl TaskOutcome {
    pub fn is_done(&self) -> bool {
        matches!(self, TaskOutcome::Done { .. })
    }
}

/// The playbook tried first.
#[derive(Clone, Debug, Serialize)]
pub struct PlaybookRun {
    pub name: String,
    pub version: u32,
    pub trigger: String,
    /// Why it was not replayed (or not to the end).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replay: Option<Replay>,
}

/// What the built-in rules did, for a request that they know as a whole.
#[derive(Clone, Debug, Serialize)]
pub struct InstantRun {
    /// The rule that matched.
    pub rule: &'static str,
    pub batch: BatchResult,
}

impl InstantRun {
    /// No app goes by the name in the request, which may be a note's or a
    /// folder's: the rules do not know it after all.
    pub fn found_no_app(&self) -> bool {
        self.missing_app().is_some()
    }

    /// The name that no app goes by, if that is why it did not work.
    pub fn missing_app(&self) -> Option<&str> {
        match &self.batch.status {
            BatchStatus::Failed {
                error: StepError::NoSuchApp { name, .. },
                ..
            } => Some(name),
            _ => None,
        }
    }
}

/// One planner turn.
#[derive(Clone, Debug, Serialize)]
pub struct TurnReport {
    pub turn: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// What the planner wrote besides actions.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// Actions it handed to the engine.
    pub actions: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub batch: Option<BatchResult>,
    /// Why the plan stopped short, when it did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_text_ms: Option<f64>,
    pub elapsed_ms: f64,
}

/// The decision gate's view of a "done".
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DoneCheck {
    /// The probability that the screen shows the goal reached (absent
    /// when the gate did not answer: a "done" is then taken as said).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub p_done: Option<f64>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub model: String,
    pub calibrated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub elapsed_ms: f64,
}

/// Advice the task got.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AdviceReport {
    pub why: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub model: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub tokens: u64,
    pub elapsed_ms: f64,
}

/// A playbook written from the task.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "saved", rename_all = "snake_case")]
pub enum Saved {
    Recorded { name: String, version: u32 },
    Healed { name: String, version: u32 },
    Skipped { reason: String },
}

/// What models the task used.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct TaskUsage {
    pub planner_calls: u32,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
    pub gate_calls: u32,
    pub advisor_calls: u32,
    pub advisor_tokens: u64,
}

impl TaskUsage {
    fn planner(&mut self, u: &Usage) {
        self.planner_calls += 1;
        self.input_tokens += u.input_tokens;
        self.output_tokens += u.output_tokens;
        self.cached_tokens += u.cached_tokens;
    }

    /// Tokens of every kind, the advisor's included.
    pub fn tokens(&self) -> u64 {
        self.input_tokens + self.output_tokens + self.advisor_tokens
    }
}

/// How a task went.
#[derive(Clone, Debug, Serialize)]
pub struct TaskReport {
    pub request: String,
    #[serde(flatten)]
    pub outcome: TaskOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playbook: Option<PlaybookRun>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instant: Option<InstantRun>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub turns: Vec<TurnReport>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<DoneCheck>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub advice: Vec<AdviceReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved: Option<Saved>,
    pub usage: TaskUsage,
    #[serde(rename = "elapsed_ms", serialize_with = "ms")]
    pub elapsed: Duration,
}

fn ms<S: serde::Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_f64(millis(*d))
}

fn millis(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// Why a request came to nothing with neither a playbook nor a planner.
const NOTHING_FITS: &str = "no playbook matches, and no planner is set";

impl TaskReport {
    fn new(request: &str) -> TaskReport {
        TaskReport {
            request: request.trim().to_string(),
            outcome: TaskOutcome::GaveUp {
                reason: String::new(),
            },
            playbook: None,
            instant: None,
            turns: Vec::new(),
            checks: Vec::new(),
            advice: Vec::new(),
            saved: None,
            usage: TaskUsage::default(),
            elapsed: Duration::ZERO,
        }
    }

    /// For a request that no playbook fits, with no planner either: what
    /// [`Task::run`] would come to, without a look at the desktop.
    pub fn nothing_fits(request: &str) -> TaskReport {
        TaskReport {
            outcome: TaskOutcome::GaveUp {
                reason: NOTHING_FITS.into(),
            },
            ..TaskReport::new(request)
        }
    }

    pub fn is_done(&self) -> bool {
        self.outcome.is_done()
    }
}

/// A drifted playbook the planner is finishing.
struct Heal {
    base: Playbook,
    drift: Drift,
}

/// One task, and what it may use. Only the engine is required: without a
/// planner, only playbooks and the built-in rules run; without a store, no
/// playbook does.
pub struct Task<'a> {
    pub engine: &'a Engine,
    pub planner: Option<&'a dyn Planner>,
    pub gate: Option<&'a DecisionGate>,
    pub advisor: Option<&'a Advisor>,
    pub store: Option<&'a PlaybookStore>,
    pub config: &'a TaskConfig,
    /// Values for playbooks' secret parameters (never shown to a model).
    pub secrets: &'a Args,
    pub progress: Option<mpsc::UnboundedSender<Progress>>,
    /// The batches' events (for an overlay or a client).
    pub events: Option<mpsc::UnboundedSender<BatchEvent>>,
    pub stop: TaskStop,
}

impl<'a> Task<'a> {
    /// A task with only the engine and the config.
    pub fn new(engine: &'a Engine, config: &'a TaskConfig, secrets: &'a Args) -> Self {
        Task {
            engine,
            planner: None,
            gate: None,
            advisor: None,
            store: None,
            config,
            secrets,
            progress: None,
            events: None,
            stop: TaskStop::new(),
        }
    }

    fn tell(&self, p: Progress) {
        if let Some(tx) = &self.progress {
            let _ = tx.send(p);
        }
    }

    /// Carry out `request`.
    pub async fn run(&self, request: &str) -> TaskReport {
        let started = Instant::now();
        let request = request.trim();
        let mut report = TaskReport::new(request);
        let outcome = self.cascade(request, &mut report).await;
        report.outcome = outcome;
        report.elapsed = started.elapsed();
        report
    }

    async fn cascade(&self, request: &str, report: &mut TaskReport) -> TaskOutcome {
        if let Some(cause) = self.stopped() {
            return TaskOutcome::Stopped { cause };
        }
        let _listed = self.engine.look_in_menus(request);
        // Whoever plans it: a saved task, a rule, or a model.
        let ask = |of: &str| {
            let ask = || self.engine.ask_before_sending(Sending::ToldNotTo);
            says_not_to_send(of).then(ask)
        };
        let mut _asks = ask(request);
        let mut screen = self.engine.observe().await.ok();
        let mut heal = None;
        let mut args = Args::new();
        if let Some(store) = self.store
            && let Some(found) = store.find(request, screen.as_deref())
        {
            let mut run = PlaybookRun {
                name: found.playbook.name.clone(),
                version: found.playbook.version,
                trigger: found.trigger.clone(),
                skipped: None,
                replay: None,
            };
            // What it was saved from may say so, too.
            _asks = _asks.or_else(|| ask(&found.playbook.goal));
            args = found.args.clone();
            let mut missing = Vec::new();
            for m in &found.missing {
                match self.secrets.get(m).filter(|v| !v.is_empty()) {
                    Some(v) => {
                        args.insert(m.clone(), v.clone());
                    }
                    None => missing.push(m.clone()),
                }
            }
            if missing.is_empty() {
                self.tell(Progress::Playbook {
                    name: run.name.clone(),
                });
                match replay(
                    self.engine,
                    &found.playbook,
                    &args,
                    self.events.clone(),
                    self.stop.batch_cancel(),
                )
                .await
                {
                    Err(e) => run.skipped = Some(e.to_string()),
                    Ok(rep) => {
                        let _ = store.count(&rep);
                        let end = match &rep.outcome {
                            ReplayOutcome::Completed => Some(TaskOutcome::Done {
                                summary: format!("replayed {}", run.name),
                            }),
                            ReplayOutcome::Denied { step } => Some(TaskOutcome::Denied {
                                turn: 0,
                                step: *step,
                            }),
                            ReplayOutcome::Aborted { cause } => {
                                Some(TaskOutcome::Stopped { cause: *cause })
                            }
                            ReplayOutcome::Rejected { reason } => {
                                run.skipped = Some(reason.clone());
                                None
                            }
                            ReplayOutcome::Drifted(d) => {
                                if let Some(s) = &d.observation {
                                    screen = Some(s.clone());
                                }
                                heal = Some(Heal {
                                    base: found.playbook.clone(),
                                    drift: d.clone(),
                                });
                                None
                            }
                        };
                        run.replay = Some(strip_replay(rep));
                        if let Some(end) = end {
                            report.playbook = Some(run);
                            return end;
                        }
                    }
                }
            } else {
                run.skipped = Some(format!("it needs {}", missing.join(", ")));
                args.clear();
            }
            report.playbook = Some(run);
        }
        if heal.is_none()
            && let Some(end) = self.at_once(request, report).await
        {
            return end;
        }
        let Some(planner) = self.planner else {
            let skipped = report
                .playbook
                .as_ref()
                .and_then(|r| Some((&r.name, r.skipped.as_ref()?)));
            return TaskOutcome::GaveUp {
                reason: match (&heal, skipped) {
                    (Some(h), _) => format!(
                        "playbook {} stopped at step {} ({}): {}, and no planner is set to \
                         take over",
                        h.base.name,
                        h.drift.step + 1,
                        h.drift.what,
                        h.drift.error
                    ),
                    (None, Some((name, why))) => {
                        format!("playbook {name} was not replayed ({why}), and no planner is set")
                    }
                    (None, None) => NOTHING_FITS.into(),
                },
            };
        };
        // The others do what somebody told them, step by step. A planner may
        // think that it has to send something.
        let _asks_too = self.engine.ask_before_sending(sending(request));
        self.plan(planner, request, screen, heal, args, report)
            .await
    }

    /// Do what the built-in rules know as a whole. `None`: they do not know
    /// it after all, and there is a planner that may.
    async fn at_once(&self, request: &str, report: &mut TaskReport) -> Option<TaskOutcome> {
        let (rule, actions) = crate::instant::anywhere(request)?;
        let batch = Batch {
            id: Some(format!("task-{rule}")),
            mode: self.config.mode,
            actions,
        };
        // That there is no such app is no step of the task: the request was
        // about something else.
        let (tx, mut rx) = mpsc::unbounded_channel();
        let tell = async {
            while let Some(e) = rx.recv().await {
                if let Some(events) = &self.events
                    && !is_about_no_app(&e)
                {
                    let _ = events.send(e);
                }
            }
        };
        let stop = self.stop.batch_cancel();
        let run = self.engine.run_batch_with(batch, None, Some(tx), stop);
        let (result, ()) = tokio::join!(run, tell);
        let end = match &result.status {
            BatchStatus::Completed => Some(TaskOutcome::Done {
                summary: String::new(),
            }),
            BatchStatus::Denied { step } => Some(TaskOutcome::Denied {
                turn: 0,
                step: *step,
            }),
            BatchStatus::Aborted { cause } => Some(TaskOutcome::Stopped { cause: *cause }),
            // A planner would do the same, and fail in the same way.
            BatchStatus::Failed { error, .. } | BatchStatus::Diverged { error, .. } => {
                let another_way =
                    self.planner.is_some() && matches!(error, StepError::NoSuchApp { .. });
                (!another_way).then(|| TaskOutcome::Failed {
                    error: error.to_string(),
                })
            }
            BatchStatus::Rejected { reason } => Some(match self.stopped() {
                Some(cause) => TaskOutcome::Stopped { cause },
                None => TaskOutcome::Failed {
                    error: reason.clone(),
                },
            }),
        };
        if end.as_ref().is_some_and(TaskOutcome::is_done) && self.config.record.is_some() {
            report.saved = Some(Saved::Skipped {
                reason: "the built-in rules do this already, with no model".into(),
            });
        }
        report.instant = Some(InstantRun {
            rule,
            batch: strip_batch(result),
        });
        end
    }

    /// Why the task was stopped, if it was: its own stop, or the engine's
    /// kill switch latched by a human (Esc×2, the panic hotkey, the menu's
    /// Stop), by the cause the switch names.
    fn stopped(&self) -> Option<AbortCause> {
        self.stop.cause().or_else(|| {
            let switch = self.engine.kill_switch();
            switch
                .is_latched()
                .then(|| switch.cause().unwrap_or(AbortCause::DoubleEscape))
        })
    }

    /// `work`, unless the task is stopped first: by its stop, or by the
    /// engine's kill switch (Esc×2, the menu's Stop, a client's abort). A
    /// model's answer can take minutes; a stop does not wait for it.
    async fn unless_stopped<T>(&self, work: impl Future<Output = T>) -> Result<T, AbortCause> {
        let mut stop = self.stop.tx.subscribe();
        let kill = self.engine.kill_switch().token();
        if let Some(cause) = self.stopped() {
            return Err(cause);
        }
        tokio::select! {
            biased;
            () = TaskStop::stopped(&mut stop) => {
                Err(self.stop.cause().unwrap_or(AbortCause::ClientRequest))
            }
            () = kill.cancelled() => {
                let cause = self
                    .engine
                    .kill_switch()
                    .cause()
                    .unwrap_or(AbortCause::DoubleEscape);
                self.stop.stop(cause);
                Err(cause)
            }
            t = work => Ok(t),
        }
    }

    /// The planner's turns.
    async fn plan(
        &self,
        planner: &dyn Planner,
        request: &str,
        mut screen: Option<Arc<Snapshot>>,
        heal: Option<Heal>,
        args: Args,
        report: &mut TaskReport,
    ) -> TaskOutcome {
        let cfg = self.config;
        let system = prompt::system_prompt(cfg.instructions.as_deref());
        let mut turns: Vec<Turn> = Vec::new();
        let mut esc = Escalation::new(cfg.escalation);
        let mut recorder = Recorder::new(request).with_args(args.clone());
        let started = Instant::now();
        // Every batch completed: only such a run is kept as a playbook.
        let mut clean = true;
        // What was tried, for the advisor (never typed text).
        let mut attempts: Vec<String> = Vec::new();
        // The same, as data (see [`TaskView`]).
        let mut did: Vec<Did> = Vec::new();
        let mut hint: Option<String> = None;
        // The next step, where no model is needed for it, and whether that
        // was to save.
        let mut next: Option<Action> = None;
        let mut saving = false;
        let mut doubts = Doubts::default();
        let mut searching = Searching::default();
        // The last plan, and how often in a row it came to nothing.
        let mut last_plan: Vec<String> = Vec::new();
        let mut same = 0u32;
        // For how many turns the planner has seen nothing, and what was
        // opened in that time.
        let mut blind = 0u32;
        let mut opened: Vec<Action> = Vec::new();
        // The screens so far, for the one that is there again.
        let mut been = Been::default();
        let mut agreed = Agreed::default();
        // What was filled in, for the forms that the steps send.
        let forms = Arc::new(Forms::default());
        // Whether a terminal in front is only where the request was typed.
        let mut own_terminal = cfg.asked_in_terminal;
        let mut prints = None;
        if let Some(h) = &heal {
            let kept = h.drift.kept().min(h.base.steps.len());
            did.extend(h.base.steps[..kept].iter().map(|s| Did::Step {
                action: Box::new(s.action.clone()),
                failed: None,
                idle: false,
            }));
        }
        let mut pending = format!("Task: {request}\nSystem: {OS}\n");
        // A model cannot know what day "tomorrow" is.
        let today = self.engine.today().await;
        if let Some(d) = &today {
            pending.push_str(&format!("Today: {d}\n"));
        }
        if let Some(h) = &heal {
            pending.push('\n');
            pending.push_str(&heal_brief(h, &args));
        }
        // The model has so many turns: one in which it is not asked is extra.
        let most = cfg.max_turns.unwrap_or_else(|| planner.turns());
        let (mut turn, mut last) = (0, most);
        while turn < last {
            turn += 1;
            if let Some(cause) = self.stopped() {
                return TaskOutcome::Stopped { cause };
            }
            let look = self.look(screen.take(), planner.sees());
            let (now, keys, jpeg) = match self.unless_stopped(look).await {
                Ok(look) => look,
                Err(cause) => return TaskOutcome::Stopped { cause },
            };
            if now.is_some() || jpeg.is_some() {
                blind = 0;
                opened.clear();
            } else {
                blind += 1;
            }
            if blind > MAX_BLIND {
                return unseen(opened.last());
            }
            if own_terminal && prints.is_none() {
                let pid = now.as_deref().and_then(terminal_in_front);
                prints = pid.map(|p| self.engine.prints_in(p));
            }
            let shown = without_terminal(now.as_ref(), own_terminal);
            let again = shown.as_deref().and_then(|s| been.look(s));
            if let Some(told) = &again {
                pending.push_str(&format!("{told}\n"));
            }
            let mut parts = vec![Part::Text(format!(
                "{}\n{}",
                pending.trim_end(),
                match (&now, &shown) {
                    (Some(n), Some(s)) if !Arc::ptr_eq(n, s) => OWN_TERMINAL.into(),
                    _ => screen_text(shown.as_deref()),
                }
            ))];
            pending.clear();
            if let Some(j) = jpeg {
                parts.push(Part::Image(Attachment::jpeg(format!("screen-{turn}"), j)));
            }
            turns.push(Turn::User(parts));
            if did.len() > MAX_DID {
                did.drain(..did.len() - MAX_DID);
            }
            let request_now = in_dates(request, today.as_deref(), shown.as_deref());
            searching.look(shown.as_deref());
            let own_hint = hint
                .take()
                .or_else(|| way_there(request, &did, shown.as_deref()))
                .or_else(|| in_the_open_list(request, &did, shown.as_deref()))
                .or_else(|| searching.hint(request, &did, shown.as_deref()));
            let left = shown
                .as_ref()
                .map(|s| been.without_what_led_nowhere(s, own_hint.as_deref()))
                .map(|s| agreed.without_a_way_back(s, request));
            let mut view = TaskView {
                request: request_now.clone(),
                today: today.clone(),
                apps: self.engine.open_apps().await,
                did: did.clone(),
                hint: both(
                    own_hint,
                    both(
                        the_days(&request_now, today.as_deref(), shown.as_deref()),
                        again,
                    ),
                ),
                screen: left,
                text: None,
                entries: Vec::new(),
                next: next
                    .take()
                    .or_else(|| return_again(&did, shown.as_deref()))
                    .or_else(|| files::step(request, &did, shown.as_deref()))
                    .or_else(|| to_the_folder(request, &did, shown.as_deref()))
                    .or_else(|| searching.enter(request, &did, shown.as_deref()))
                    .or_else(|| searching.back(request, &did, shown.as_deref()))
                    .or_else(|| searching.open(request, &did, shown.as_deref())),
                ends: files::is_done(request, &did, shown.as_deref()),
                vain: shown.as_ref().map(|_| been.in_vain()).unwrap_or_default(),
            };
            if shown.is_some() && planner.lists(&view) {
                view.entries = match self.unless_stopped(self.engine.entries_in_front()).await {
                    Ok(entries) => entries,
                    Err(cause) => return TaskOutcome::Stopped { cause },
                };
            }
            if shown.is_some() && planner.reads(&view) {
                view.text = match self.unless_stopped(self.engine.read_in_front()).await {
                    Ok(text) => text.map(Arc::from),
                    Err(cause) => return TaskOutcome::Stopped { cause },
                };
            }
            let req = PlanRequest {
                system: system.clone(),
                turns: turns.clone(),
                max_tokens: cfg.max_tokens,
                task: Some(view),
                grammar: None,
            };
            self.tell(Progress::Planning { turn });
            let turn_started = Instant::now();
            let ran = self
                .planner_turn(planner, &req, turn, keys, &opened, &forms)
                .await;
            did.extend(ran.notes.iter().cloned().map(Did::Said));
            let mut tr = TurnReport {
                turn,
                model: None,
                notes: ran.notes.clone(),
                actions: ran.actions.len(),
                batch: None,
                error: None,
                first_text_ms: None,
                elapsed_ms: 0.0,
            };
            // What the planner said, for the conversation and the report,
            // and why it stopped.
            let mut said = None;
            let mut asked = true;
            match ran.plan {
                Some(Ok(PlanTurn { outcome, .. })) => {
                    asked = outcome.asked;
                    if asked {
                        report.usage.planner(&outcome.usage);
                        tr.model = Some(outcome.model.clone());
                    } else {
                        last += 1;
                    }
                    tr.first_text_ms = outcome.first_text.map(millis);
                    said = Some((outcome.reply.text.clone(), outcome.stop.clone()));
                    turns.push(Turn::Assistant(outcome.reply));
                }
                Some(Err(TurnError::Refused { outcome, .. })) => {
                    report.usage.planner(&outcome.usage);
                    tr.elapsed_ms = millis(turn_started.elapsed());
                    tr.batch = ran.result.map(strip_batch);
                    report.turns.push(tr);
                    let category = match outcome.stop {
                        StopReason::Refused { category } => category,
                        _ => None,
                    };
                    return TaskOutcome::Refused { category };
                }
                Some(Err(TurnError::Planner(e))) => {
                    tr.elapsed_ms = millis(turn_started.elapsed());
                    tr.error = Some(e.to_string());
                    tr.batch = ran.result.map(strip_batch);
                    report.turns.push(tr);
                    return TaskOutcome::Failed {
                        error: e.to_string(),
                    };
                }
                Some(Err(TurnError::Plan(e))) => {
                    // The reply was cut short: by a plan line that did not
                    // parse, or by the batch stopping. The conversation
                    // keeps what was taken from it.
                    if let PumpError::Plan(p) = &e {
                        tr.error = Some(format!("the plan could not be read: {p:?}"));
                        pending.push_str(&format!(
                            "Your reply could not be read after {} actions ({p:?}). Answer \
                             with one JSON action per line.\n",
                            ran.actions.len()
                        ));
                        clean = false;
                        attempts.push("a plan that could not be read".into());
                        if let Escalate::BudgetSpent(stuck) = esc.observe(Signal::Failed {
                            target: "the plan",
                            error: "could not be read",
                        }) {
                            report.turns.push(tr);
                            return TaskOutcome::Stuck {
                                reason: stuck.to_string(),
                            };
                        }
                    }
                    turns.push(Turn::Assistant(taken_reply(&ran.notes, &ran.actions)));
                }
                None => turns.push(Turn::Assistant(taken_reply(&ran.notes, &ran.actions))),
            }
            if let Some(cause) = self.stopped() {
                tr.elapsed_ms = millis(turn_started.elapsed());
                tr.batch = ran.result.map(strip_batch);
                report.turns.push(tr);
                return TaskOutcome::Stopped { cause };
            }

            // No actions: the planner answered in words.
            let Some(result) = ran.result else {
                tr.elapsed_ms = millis(turn_started.elapsed());
                report.turns.push(tr);
                if ran.circles {
                    return TaskOutcome::Stuck {
                        reason: "it did the same steps twice, and was about to do them again"
                            .into(),
                    };
                }
                // A reply that broke off (an unreadable plan: the planner
                // has been told) is neither a "done" nor a question.
                let Some((said, stop)) = said else {
                    screen = now;
                    continue;
                };
                // Nor is one that said nothing, or that was cut off before
                // its end (unless it claimed the task: a summary cut short
                // is still a claim; a question cut short is no question).
                let cut = stop != StopReason::Done && claims_done(&said).is_none();
                // What it says beside a step ("Opening it.") is no answer.
                let answers = !ran.again || is_verdict(last_prose(&said));
                let words = classify(&said).filter(|_| !cut && answers);
                if words.is_none() && ran.again {
                    return unseen(opened.last());
                }
                let Some(words) = words else {
                    let (feedback, error) = if cut {
                        (
                            "Your reply was cut off before any action. Send the next actions \
                             first, or one short line that starts with `Done:` or `Question:`.\n",
                            "cut off before any action",
                        )
                    } else {
                        (
                            "Your reply had no actions and no answer. Send the next actions, \
                             or one line that starts with `Done:` or `Question:`.\n",
                            "no actions and no answer",
                        )
                    };
                    pending.push_str(feedback);
                    attempts.push(format!("turn {turn}: a reply with no actions"));
                    if let Escalate::BudgetSpent(stuck) = esc.observe(Signal::Failed {
                        target: "the plan",
                        error,
                    }) {
                        return TaskOutcome::Stuck {
                            reason: stuck.to_string(),
                        };
                    }
                    screen = now;
                    continue;
                };
                match words {
                    Said::Question(q) => return TaskOutcome::NeedsUser { question: q },
                    Said::Unconfirmed(summary) => {
                        return TaskOutcome::Unconfirmed {
                            summary,
                            p_done: None,
                        };
                    }
                    Said::Done(summary) => {
                        match doubts.about(request, &summary, &did, shown.as_deref()) {
                            Some(Doubt::Again(told)) => {
                                pending.push_str(told);
                                did.push(Did::NotDone);
                                screen = now;
                                continue;
                            }
                            Some(Doubt::Do(told, step)) => {
                                pending.push_str(told);
                                next = Some(*step);
                                screen = now;
                                continue;
                            }
                            Some(Doubt::Stays) => {
                                return TaskOutcome::Unconfirmed {
                                    summary,
                                    p_done: Some(0.0),
                                };
                            }
                            None => {}
                        }
                        if !saving && let Some(step) = not_saved(request, &did, shown.as_deref()) {
                            saving = true;
                            pending.push_str(&told_to_save(&step));
                            next = Some(step);
                            screen = now;
                            continue;
                        }
                        match self
                            .judge_done(
                                request,
                                &summary,
                                shown.as_deref(),
                                &attempts,
                                &mut esc,
                                report,
                            )
                            .await
                        {
                            Judged::Done => {
                                report.saved = self.save(
                                    recorder,
                                    heal.as_ref(),
                                    clean,
                                    request,
                                    started.elapsed(),
                                );
                                return TaskOutcome::Done { summary };
                            }
                            Judged::Again { text, advice } => {
                                pending.push_str(&text);
                                did.push(Did::NotDone);
                                hint = advice;
                            }
                            Judged::End(o) => return o,
                        }
                        screen = now;
                        continue;
                    }
                }
            };

            // A batch ran.
            let batch = Batch {
                id: Some(format!("task-{turn}")),
                mode: cfg.mode,
                actions: ran.actions.clone(),
            };
            // What a step set off may take a moment to be there.
            let acted = ran.actions.iter().enumerate().any(|(i, a)| {
                let done = |s: &StepReport| s.index == i && s.outcome == StepOutcome::Done;
                changes_screen(std::slice::from_ref(a)) && result.steps.iter().any(done)
            });
            let looked = result.observation.clone().filter(|_| !acted);
            let after = match looked {
                Some(s) => Some(s),
                None => {
                    if acted {
                        // A stop is seen to at the start of the next turn.
                        let _ = self.unless_stopped(self.engine.rest()).await;
                    }
                    // A form that is filled in by rules waits for its page itself.
                    let left = now.as_deref().filter(|_| acted && !planner.fills_in());
                    let left = left.and_then(|s| page::left_by(&ran.actions, s));
                    let mut seen = None;
                    if left.as_ref().is_none_or(|l| !l.opens()) {
                        seen = self.engine.observe().await.ok();
                    }
                    let waits = |l: &page::Left| {
                        l.opens() || seen.as_deref().is_some_and(|s| l.waits(s).is_some())
                    };
                    if let Some(left) = left.filter(waits) {
                        let look = self.engine.observe_page(|s| left.waits(s));
                        let look = self.unless_stopped(look).await;
                        seen = look.ok().and_then(Result::ok).or(seen);
                    }
                    seen.or_else(|| result.observation.clone())
                }
            };
            let actions = ran.actions.iter();
            let plan: Vec<String> = actions.map(|a| attempt_line(0, a, None)).collect();
            // What was saved a moment ago is saved.
            let again = plan == last_plan;
            let changes = |a: &Action| changes_screen(std::slice::from_ref(a)) || again && saves(a);
            let unchanged = result.is_completed()
                && ran.actions.iter().any(changes)
                && matches!((&now, &after), (Some(b), Some(a)) if difference(b, a).is_empty());
            let lost = match (&now, &after) {
                (Some(b), Some(a)) if result.is_completed() => lost_press(&ran.actions, b, a),
                _ => None,
            };
            let before = did.len();
            for (i, a) in ran.actions.iter().enumerate() {
                let r = result.steps.iter().find(|s| s.index == i);
                attempts.push(attempt_line(turn, a, r.map(|s| outcome_text(&s.outcome))));
                let failed = match r.map(|s| &s.outcome) {
                    Some(StepOutcome::Done | StepOutcome::WouldRun) => None,
                    Some(StepOutcome::Failed { error }) => Some(error.clone()),
                    // Declined, stopped or not reached: it did not happen.
                    Some(StepOutcome::Denied | StepOutcome::Aborted) | None => continue,
                };
                if failed.is_none() && matches!(a, Action::OpenApp { name } if names_terminal(name))
                {
                    own_terminal = false;
                    prints = None;
                }
                if failed.is_none() && opens(a) {
                    if !opened.contains(a) {
                        blind = 0;
                    }
                    opened.push(a.clone());
                }
                let known = r.and_then(|s| as_called_here(a, s, after.as_deref()));
                did.push(Did::Step {
                    action: Box::new(known.unwrap_or_else(|| a.clone())),
                    failed,
                    idle: unchanged && changes(a) || lost == Some(i),
                });
            }
            // What was done without the model is no turn that it took.
            if asked {
                been.ran(&did[before..]);
            }
            let asked_about =
                |s: &StepReport| s.tier == Some(RiskTier::Red) && s.outcome == StepOutcome::Done;
            if result.steps.iter().any(asked_about) {
                agreed.done(now.clone());
            }
            if attempts.len() > 12 {
                attempts.drain(..attempts.len() - 12);
            }
            let shown = without_terminal(after.as_ref(), own_terminal);
            let signal_target;
            let signal_error;
            let signal = match &result.status {
                BatchStatus::Denied { step } => {
                    let step = *step;
                    tr.elapsed_ms = millis(turn_started.elapsed());
                    tr.batch = Some(strip_batch(result));
                    report.turns.push(tr);
                    return TaskOutcome::Denied { turn, step };
                }
                BatchStatus::Aborted { cause } => {
                    let cause = *cause;
                    tr.elapsed_ms = millis(turn_started.elapsed());
                    tr.batch = Some(strip_batch(result));
                    report.turns.push(tr);
                    return TaskOutcome::Stopped { cause };
                }
                BatchStatus::Completed => {
                    recorder.batch(&batch, &result, now.clone(), after.clone());
                    if unchanged {
                        Signal::NoChange
                    } else {
                        Signal::Progress
                    }
                }
                // No dead end: the planner hears what to fill in first.
                BatchStatus::Failed {
                    error: StepError::StillEmpty(_),
                    ..
                } => {
                    clean = false;
                    Signal::Progress
                }
                BatchStatus::Failed { step, error } | BatchStatus::Diverged { step, error } => {
                    if let Some(check) =
                        for_the_user(ran.actions.get(*step), error, after.as_deref())
                    {
                        tr.elapsed_ms = millis(turn_started.elapsed());
                        tr.batch = Some(strip_batch(result));
                        report.turns.push(tr);
                        return TaskOutcome::NeedsUser { question: check };
                    }
                    clean = false;
                    signal_target = ran
                        .actions
                        .get(*step)
                        .map_or_else(|| "a step".to_string(), target_name);
                    signal_error = error.to_string();
                    Signal::Failed {
                        target: &signal_target,
                        error: &signal_error,
                    }
                }
                BatchStatus::Rejected { reason } => {
                    if let Some(cause) = self.stopped() {
                        tr.elapsed_ms = millis(turn_started.elapsed());
                        tr.batch = Some(strip_batch(result));
                        report.turns.push(tr);
                        return TaskOutcome::Stopped { cause };
                    }
                    clean = false;
                    signal_error = reason.clone();
                    Signal::Failed {
                        target: "the plan",
                        error: &signal_error,
                    }
                }
            };
            let completed = result.is_completed();
            let dead_end = !matches!(signal, Signal::Progress);
            let escalate = esc.observe(signal);
            pending.push_str(&format!(
                "The batch ended: {}\n",
                serde_json::to_string(&batch_response(&result, None, None)).unwrap_or_default()
            ));
            same = match dead_end {
                true if again => same + 1,
                true => 1,
                false => 0,
            };
            last_plan = plan;
            // Some dead ends have a plain way out. No model is asked for it.
            if unchanged
                && same == 2
                && let Some(h) = way_out(&ran.actions, now.as_deref())
            {
                pending.push_str(&format!("Twice, nothing changed on the screen. {h}\n"));
                hint = Some(h);
            }
            tr.elapsed_ms = millis(turn_started.elapsed());
            tr.batch = Some(strip_batch(result));
            report.turns.push(tr);
            if same >= SAME_PLAN {
                return TaskOutcome::Stuck {
                    reason: format!("it tried the same thing {same} times, and nothing came of it"),
                };
            }
            match escalate {
                Escalate::No => {}
                Escalate::Ask(stuck) => {
                    match self
                        .advise(
                            request,
                            &stuck,
                            &attempts,
                            shown.as_deref(),
                            &mut esc,
                            report,
                        )
                        .await
                    {
                        Ok(advice) => {
                            if let Some(a) = &advice {
                                pending.push_str(&told(&stuck, a));
                                same = 0;
                            }
                            hint = advice.or(hint);
                        }
                        Err(cause) => return TaskOutcome::Stopped { cause },
                    }
                }
                Escalate::BudgetSpent(stuck) => {
                    return TaskOutcome::Stuck {
                        reason: stuck.to_string(),
                    };
                }
            }
            // A plan that ends with "Done:" claims the task with its batch.
            if completed
                && let Some(summary) = said.as_ref().and_then(|(text, _)| claims_done(text))
            {
                let doubt = doubts.about(request, &summary, &did, after.as_deref());
                if let Some(Doubt::Stays) = doubt {
                    return TaskOutcome::Unconfirmed {
                        summary,
                        p_done: Some(0.0),
                    };
                }
                if let Some(Doubt::Again(told)) = doubt {
                    pending.push_str(told);
                    did.push(Did::NotDone);
                } else if let Some(Doubt::Do(told, step)) = doubt {
                    pending.push_str(told);
                    next = Some(*step);
                } else if !saving && let Some(step) = not_saved(request, &did, after.as_deref()) {
                    saving = true;
                    pending.push_str(&told_to_save(&step));
                    next = Some(step);
                } else {
                    match self
                        .judge_done(
                            request,
                            &summary,
                            shown.as_deref(),
                            &attempts,
                            &mut esc,
                            report,
                        )
                        .await
                    {
                        Judged::Done => {
                            report.saved = self.save(
                                recorder,
                                heal.as_ref(),
                                clean,
                                request,
                                started.elapsed(),
                            );
                            return TaskOutcome::Done { summary };
                        }
                        Judged::Again { text, advice } => {
                            pending.push_str(&text);
                            did.push(Did::NotDone);
                            hint = advice;
                        }
                        Judged::End(o) => return o,
                    }
                }
            }
            screen = after;
        }
        TaskOutcome::GaveUp {
            reason: format!("not done after {most} planner turns"),
        }
    }

    /// The screen now: a snapshot (`fresh`, if one was just taken), where
    /// keys go and, with `picture`, a masked screenshot.
    async fn look(
        &self,
        fresh: Option<Arc<Snapshot>>,
        picture: bool,
    ) -> (Option<Arc<Snapshot>>, Option<KeysGoTo>, Option<Vec<u8>>) {
        let screen = match fresh {
            Some(s) => Some(s),
            None => self.engine.observe().await.ok(),
        };
        let keys = self.engine.keys_go_to().await;
        let jpeg = match self.config.screenshots.filter(|_| picture) {
            Some(o) => match self
                .engine
                .masked_screenshot(self.engine.config().screen)
                .await
            {
                Ok(frame) => {
                    tokio::task::spawn_blocking(move || frame.to_jpeg(o.max_side, o.quality))
                        .await
                        .ok()
                        .and_then(Result::ok)
                }
                Err(_) => None,
            },
            None => None,
        };
        (screen, keys, jpeg)
    }

    /// One planner turn: the plan streams into a batch, each action
    /// running as it arrives. A batch that stops early stops the planner
    /// too, and so does the task's stop. `keys`: where they went on the
    /// screen that the planner is shown. `opened`: what was opened already,
    /// though the planner cannot see it. A plan that begins with that goes
    /// on from there. `forms`: what the task has filled in.
    async fn planner_turn(
        &self,
        planner: &dyn Planner,
        req: &PlanRequest,
        turn: u32,
        keys: Option<KeysGoTo>,
        opened: &[Action],
        forms: &Arc<Forms>,
    ) -> Ran {
        let (tx, mut rx) = mpsc::channel::<Action>(MAX_BATCH_LEN);
        let mut notes = Vec::new();
        let progress = self.progress.clone();
        let mode = self.config.mode;
        let again = AtomicBool::new(false);
        let circles = AtomicBool::new(false);
        let run = async {
            // A batch starts with the first action: a reply in words runs
            // none.
            let mut first = rx.recv().await?;
            while is_open(&first, opened) {
                again.store(true, Ordering::Relaxed);
                first = rx.recv().await?;
            }
            let did = req.task.as_ref().map_or(&[][..], |t| &t.did);
            if third_round(did, &first) {
                circles.store(true, Ordering::Relaxed);
                return None;
            }
            let (run_tx, run_rx) = mpsc::channel::<Action>(MAX_BATCH_LEN);
            forms.next_steps(planner.fills_in());
            let batch = self.engine.run_planned(
                format!("task-{turn}"),
                mode,
                run_rx,
                keys,
                Some(forms.clone()),
                self.events.clone(),
                self.stop.batch_cancel(),
            );
            let feed = async move {
                let mut taken = Vec::new();
                let mut next = Some(first);
                while let Some(a) = next {
                    if run_tx.send(a.clone()).await.is_err() {
                        break;
                    }
                    taken.push(a);
                    next = tokio::select! {
                        biased;
                        () = run_tx.closed() => None,
                        a = rx.recv() => a,
                    };
                }
                taken
            };
            let (result, taken) = tokio::join!(batch, feed);
            Some((taken, result))
        };
        let mut plan = Box::pin(stream_plan(planner, req, tx, |n: String| {
            if let Some(p) = &progress {
                let _ = p.send(Progress::Note { text: n.clone() });
            }
            notes.push(n);
        }));
        let mut run = Box::pin(run);
        let mut stop = self.stop.tx.subscribe();
        let kill = self.engine.kill_switch().token();
        let mut plan_out: Option<Result<PlanTurn, TurnError>> = None;
        let mut run_out: Option<Option<(Vec<Action>, BatchResult)>> = None;
        loop {
            tokio::select! {
                p = &mut plan, if plan_out.is_none() => {
                    if matches!(p, Err(TurnError::Refused { .. })) {
                        // Not a complete plan: what it started stops.
                        self.stop.batch_cancel().cancel(AbortCause::ClientRequest);
                    }
                    plan_out = Some(p);
                }
                r = &mut run, if run_out.is_none() => {
                    let early = r.as_ref().is_some_and(|(_, b)| !b.is_completed());
                    run_out = Some(r);
                    if early && plan_out.is_none() {
                        break;
                    }
                }
                () = TaskStop::stopped(&mut stop), if plan_out.is_none() => break,
                () = kill.cancelled(), if plan_out.is_none() => {
                    // Esc×2, the menu's Stop or a client's abort: the
                    // task ends with the batch.
                    let cause = self
                        .engine
                        .kill_switch()
                        .cause()
                        .unwrap_or(AbortCause::DoubleEscape);
                    self.stop.stop(cause);
                    break;
                }
            }
            if plan_out.is_some() && run_out.is_some() {
                break;
            }
        }
        // The plan cut off here is dropped: its request is cancelled, and
        // the batch's channel closes behind what it was given.
        drop(plan);
        let run_out = match run_out {
            Some(r) => r,
            None => run.await,
        };
        let (actions, result) = match run_out {
            Some((taken, result)) => (taken, Some(result)),
            None => (Vec::new(), None),
        };
        Ran {
            plan: plan_out,
            actions,
            result,
            notes,
            again: again.load(Ordering::Relaxed),
            circles: circles.load(Ordering::Relaxed),
        }
    }

    /// Ask the gate whether the screen shows the task done.
    async fn judge_done(
        &self,
        request: &str,
        summary: &str,
        screen: Option<&Snapshot>,
        attempts: &[String],
        esc: &mut Escalation,
        report: &mut TaskReport,
    ) -> Judged {
        let (Some(gate), Some(screen)) = (self.gate, screen) else {
            return Judged::Done;
        };
        self.tell(Progress::Checking);
        let q = done_question(request, summary, screen);
        let started = Instant::now();
        let frame = if gate.sees() {
            let shot = self.engine.masked_screenshot(self.engine.config().screen);
            match self.unless_stopped(shot).await {
                Ok(f) => f.ok(),
                Err(cause) => return Judged::End(TaskOutcome::Stopped { cause }),
            }
        } else {
            None
        };
        report.usage.gate_calls += 1;
        let asked = match self.unless_stopped(gate.ask(&q, frame.as_ref())).await {
            Ok(a) => a,
            // Not a "done": stopped while the gate was asked.
            Err(cause) => return Judged::End(TaskOutcome::Stopped { cause }),
        };
        let check = match asked {
            Ok(d) => DoneCheck {
                p_done: d.p(&q, DONE),
                model: d.model,
                calibrated: d.calibrated,
                error: None,
                elapsed_ms: millis(started.elapsed()),
            },
            // The gate is a second opinion: without it, the planner's word
            // stands.
            Err(e) => DoneCheck {
                p_done: None,
                model: gate.model().to_string(),
                calibrated: false,
                error: Some(e.to_string()),
                elapsed_ms: millis(started.elapsed()),
            },
        };
        let p = check.p_done;
        report.checks.push(check);
        let Some(p) = p.filter(|p| p.is_finite()) else {
            return Judged::Done;
        };
        if p >= self.config.done_threshold {
            return Judged::Done;
        }
        let mut text = format!(
            "A check of the screen does not show the task done (it gives it {:.0}%). Look \
             again: finish what is missing, or say what stops you.\n",
            p * 100.0
        );
        let mut advice = None;
        match esc.observe(Signal::DoneNotCorroborated) {
            Escalate::No => {}
            Escalate::Ask(stuck) => {
                match self
                    .advise(request, &stuck, attempts, Some(screen), esc, report)
                    .await
                {
                    Ok(a) => {
                        if let Some(a) = &a {
                            text.push_str(&told(&stuck, a));
                        }
                        advice = a;
                    }
                    Err(cause) => return Judged::End(TaskOutcome::Stopped { cause }),
                }
            }
            Escalate::BudgetSpent(_) => {
                return Judged::End(TaskOutcome::Unconfirmed {
                    summary: summary.to_string(),
                    p_done: Some(p),
                });
            }
        }
        Judged::Again { text, advice }
    }

    /// Ask the advisor, if there is one. What it said, or why the task was
    /// stopped while it was asked.
    async fn advise(
        &self,
        request: &str,
        stuck: &Stuck,
        attempts: &[String],
        screen: Option<&Snapshot>,
        esc: &mut Escalation,
        report: &mut TaskReport,
    ) -> Result<Option<String>, AbortCause> {
        let Some(advisor) = self.advisor else {
            return Ok(None);
        };
        self.tell(Progress::Advising {
            why: stuck.to_string(),
        });
        let outline = screen.map(Snapshot::to_compact_text).unwrap_or_default();
        let started = Instant::now();
        let asked = self
            .unless_stopped(advisor.advise(&AdviceRequest {
                goal: request,
                stuck,
                attempts,
                screen: &outline,
            }))
            .await?;
        report.usage.advisor_calls += 1;
        Ok(match asked {
            Ok(a) => {
                esc.spent(&a.usage);
                let tokens = tokens_of(&a.usage);
                report.usage.advisor_tokens += tokens;
                let text = a.text.trim().to_string();
                report.advice.push(AdviceReport {
                    why: stuck.to_string(),
                    model: a.model,
                    text: a.text,
                    error: None,
                    tokens,
                    elapsed_ms: millis(a.elapsed),
                });
                Some(text)
            }
            Err(e) => {
                report.advice.push(AdviceReport {
                    why: stuck.to_string(),
                    model: advisor.model().to_string(),
                    text: String::new(),
                    error: Some(e.to_string()),
                    tokens: 0,
                    elapsed_ms: millis(started.elapsed()),
                });
                None
            }
        })
    }

    /// Keep the run: heal the playbook it finished, or record a new one.
    fn save(
        &self,
        mut recorder: Recorder,
        heal: Option<&Heal>,
        clean: bool,
        request: &str,
        took: Duration,
    ) -> Option<Saved> {
        let store = self.store?;
        if heal.is_none() && self.config.record.is_none() {
            return None;
        }
        if !clean {
            return Some(Saved::Skipped {
                reason: "a batch failed on the way: only clean runs are kept".into(),
            });
        }
        let saved = match heal {
            Some(h) => {
                // Its numbers as stored now (the replay was just counted).
                let base = store
                    .load(&h.base.name)
                    .ok()
                    .filter(|p| p.version == h.base.version)
                    .unwrap_or_else(|| h.base.clone());
                recorder
                    .heal(&base, h.drift.kept(), h.drift.check)
                    .map_err(|e| e.to_string())
                    .and_then(|p| {
                        store
                            .save(&p)
                            .map(|_| Saved::Healed {
                                name: p.name.clone(),
                                version: p.version,
                            })
                            .map_err(|e| e.to_string())
                    })
            }
            None => {
                let name = match self.config.record.as_deref().map(str::trim) {
                    Some(n) if !n.is_empty() => n.to_string(),
                    _ => slug_of(request),
                };
                if recorder.steps() == 0 {
                    Err("nothing was done on the screen".to_string())
                } else if store.path(&name).is_ok_and(|p| p.exists()) {
                    Err(format!("a playbook named {name} exists"))
                } else {
                    recorder.took(u64::try_from(took.as_millis()).unwrap_or(u64::MAX));
                    recorder
                        .finish(&name)
                        .map_err(|e| e.to_string())
                        .and_then(|p| {
                            store
                                .save(&p)
                                .map(|_| Saved::Recorded {
                                    name: p.name.clone(),
                                    version: p.version,
                                })
                                .map_err(|e| e.to_string())
                        })
                }
            }
        };
        Some(match saved {
            Ok(s) => {
                if let Saved::Recorded { name, version } | Saved::Healed { name, version } = &s {
                    self.tell(Progress::Saved {
                        name: name.clone(),
                        version: *version,
                    });
                }
                s
            }
            Err(reason) => Saved::Skipped { reason },
        })
    }
}

/// What one planner turn did.
struct Ran {
    /// How the plan ended (`None`: cut off, by the batch or a stop).
    plan: Option<Result<PlanTurn, TurnError>>,
    /// The actions the engine was given.
    actions: Vec<Action>,
    result: Option<BatchResult>,
    notes: Vec<String>,
    /// The plan began with what was open already.
    again: bool,
    /// It was to do for the third time what it did twice ([`third_round`]).
    circles: bool,
}

/// Whether `a` puts something else on the screen, whatever is on it.
fn opens(a: &Action) -> bool {
    matches!(a, Action::OpenApp { .. } | Action::Navigate { .. })
}

/// Whether `a` would open what is open: the last of what was `opened`, or
/// the app that it is in.
fn is_open(a: &Action, opened: &[Action]) -> bool {
    let is_app = |a: &&Action| matches!(a, Action::OpenApp { .. });
    match a {
        Action::OpenApp { .. } => opened.iter().rev().find(is_app) == Some(a),
        a => opens(a) && opened.last() == Some(a),
    }
}

/// Would `next` begin the same steps for the third time, a text to fill in
/// among them? What came of the first two rounds may be out of sight: an event
/// that was added next week. A model that looks for it adds another each time.
fn third_round(did: &[Did], next: &Action) -> bool {
    let done = did.iter().filter_map(|d| match d {
        Did::Step {
            action,
            failed: None,
            ..
        } => Some(&**action),
        _ => None,
    });
    let done: Vec<&Action> = done.collect();
    (1..=done.len() / 2).any(|n| {
        let (before, last) = done[done.len() - 2 * n..].split_at(n);
        let twice = before.iter().zip(last).all(|(a, b)| alike(a, b));
        twice && alike(last[0], next) && last.iter().any(|a| words(a).is_some())
    })
}

/// Do both do the same, to what goes by the same name?
fn alike(a: &Action, b: &Action) -> bool {
    words(a) == words(b) && attempt_line(0, a, None) == attempt_line(0, b, None)
}

/// What a step writes.
fn words(a: &Action) -> Option<&str> {
    match a {
        Action::SetValue { value, .. } => Some(value),
        Action::Type { text, .. } => Some(text),
        _ => None,
    }
}

/// Whether `e` only says that no app goes by the name.
fn is_about_no_app(e: &BatchEvent) -> bool {
    matches!(
        e,
        BatchEvent::Step(StepReport {
            outcome: StepOutcome::Failed {
                error: StepError::NoSuchApp { .. }
            },
            ..
        })
    )
}

/// The end of a task that cannot see what it does, after it `opened` this.
fn unseen(opened: Option<&Action>) -> TaskOutcome {
    let opened = match opened {
        Some(Action::OpenApp { name }) => name.clone(),
        Some(Action::Navigate { .. }) => "the page".into(),
        _ => {
            return TaskOutcome::Stuck {
                reason: "what is on the screen cannot be read".into(),
            };
        }
    };
    TaskOutcome::Unseen { opened }
}

enum Judged {
    Done,
    /// Not done: tell the planner this. `advice` is the advisor's part of
    /// it, if it was asked.
    Again {
        text: String,
        advice: Option<String>,
    },
    End(TaskOutcome),
}

/// The advisor's words, as the conversation gives them to the planner.
fn told(stuck: &Stuck, advice: &str) -> String {
    format!("Advice from a second model, because {stuck}: {advice}\n")
}

/// What a reply in words says.
#[derive(Debug, PartialEq)]
enum Said {
    Done(String),
    Question(String),
    Unconfirmed(String),
}

/// The reply's last line of prose.
fn last_prose(text: &str) -> &str {
    text.lines()
        .map(str::trim)
        .rfind(|l| {
            !l.is_empty()
                && !l.starts_with('{')
                && !l.starts_with('[')
                && !l.starts_with(']')
                && !l.starts_with("```")
        })
        .unwrap_or("")
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| s[prefix.len()..].trim())
}

/// A reply with no actions: a question for the user, or "done". `None`
/// when it has no words at all: nothing, or only brackets and fences
/// (`[]`).
fn classify(text: &str) -> Option<Said> {
    let line = last_prose(text);
    if line.is_empty() {
        return None;
    }
    if let Some(q) = strip_prefix_ci(line, "question:") {
        return Some(Said::Question(q.to_string()));
    }
    if let Some(d) = strip_prefix_ci(line, "done:") {
        return Some(Said::Done(d.to_string()));
    }
    if let Some(u) = strip_prefix_ci(line, "unconfirmed:") {
        return Some(Said::Unconfirmed(u.to_string()));
    }
    Some(if line.ends_with('?') {
        Said::Question(line.to_string())
    } else {
        Said::Done(line.to_string())
    })
}

/// Whether a line of a plan's prose is its verdict (`Done:`, `Question:`,
/// `Unconfirmed:`): the task's outcome tells the user that, better than a note
/// would.
pub fn is_verdict(line: &str) -> bool {
    let line = line.trim();
    ["done:", "question:", "unconfirmed:"]
        .iter()
        .any(|p| strip_prefix_ci(line, p).is_some())
}

/// `request` once the user has answered the question it ended with
/// ([`TaskOutcome::NeedsUser`]): a request for a new task, that says both.
pub fn with_answer(request: &str, question: &str, answer: &str) -> String {
    let one_line = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    format!(
        "{} (You asked: \"{}\" My answer: {})",
        one_line(request),
        truncate(&one_line(question), 300),
        one_line(answer)
    )
}

/// A plan whose last line says it is done.
fn claims_done(text: &str) -> Option<String> {
    strip_prefix_ci(last_prose(text), "done:").map(str::to_string)
}

/// The decision gate's question: does the screen show the goal reached?
fn done_question(goal: &str, claim: &str, screen: &Snapshot) -> Question {
    let mut context = format!("Goal: {}\n", goal.trim());
    if !claim.trim().is_empty() {
        context.push_str(&format!(
            "The agent says: {}\n",
            truncate(claim.trim(), 200)
        ));
    }
    context.push_str("The screen:\n");
    context.push_str(&truncate(&screen.to_shown_text(), 3000));
    Question {
        kind: QuestionKind::Done,
        context: context.trim_end().to_string(),
        instructions: "Does the screen show that the goal has been reached?".into(),
        choices: vec![
            Choice::new(DONE, "Yes: what the screen shows means the goal is reached"),
            Choice::new(
                "not_done",
                "No: the goal is not reached, or the screen does not show it",
            ),
        ],
    }
}

/// The screen, as the planner reads it.
/// Said in place of a screen that is only the terminal of the request.
const OWN_TERMINAL: &str = "The terminal this was asked from is in front. What it shows is left \
                            out, because it is no part of the task. Open the app the task needs.";

/// The process of the terminal in front, if one is.
fn terminal_in_front(screen: &Snapshot) -> Option<i32> {
    let (_, app) = screen.apps.iter().find(|(_, a)| is_terminal(a))?;
    app.pid
}

/// `screen` as the models get it: only the app's name, if it is the
/// terminal the request was typed into (`own`).
fn without_terminal(screen: Option<&Arc<Snapshot>>, own: bool) -> Option<Arc<Snapshot>> {
    let s = screen?;
    if !own || !s.apps.iter().any(|(_, a)| is_terminal(a)) {
        return Some(s.clone());
    }
    let mut s = Snapshot::clone(s);
    s.elements.clear();
    for (_, app) in &mut s.apps {
        // The title can hold the command, and so the request.
        *app = AppContext {
            window_title: None,
            ..app.clone()
        };
    }
    Some(Arc::new(s))
}

fn screen_text(screen: Option<&Snapshot>) -> String {
    match screen {
        Some(s) => format!(
            "The screen (snapshot s{}):\n{}",
            s.generation,
            s.to_compact_text()
        ),
        None => "The screen could not be read.".into(),
    }
}

/// What the planner is told about a drifted playbook. Parameters it knows
/// are named; secret ones are not.
fn heal_brief(h: &Heal, args: &Args) -> String {
    let d = &h.drift;
    let keep = d.kept().min(h.base.steps.len());
    let mut s = format!(
        "A recorded playbook for this task (“{}”) ran first.",
        h.base.name
    );
    if keep > 0 {
        s.push_str(&format!(" It did its first {keep} steps:\n"));
        for (i, step) in h.base.steps[..keep].iter().enumerate() {
            s.push_str(&format!("{}. {}\n", i + 1, step.summary()));
        }
    } else {
        s.push('\n');
    }
    let public: Vec<String> = h
        .base
        .params
        .iter()
        .filter(|p| !p.secret)
        .filter_map(|p| args.get(&p.name).map(|v| format!("{{{}}} = “{v}”", p.name)))
        .collect();
    if !public.is_empty() {
        s.push_str(&format!("with {}.\n", public.join(", ")));
    }
    if d.check {
        s.push_str(&format!(
            "After step {} ({}), what it waits for did not come: {}.\n",
            d.step + 1,
            d.what,
            d.error
        ));
    } else {
        s.push_str(&format!(
            "It stopped at step {} ({}): {}.\n",
            d.step + 1,
            d.what,
            d.error
        ));
    }
    s.push_str("Go on from the screen below. What you do will update the playbook.\n");
    s
}

/// The actions a cut-off reply had handed over, as the conversation keeps
/// them.
fn taken_reply(notes: &[String], actions: &[Action]) -> Reply {
    let mut text = String::new();
    for n in notes {
        text.push_str(n);
        text.push('\n');
    }
    for a in actions {
        text.push_str(&serde_json::to_string(a).unwrap_or_default());
        text.push('\n');
    }
    Reply { text, native: None }
}

/// An action's target, by the name the planner gave it.
fn target_name(a: &Action) -> String {
    let t: Option<&Target> = match a {
        Action::Click { target, .. }
        | Action::FocusOrClick { target }
        | Action::Press { target }
        | Action::Focus { target }
        | Action::SetValue { target, .. }
        | Action::Highlight { target, .. } => Some(target),
        Action::Type { target, .. }
        | Action::Key { target, .. }
        | Action::Scroll { target, .. } => target.as_ref(),
        Action::Drag { from, .. } => Some(from),
        _ => None,
    };
    match t {
        Some(t) => t
            .label
            .clone()
            .or_else(|| t.vla_hint.clone())
            // Without the snapshot's number, which is another one each turn:
            // the same step would never look the same.
            .or_else(|| t.element.map(|e| format!("element {}", e.index)))
            .unwrap_or_else(|| a.op_name().to_string()),
        None => a.op_name().to_string(),
    }
}

/// A step that opened an app, by the name that app has here: asked for
/// "To Do", the desktop may have opened "Endeavour". A small model that
/// reads one name in the history and another on the screen takes the app
/// for the wrong one, and opens it again. `None`: as it was asked.
fn as_called_here(a: &Action, done: &StepReport, screen: Option<&Snapshot>) -> Option<Action> {
    let Action::OpenApp { .. } = a else {
        return None;
    };
    // The runner reports the app by its id, or else its name.
    let opened = done.detail.as_deref()?;
    let app = screen?
        .apps
        .iter()
        .map(|(_, app)| app)
        .find(|app| app.bundle_id.as_deref().unwrap_or(&app.name) == opened)?;
    (!app.name.trim().is_empty()).then(|| Action::OpenApp {
        name: app.name.clone(),
    })
}

/// How a step ended, in words.
fn outcome_text(o: &StepOutcome) -> String {
    match o {
        StepOutcome::Done => "done".into(),
        StepOutcome::WouldRun => "would run".into(),
        StepOutcome::Failed { error } => format!("failed: {error}"),
        StepOutcome::Denied => "declined by the user".into(),
        StepOutcome::Aborted => "stopped".into(),
    }
}

/// One step, as the advisor reads it: never the text typed.
fn attempt_line(turn: u32, a: &Action, outcome: Option<String>) -> String {
    let what = match a {
        Action::Type { text, .. } => format!("type {} characters", text.chars().count()),
        Action::SetValue { value, target } => format!(
            "set “{}” to {} characters",
            target_name(&Action::Focus {
                target: target.clone()
            }),
            value.chars().count()
        ),
        Action::Key { combo, .. } => format!("key {combo}"),
        Action::Navigate { url } => format!("navigate to {}", truncate(url, 80)),
        Action::OpenApp { name } => format!("open {name}"),
        Action::Tool { tool } => format!("tool {}", tool.name()),
        _ => format!("{} “{}”", a.op_name(), target_name(a)),
    };
    format!(
        "turn {turn}: {what}: {}",
        outcome.as_deref().unwrap_or("not reached")
    )
}

/// What a step presses, once or twice.
fn pressed(action: &Action) -> Option<&Target> {
    match action {
        Action::Click {
            target,
            button: MouseButton::Left,
            ..
        }
        | Action::Press { target }
        | Action::FocusOrClick { target } => Some(target),
        _ => None,
    }
}

/// What to tell the user if a page wants to know whether a person is there: a
/// step would have said so, or waited in vain for the page behind it.
fn for_the_user(
    step: Option<&Action>,
    error: &StepError,
    screen: Option<&Snapshot>,
) -> Option<String> {
    let in_the_way = |s: &Snapshot| {
        let mut all = s.elements.iter().enumerate();
        let check = all.find(|(i, e)| {
            interactive(&e.role) && in_page(&s.elements, *i) && is_for_a_person(&e.role, &e.label)
        });
        check.map(|(_, e)| e.label.clone())
    };
    let asks = match error {
        StepError::ForAPerson(asks) => asks.clone(),
        _ if matches!(step, Some(Action::WaitFor { .. })) => in_the_way(screen?)?,
        _ => return None,
    };
    Some(format!(
        "The page wants to know whether a person is there. Please answer “{}” yourself, then \
         ask me again.",
        truncate(asks.trim(), 80)
    ))
}

/// What to try after steps that twice changed nothing, where the reason is
/// plain: among icons and in lists, one press only selects. (After the first
/// time, the thing may well be open already.)
fn way_out(actions: &[Action], screen: Option<&Snapshot>) -> Option<String> {
    let last = actions.last()?;
    if matches!(last, Action::Click { count: 2.., .. }) {
        return None;
    }
    let target = pressed(last)?;
    let screen = screen?;
    let pressed = match (target.element, &target.label) {
        (Some(t), _) => screen.get(t.index)?,
        (None, Some(l)) => screen.elements.iter().find(|e| e.label == *l)?,
        _ => return None,
    };
    if in_a_link(&screen.elements, pressed.token.index as usize) {
        return None;
    }
    let opens = match &pressed.role {
        Role::Row | Role::Cell | Role::Image => true,
        Role::Other(r) => matches!(r.as_str(), "icon" | "list_item" | "tree_item"),
        _ => false,
    };
    let name: Vec<&str> = pressed.label.split_whitespace().take(8).collect();
    (opens && !name.is_empty())
        .then(|| format!("Double-click “{}”.", truncate(&name.join(" "), 80)))
}

/// Is it about a link in a page: is one in it, or around it? One press opens
/// that.
fn in_a_link(elements: &[Element], i: usize) -> bool {
    let link = |k: usize| elements[k].role == Role::Link;
    let mut inside = (i + 1..elements.len()).take_while(|&k| upward(elements, k).any(|a| a == i));
    in_page(elements, i) && (inside.any(link) || upward(elements, i).any(link))
}

/// How to save, if the request says to, something was written, and no step
/// saved: "change Oslo to Bergen and save it" was said to be done with the
/// change. Told to save, a small model began to change it all over again.
pub(crate) fn not_saved(request: &str, did: &[Did], screen: Option<&Snapshot>) -> Option<Action> {
    let wrote = worked(did).any(|a| words(a).is_some() || is_press_on(a, "replace"));
    if order_to_save(request).is_none() || !wrote || has_saved(did) {
        return None;
    }
    // In a terminal the keys stop the output, and a window that cannot be
    // read may be one.
    let screen = screen.filter(|s| !s.apps.iter().any(|(_, a)| is_terminal(a)))?;
    let elements = &screen.elements;
    if let Some(save) = save_button(elements) {
        let target = Target {
            role: Some(save.role.as_str().into()),
            ..Target::label(&save.label)
        };
        return Some(Action::Press { target });
    }
    // A browser saves the page with them.
    if elements.iter().any(|e| e.role == Role::WebArea) {
        return None;
    }
    let combo = if OS == "macOS" { "cmd+s" } else { "ctrl+s" };
    let combo = combo.parse().ok()?;
    Some(Action::Key {
        combo,
        target: None,
    })
}

const SAVE: &str = "Save";

/// The entries of the list that the last step opened, if it is still open. A
/// small model opened one and said that "Option 2" was chosen.
fn open_list<'a>(did: &[Did], screen: Option<&'a Snapshot>) -> Option<Vec<&'a Element>> {
    let all = &screen?.elements;
    let steps = did.iter().rev();
    let last = steps.filter(|d| matches!(d, Did::Step { .. })).take(1);
    let last = last.flat_map(|d| worked(std::slice::from_ref(d))).next()?;
    let name = pressed(last)?.label.as_deref().unwrap_or_default();
    let is_it = |e: &Element| {
        matches!(e.role, Role::ComboBox | Role::PopUpButton) && e.label.trim() == name.trim()
    };
    let is_entry = |e: &Element| match &e.role {
        Role::MenuItem => true,
        Role::Other(r) => matches!(r.as_str(), "list_item" | "option"),
        _ => false,
    };
    let entries = all.iter().enumerate().filter(|(i, e)| {
        let in_it = || upward(all, *i).skip(1).any(|a| is_it(&all[a]));
        is_entry(e) && e.enabled && in_it()
    });
    let entries: Vec<&Element> = entries.map(|(_, e)| e).collect();
    (entries.len() > 1).then_some(entries)
}

/// What to press in the list that was just opened, if `request` names one of its
/// entries and no other.
fn in_the_open_list(request: &str, did: &[Did], screen: Option<&Snapshot>) -> Option<String> {
    let entries = open_list(did, screen)?;
    let asked = format!(" {} ", label_key(request));
    let keys = entries.iter().map(|e| (label_key(&e.label), *e));
    let named = keys.filter(|(key, _)| !key.is_empty() && asked.contains(&format!(" {key} ")));
    let named: Vec<(String, &Element)> = named.collect();
    // "Extra large" has "large" in it.
    let (longest, e) = named.iter().max_by_key(|(key, _)| key.len())?;
    let is_one = named
        .iter()
        .all(|(key, other)| std::ptr::eq(*other, *e) || key != longest && longest.contains(key));
    is_one.then(|| format!("Press “{}”.", e.label.trim()))
}

/// Whether what was filled in last was thrown away: "Cancel" was pressed after
/// it, and nothing was filled in or sent since. A small model said of such an
/// event that it was in the calendar.
pub(crate) fn threw_away(request: &str, did: &[Did]) -> bool {
    const GIVES_UP: [&str; 4] = ["cancel", "discard", "discard changes", "don t save"];
    let is_wanted = |w: &str| {
        ["cancel", "discard", "undo", "abort"]
            .iter()
            .any(|g| w.starts_with(g))
    };
    if label_key(request).split(' ').any(is_wanted) {
        return false;
    }
    let (mut is_filled, mut is_gone) = (false, false);
    for a in worked(did) {
        let label = pressed(a).and_then(|t| t.label.as_deref()).map(label_key);
        let target = match a {
            Action::SetValue { target, .. } => target.label.as_deref(),
            _ => None,
        };
        if words(a).is_some() {
            // What is looked for is not kept anywhere.
            let searches = target.is_some_and(names_a_search);
            (is_filled, is_gone) = (is_filled || !searches, is_gone && searches);
        } else if label.as_deref().is_some_and(|l| GIVES_UP.contains(&l)) {
            (is_filled, is_gone) = (false, is_gone || is_filled);
        } else if saves(a) || is_press_on(a, "save") {
            (is_filled, is_gone) = (false, false);
        } else if is_filled {
            // "Add" and Return end a form that something is in. Elsewhere they
            // may open one.
            const KEEPS: [&str; 8] = [
                "add", "create", "ok", "done", "apply", "update", "insert", "finish",
            ];
            let keeps = |l: &str| KEEPS.contains(&l.split(' ').next().unwrap_or_default());
            let ends = label
                .as_deref()
                .is_some_and(|l| keeps(l) || may_end(l) || sends(l));
            let enters = matches!(a, Action::Key { combo, .. }
                if combo.key == Key::Named(NamedKey::Return));
            is_filled = !ends && !enters;
        }
    }
    is_gone
}

/// The only button that is called "Save".
pub(crate) fn save_button(elements: &[Element]) -> Option<&Element> {
    let mut buttons = elements.iter().filter(|e| {
        e.role == Role::Button && e.enabled && e.label.trim().eq_ignore_ascii_case(SAVE)
    });
    buttons.next().filter(|_| buttons.next().is_none())
}

/// The steps that worked.
fn worked(did: &[Did]) -> impl Iterator<Item = &Action> {
    did.iter().filter_map(|d| match d {
        Did::Step {
            action,
            failed: None,
            ..
        } => Some(&**action),
        _ => None,
    })
}

/// Whether `a` presses something whose name starts with `name`.
fn is_press_on(a: &Action, name: &str) -> bool {
    let label = pressed(a).and_then(|t| t.label.as_deref());
    label.is_some_and(|l| l.trim().to_lowercase().starts_with(name))
}

/// Whether one of these steps saved.
pub(crate) fn has_saved(did: &[Did]) -> bool {
    worked(did).any(|a| saves(a) || is_press_on(a, "save"))
}

/// Whether `a` is the shortcut that saves.
pub(crate) fn saves(a: &Action) -> bool {
    matches!(a, Action::Key { combo, .. }
        if combo.key == Key::Char('s') && !combo.mods.is_empty())
}

/// The same, for a planner that reads the conversation.
fn told_to_save(step: &Action) -> String {
    let way = match step {
        Action::Key { combo, .. } => combo.to_string(),
        _ => format!("“{SAVE}”"),
    };
    format!("The task says to save, and nothing was saved yet. Save it with {way}.\n")
}

/// Which word of `request` begins an order to save what was written: "and save
/// it", "then save the file". A note that says "save the date" is none.
pub(crate) fn order_to_save(request: &str) -> Option<usize> {
    const WHAT: &[&str] = &[
        "it",
        "them",
        "this",
        "that",
        "as",
        "all",
        "file",
        "document",
        "note",
        "text",
        "changes",
        "sheet",
        "spreadsheet",
    ];
    let words = plain_words(request);
    let mut saves = (0..words.len()).filter(|&i| words[i] == "save");
    saves.find(|&i| {
        let before = i.checked_sub(1).map_or("then", |i| words[i].as_str());
        let mut after = words[i + 1..].iter().map(String::as_str);
        let what = after.find(|w| !["the", "my"].contains(w));
        ["and", "then"].contains(&before) && what.is_none_or(|w| WHAT.contains(&w))
    })
}

/// The words of a request, without their punctuation.
fn plain_words(request: &str) -> Vec<String> {
    let bare = |w: &str| {
        w.trim_matches(|c: char| !c.is_alphanumeric())
            .to_lowercase()
    };
    request.split_whitespace().map(bare).collect()
}

/// The folders that file managers list beside every other one.
const PLACES: &[&str] = &[
    "Documents",
    "Downloads",
    "Desktop",
    "Pictures",
    "Music",
    "Movies",
    "Videos",
];

/// Whether something is called what one of [`PLACES`] is. Also "Documents -
/// File Explorer", "Documents — Dolphin" and "Documents (pinned)".
fn is_place(name: &str, place: &str) -> bool {
    let (n, rest) = name.split_at_checked(place.len()).unwrap_or_default();
    n.eq_ignore_ascii_case(place)
        && (rest.is_empty() || [" - ", " — ", " ("].iter().any(|s| rest.starts_with(s)))
}

/// Was something pressed that is called so?
fn has_pressed(did: &[Did], is: impl Fn(&str) -> bool) -> bool {
    let label = |a| pressed(a).and_then(|t| t.label.as_deref());
    worked(did).filter_map(label).any(is)
}

/// What leads to the folder that a new one goes into ("make a new folder
/// called Trip in Documents"), while the file manager shows another. A small
/// model may make it right where it is, and say that it is done.
fn way_there(request: &str, did: &[Did], screen: Option<&Snapshot>) -> Option<String> {
    let screen = screen?;
    let (_, app) = screen.apps.first()?;
    if !is_file_manager(app) {
        let way = way_to_save(request, did, screen)?;
        return Some(format!("Press “{}”.", truncate(&way.label, 80)));
    }
    let place = new_folder_in(request)?;
    let is = |name: &str| is_place(name, place);
    // The Finder without a window is the desktop.
    let shows = match app.window_title.as_deref().unwrap_or_default() {
        "" => place == "Desktop",
        title => is(title),
    };
    if shows || has_pressed(did, is) {
        return None;
    }
    let way = screen.elements.iter().find(|e| {
        let leads = match &e.role {
            Role::Row | Role::Cell | Role::MenuItem | Role::Link => true,
            Role::Other(r) => matches!(r.as_str(), "list_item" | "tree_item"),
            _ => false,
        };
        leads && e.enabled && is(&e.label)
    })?;
    let how = if among_files(screen, way) {
        "Double-click"
    } else {
        "Press"
    };
    Some(format!("{how} “{}”.", way.label))
}

/// What leads to the folder that a file is to be saved in ("make a text file
/// called ideas.txt in Documents"), while another one is chosen beside it. A
/// small model may save it there, and say that it is in the right one.
fn way_to_save<'a>(request: &str, did: &[Did], screen: &'a Snapshot) -> Option<&'a Element> {
    let all = &screen.elements;
    let saves = |e: &Element| e.role == Role::Button && e.label.trim().eq_ignore_ascii_case(SAVE);
    if !all.iter().any(saves) {
        return None;
    }
    let place = saved_in(request)?;
    // GTK calls a folder by its path, and the desktop "Open the contents of
    // your desktop in a folder", with its name on the picture.
    let is = |name: &str| is_place(name.rsplit('/').next().unwrap_or(name), place);
    let says = |i: usize, e: &Element| {
        let on_it = matches!(e.role, Role::Image | Role::StaticText) && is(&e.label);
        let mut up = upward(all, i).skip(1);
        let row = |a: usize| listed(&all[a]);
        let held_by = up.find(|&a| row(a) || all[a].role == Role::Cell);
        held_by.filter(|&a| on_it && row(a))
    };
    let by_what_it_says: Vec<usize> = (0..all.len()).filter_map(|i| says(i, &all[i])).collect();
    let leads = |i: &usize| listed(&all[*i]) && (is(&all[*i].label) || by_what_it_says.contains(i));
    let way = &all[(0..all.len()).find(leads)?];
    let chosen = all
        .iter()
        .any(|e| listed(e) && e.parent == way.parent && e.selected);
    let new = way.enabled && !way.selected && !has_pressed(did, |l| l == way.label);
    (chosen && new).then_some(way)
}

/// The step that leads there, which needs no model. One saved the file where it
/// was, whatever it was told. If that does not work, it is left to the model.
fn to_the_folder(request: &str, did: &[Did], screen: Option<&Snapshot>) -> Option<Action> {
    let screen = screen.filter(|s| !s.apps.first().is_some_and(|(_, a)| is_file_manager(a)))?;
    let way = way_to_save(request, did, screen)?;
    let target = Target {
        element: Some(way.token),
        ..Target::label(&way.label)
    };
    let step = Action::Press { target };
    let tried = did.iter().any(|d| {
        let Did::Step { action, .. } = d else {
            return false;
        };
        pressed(action).and_then(|t| t.label.as_deref()) == Some(&*way.label)
    });
    (!tried).then_some(step)
}

/// Return once more, if the screen changed just as it was to be pressed: some
/// apps of the Mac open a small window then that offers to complete what was
/// written. The words are still in the field, and nothing came of them. A small
/// model said that the reminder was on the list, which was gone with the app.
/// In other apps the model gets to look again: Endeavour had got the words in
/// the field for a new task, where an old one was to be ticked.
fn return_again(did: &[Did], screen: Option<&Snapshot>) -> Option<Action> {
    let screen = screen?;
    let (_, app) = screen.apps.first()?;
    if !app.bundle_id.as_deref()?.starts_with("com.apple.") {
        return None;
    }
    let [.., wrote, refused] = did else {
        return None;
    };
    let Did::Step {
        action: wrote,
        failed: None,
        ..
    } = wrote
    else {
        return None;
    };
    let Did::Step {
        action: refused,
        failed: Some(StepError::Token(TokenError::Invalidated { .. })),
        ..
    } = refused
    else {
        return None;
    };
    let Action::Key { combo, .. } = &**refused else {
        return None;
    };
    let words = words(wrote).filter(|w| !w.trim().is_empty())?;
    let all = &screen.elements;
    let is_field = |e: &Element| matches!(e.role, Role::TextField | Role::TextArea);
    let holds = |e: &Element| is_field(e) && e.focused && e.value.as_deref() == Some(words);
    let at = all.iter().position(holds)?;
    // What a browser offers there may be what Return would take.
    let plain = combo.key == Key::Named(NamedKey::Return) && combo.mods.is_empty();
    (plain && !in_page(all, at)).then_some(Action::Key {
        combo: *combo,
        target: None,
    })
}

/// Is this an entry in the list beside the files?
fn listed(e: &Element) -> bool {
    match &e.role {
        Role::Row => true,
        Role::Other(r) => r == "tree_item",
        _ => false,
    }
}

/// Which of [`PLACES`] a request wants a file saved in: "save it in my
/// Documents folder", "a text file called ideas.txt on the desktop that says".
/// None, if it names two, or if the place may be a part of what the file says.
fn saved_in(request: &str) -> Option<&'static str> {
    const IN: &[&str] = &[
        "in", "into", "inside", "within", "on", "onto", "to", "under",
    ];
    const SAYS: &[&str] = &["says", "say", "saying", "reads", "write", "type"];
    const FILE: &[&str] = &["save", "file", "document"];
    // "Meet me in Music class" names no folder.
    const THEN: &[&str] = &[
        "folder",
        "directory",
        "and",
        "then",
        "that",
        "which",
        "with",
        "as",
        "called",
        "named",
        "saying",
        "please",
    ];
    let request = unquoted(request);
    let words = plain_words(&request);
    let ends = |w: &str| w.ends_with(['.', ',', ';', ':', '!', '?', ')']);
    let mut found = None;
    // Is this a word of what the file says?
    let mut in_the_text = false;
    for (i, said) in request.split_whitespace().enumerate() {
        let word = words[i].as_str();
        in_the_text = SAYS.contains(&word) || in_the_text && !FILE.contains(&word);
        let Some(place) = PLACES.iter().find(|p| p.eq_ignore_ascii_case(word)) else {
            continue;
        };
        let mut before = words[..i].iter().map(String::as_str).rev();
        let before = before.find(|w| !["my", "the", "your"].contains(w));
        let after = words.get(i + 1).map(String::as_str);
        let goes_on = after.is_none_or(|w| THEN.contains(&w)) || ends(said);
        if in_the_text || !goes_on || !before.is_some_and(|w| IN.contains(&w)) {
            continue;
        }
        if found.is_some_and(|f| f != *place) {
            return None;
        }
        found = Some(*place);
    }
    found
}

/// Whether `e` is one of the files and folders in the middle of a file
/// manager. One press selects it. In the sidebar, one press opens.
fn among_files(screen: &Snapshot, e: &Element) -> bool {
    match &e.role {
        Role::Cell => true,
        Role::Other(r) => r == "list_item",
        // Dolphin has rows in both. The list of the files is called what the
        // folder is, and the one in the sidebar has no name.
        Role::Row => {
            let app = screen
                .apps
                .first()
                .and_then(|(_, app)| app.bundle_id.as_deref());
            let list = e.parent.and_then(|p| screen.get(p));
            app.is_some_and(|b| ["dolphin", "org.kde.dolphin"].contains(&b))
                && list.is_some_and(|l| !l.label.trim().is_empty())
        }
        _ => false,
    }
}

/// Whether `e` is one of [`PLACES`] among the files that a file manager
/// shows. Such a folder is only ever opened: nobody selects "Documents" to
/// move or to rename it.
pub(crate) fn place_among_files(screen: &Snapshot, e: &Element) -> bool {
    let front = screen.apps.first();
    front.is_some_and(|(_, app)| is_file_manager(app))
        && among_files(screen, e)
        && PLACES
            .iter()
            .any(|p| p.eq_ignore_ascii_case(e.label.trim()))
}

/// Which of [`PLACES`] a request wants a new folder in.
fn new_folder_in(request: &str) -> Option<&'static str> {
    let words = plain_words(request);
    let folder = words
        .windows(2)
        .position(|w| w[1] == "folder" && w[0] != "the")?
        + 1;
    let made = ["make", "create", "add", "new"];
    if !words[..folder]
        .iter()
        .rev()
        .take(4)
        .any(|w| made.contains(&w.as_str()))
    {
        return None;
    }
    let mut after = words[folder + 1..].iter().peekable();
    while let Some(w) = after.next() {
        if !["in", "inside", "into", "within", "on"].contains(&w.as_str()) {
            continue;
        }
        after.next_if(|w| ["my", "the", "your"].contains(&w.as_str()));
        let next = after.peek()?;
        if let Some(p) = PLACES.iter().find(|p| p.eq_ignore_ascii_case(next)) {
            return Some(p);
        }
    }
    None
}

/// What the days are that a request names ([`days::named`]), where a day is
/// chosen.
fn the_days(request: &str, today: Option<&str>, screen: Option<&Snapshot>) -> Option<String> {
    days::named(request, today?, &where_a_day_is_chosen(screen?)?)
}

/// The request with a date for "in a month" ([`days::dated`]), where a day is
/// chosen.
fn in_dates(request: &str, today: Option<&str>, screen: Option<&Snapshot>) -> String {
    let chosen = screen.and_then(where_a_day_is_chosen).and(today);
    let dated = chosen.and_then(|today| days::dated(request, today));
    dated.unwrap_or_else(|| request.to_string())
}

/// What the text fields hold, while a calendar or something to choose a date
/// with is on the screen. Elsewhere, a day can be part of what is to be written
/// as it is ("a note: call the plumber on Monday").
fn where_a_day_is_chosen(screen: &Snapshot) -> Option<Vec<&str>> {
    let has = |name: &str, is: fn(&str) -> bool| label_key(name).split(' ').any(is);
    let calendar = screen.apps.iter().any(|(_, a)| {
        let title = a.window_title.as_deref().unwrap_or_default();
        has(&a.name, days::is_a_calendar) || has(title, days::is_a_calendar)
    });
    let asks = |e: &Element| match &e.role {
        Role::Other(role) if role.contains("date") => true,
        Role::Button => days::chooses_a_day(&label_key(&e.label)),
        Role::MenuButton | Role::PopUpButton | Role::ComboBox => {
            has(&e.label, days::asks_for_a_day)
        }
        role => role.is_text_input() && has(&e.label, days::asks_for_a_day),
    };
    if !calendar && !screen.elements.iter().any(asks) {
        return None;
    }
    let fields = screen.elements.iter().filter(|e| e.role == Role::TextField);
    Some(fields.filter_map(|e| e.value.as_deref()).collect())
}

/// Two hints as one.
fn both(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(a), Some(b)) => Some(format!("{a} {b}")),
        (a, b) => a.or(b),
    }
}

/// The press that ends a batch and did nothing that shows: all that is
/// different is what the steps before it wrote into fields. A form that is
/// filled in and still open is not saved, whatever became of the press.
fn lost_press(ran: &[Action], before: &Snapshot, after: &Snapshot) -> Option<usize> {
    use ChangedFields as F;
    let last = ran
        .iter()
        .rposition(|a| changes_screen(std::slice::from_ref(a)))?;
    let (Action::Press { .. } | Action::Click { .. } | Action::FocusOrClick { .. }) = &ran[last]
    else {
        return None;
    };
    let mut written = Vec::new();
    for a in &ran[..last] {
        match a {
            Action::SetValue { target, .. } => written.push(target.element?.index),
            a if changes_screen(std::slice::from_ref(a)) => return None,
            _ => {}
        }
    }
    let d = difference(before, after);
    let by_writing = |c: &deskmage_core::snapshot::ElementChange| {
        let may = match written.contains(&c.previous_index) {
            true => F::VALUE | F::FOCUSED,
            // It had the focus before, or it can be pressed now.
            false if after.elements[c.index as usize].enabled => F::FOCUSED | F::ENABLED,
            false => F::FOCUSED,
        };
        c.fields.0 & !may == 0
    };
    let same = d.added.is_empty() && d.removed.is_empty() && d.changed.iter().all(by_writing);
    (same && !written.is_empty()).then_some(last)
}

/// What is different after some steps. A progress bar that was there before
/// them goes on, and goes away, by itself: GNOME's Text Editor has one for a
/// moment, and a shortcut that did nothing passed for one that worked.
fn difference(before: &Snapshot, after: &Snapshot) -> SnapshotDelta {
    let bar = |s: &Snapshot, i: u32| loading::is_a_bar(&s.elements[i as usize].role);
    let mut d = diff(before, after);
    d.removed.retain(|&i| !bar(before, i));
    d.changed.retain(|c| !bar(after, c.index));
    d
}

/// Whether a batch was meant to change the screen. Many apps show nothing
/// when they save.
fn changes_screen(actions: &[Action]) -> bool {
    actions.iter().filter(|a| !saves(a)).any(|a| {
        matches!(
            a,
            Action::Click { .. }
                | Action::FocusOrClick { .. }
                | Action::Press { .. }
                | Action::SetValue { .. }
                | Action::Type { .. }
                | Action::Key { .. }
                | Action::Scroll { .. }
                | Action::Drag { .. }
                | Action::Navigate { .. }
                | Action::OpenApp { .. }
        )
    })
}

fn tokens_of(u: &Usage) -> u64 {
    if u.total_tokens > 0 {
        u.total_tokens
    } else {
        u.input_tokens + u.output_tokens
    }
}

/// A batch for the report: its observation is the next turn's screen.
fn strip_batch(mut b: BatchResult) -> BatchResult {
    b.observation = None;
    b
}

fn strip_replay(mut r: Replay) -> Replay {
    r.batches = r.batches.into_iter().map(strip_batch).collect();
    if let ReplayOutcome::Drifted(d) = &mut r.outcome {
        d.observation = None;
    }
    r
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(n).collect::<String>())
    }
}

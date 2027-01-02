//! Turn-based planners: a frontier model reads the request, the masked
//! screen and the conversation so far, and streams back a micro-batch of
//! actions. Each action runs the moment its JSON closes
//! ([`stream_plan`] feeds [`pump`]), so step 1 is underway while the
//! model is still writing step 2.
//!
//! One [`Planner`] trait covers every provider:
//!
//! * [`anthropic`]: Claude, through the official Anthropic SDK;
//! * [`openai`]: the OpenAI Responses API;
//! * [`gemini`]: Gemini `streamGenerateContent`;
//! * [`ollama`]: a local Ollama server;
//! * [`compat`]: any OpenAI-compatible Chat Completions server (DeepSeek,
//!   OpenRouter, vLLM, LM Studio, llama.cpp, …).
//!
//! [`compact`] wraps any of them for a small model: a short prompt of its
//! own instead of the conversation, and one step per line instead of JSON.
//! [`local`] is that with a model deskmage runs itself, on this machine.
//! [`log`] writes down what one is asked and answers.
//!
//! The conversation ([`PlanRequest::turns`]) is neutral and append-only, so
//! the router can switch providers between turns. A reply keeps its
//! provider's own record ([`Native`]: thinking blocks, signatures), which
//! goes back verbatim to the same provider. Others get the text.
//!
//! Every adapter streams. Dropping a [`PlanReply`] (barge-in, or a plan the
//! runner refused) closes the connection, and the provider stops
//! generating. Keys travel only in headers, never in URLs or errors, and
//! plain `http://` is accepted only for this machine.
//!
//! Nothing here decides whether an action may run: every action still
//! passes the engine's firewall.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use deskmage_core::action::Action;
use deskmage_core::runner::StepError;
use deskmage_core::snapshot::Snapshot;
use deskmage_core::token::ElementToken;
use serde_json::Value;
use thiserror::Error;
use tokio::sync::{mpsc, oneshot};

use crate::stream::{PumpError, pump};

pub use crate::live::{Attachment, Usage};

pub mod anthropic;
pub mod compact;
pub mod compat;
pub mod gemini;
pub mod local;
pub mod log;
pub mod ollama;
pub mod openai;
pub mod prompt;

pub(crate) mod http;
mod sse;

pub use http::Timeouts;

#[cfg(any(test, feature = "testkit"))]
pub mod mock;

/// A piece of a user turn.
#[derive(Clone, Debug, PartialEq)]
pub enum Part {
    Text(String),
    /// A (masked) screenshot or crop.
    Image(Attachment),
}

/// A provider's own record of a reply, replayed verbatim to that provider.
#[derive(Clone, Debug, PartialEq)]
pub struct Native {
    pub provider: &'static str,
    pub model: String,
    pub content: Value,
}

/// What the model said.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reply {
    pub text: String,
    pub native: Option<Native>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Turn {
    User(Vec<Part>),
    Assistant(Reply),
}

impl Turn {
    pub fn user(text: impl Into<String>) -> Self {
        Turn::User(vec![Part::Text(text.into())])
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlanRequest {
    /// Stable instructions (the action vocabulary and rules). Providers
    /// that cache prefixes reuse it across turns.
    pub system: String,
    /// The conversation, oldest first. It only ever grows: editing an
    /// earlier turn would void the provider's cached prefix and, for
    /// Claude, the reasoning kept from earlier replies.
    pub turns: Vec<Turn>,
    pub max_tokens: u32,
    /// The same task as data, for a planner that words its own prompt
    /// ([`compact`]). The others read `turns`.
    pub task: Option<TaskView>,
    /// What the reply can look like. Only the model on this machine takes it
    /// ([`local`]). The others leave it out.
    pub grammar: Option<Grammar>,
}

/// What a reply can look like, in llama.cpp's notation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Grammar {
    /// Something else than steps. The add-on has taught the model to write
    /// those, so it answers without it.
    Answer(String),
    /// Steps.
    Steps(String),
}

/// A task and where it stands.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TaskView {
    /// What the user asked for.
    pub request: String,
    /// Today's date, where the system can say.
    pub today: Option<String>,
    /// The names of the open apps, where the system can say.
    pub apps: Vec<String>,
    /// What happened so far, oldest first.
    pub did: Vec<Did>,
    /// What to try next, from the advisor or by rule, for one turn.
    pub hint: Option<String>,
    /// The screen now.
    pub screen: Option<Arc<Snapshot>>,
    /// All that the page or the window in front says, with what is out of
    /// view, if the planner asked for it ([`Planner::reads`]).
    pub text: Option<Arc<str>>,
    /// What can be chosen in the closed lists in front, as far as they tell,
    /// if the planner asked for it ([`Planner::lists`]).
    pub entries: Vec<(ElementToken, Vec<String>)>,
    /// The next step, if that is known without a model.
    pub next: Option<Action>,
    /// What to tell the user, if the screen shows that all is done.
    pub ends: Option<String>,
    /// What came to nothing on this very screen, and would once more: steps
    /// without a target, as they are written in the history.
    pub vain: Vec<String>,
}

/// One thing that happened in a task.
#[derive(Clone, Debug, PartialEq)]
pub enum Did {
    /// A step that ran, and why it failed if it did.
    Step {
        action: Box<Action>,
        failed: Option<StepError>,
        /// The screen was the same after the steps it was sent with.
        idle: bool,
    },
    /// A line of prose from the planner.
    Said(String),
    /// It said the task was done, and the screen did not show it.
    NotDone,
}

/// Why a reply ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StopReason {
    /// The model finished.
    Done,
    /// It ran out of output tokens: the plan may be cut short.
    MaxTokens,
    /// The model or a safety system declined. Steps already streamed must
    /// not be taken for a complete plan.
    Refused { category: Option<String> },
    /// Nobody was reading any more, so the request was cancelled.
    Abandoned,
    /// Anything else the provider reported.
    Other(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlanOutcome {
    /// Append it to the conversation for the next turn.
    pub reply: Reply,
    pub stop: StopReason,
    pub usage: Usage,
    /// The model that answered, which a fallback may have changed.
    pub model: String,
    /// Whether it was asked. It is not for steps that only go on with its
    /// last ones.
    pub asked: bool,
    /// From sending the request to the first text of the reply.
    pub first_text: Option<Duration>,
    /// From sending the request to the end of the reply.
    pub total: Duration,
}

#[derive(Clone, Debug, Error, PartialEq)]
pub enum PlannerError {
    #[error("planner configuration: {0}")]
    Config(String),
    #[error("could not reach the planner: {0}")]
    Connect(String),
    #[error("the planner answered {status}: {message}")]
    Status {
        status: u16,
        message: String,
        retry_after: Option<Duration>,
    },
    #[error("the planner timed out {0}")]
    Timeout(&'static str),
    #[error("the planner's reply broke off: {0}")]
    Stream(String),
    #[error("the planner sent something unexpected: {0}")]
    Protocol(String),
}

/// A reply being streamed.
pub struct PlanReply {
    /// The text as it arrives.
    pub text: mpsc::Receiver<String>,
    /// How it ended. It arrives once `text` has closed.
    pub outcome: oneshot::Receiver<Result<PlanOutcome, PlannerError>>,
    /// Cancels the request when dropped.
    pub guard: Cancel,
}

/// Aborts the task streaming a reply (and so its request) when dropped.
pub struct Cancel {
    task: tokio::task::JoinHandle<()>,
    /// What the reply needs until it has ended.
    keep: Option<Box<dyn std::any::Any + Send + Sync>>,
}

impl Cancel {
    /// Keep `what` for as long as this.
    pub(crate) fn keeping(mut self, what: impl std::any::Any + Send + Sync) -> Self {
        debug_assert!(self.keep.is_none(), "one thing is kept");
        self.keep = Some(Box::new(what));
        self
    }
}

impl Drop for Cancel {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl PlanReply {
    /// Read the whole reply.
    pub async fn finish(self) -> Result<PlanOutcome, PlannerError> {
        let PlanReply {
            mut text,
            outcome,
            guard,
        } = self;
        while text.recv().await.is_some() {}
        let out = outcome
            .await
            .unwrap_or_else(|_| Err(PlannerError::Stream("the reply task ended".into())));
        drop(guard);
        out
    }
}

pub type PlanFuture<'a> =
    Pin<Box<dyn Future<Output = Result<PlanReply, PlannerError>> + Send + 'a>>;

/// A turn-based planner.
pub trait Planner: Send + Sync {
    /// The provider, as in [`Native::provider`].
    fn name(&self) -> &'static str;
    /// The model asked for.
    fn model(&self) -> &str;
    /// Whether it looks at pictures. If not, none are taken for it.
    fn sees(&self) -> bool {
        true
    }
    /// How many turns it may take for a task, unless told otherwise.
    fn turns(&self) -> u32 {
        12
    }
    /// Whether it wants all of the text in front for this turn
    /// ([`TaskView::text`]), which takes longer than a look at the screen.
    fn reads(&self, _task: &TaskView) -> bool {
        false
    }
    /// Whether it wants to know for this turn what can be chosen in the lists
    /// in front ([`TaskView::entries`]).
    fn lists(&self, _task: &TaskView) -> bool {
        false
    }
    /// Whether the steps of its last reply fill in a form by rules of their
    /// own, which also say when it may be sent.
    fn fills_in(&self) -> bool {
        false
    }
    /// Whether a question can be answered now, with nothing to load first.
    fn ready(&self) -> bool {
        true
    }
    /// A question may come soon: load what takes a while to load. Returns
    /// at once (it needs a tokio runtime); nothing is asked, and nothing
    /// leaves this computer.
    fn warm(&self) {}
    /// Send the request. Resolves once the provider has accepted it (so a
    /// refused key or a rate limit is an `Err` here); the reply then
    /// streams through the returned [`PlanReply`].
    fn plan<'a>(&'a self, req: &'a PlanRequest) -> PlanFuture<'a>;
}

/// The longest reply kept: far past any model's output limit, so only a
/// server that never stops reaches it.
pub(crate) const MAX_REPLY: usize = 4 * 1024 * 1024;

/// Where an adapter puts the reply's text.
pub(crate) struct TextSink {
    tx: mpsc::Sender<String>,
    started: Instant,
    first: Option<Duration>,
    text: String,
    /// The reply reached [`MAX_REPLY`]: it ends there, cut short.
    full: bool,
}

impl TextSink {
    /// Forward a piece of the reply. False once nobody is reading, or the
    /// reply is too long to read on (its outcome then says it was cut
    /// short, whatever the adapter reports).
    pub(crate) async fn push(&mut self, t: &str) -> bool {
        if t.is_empty() {
            return true;
        }
        if self.text.len() + t.len() > MAX_REPLY {
            self.full = true;
            return false;
        }
        self.first.get_or_insert_with(|| self.started.elapsed());
        self.text.push_str(t);
        self.tx.send(t.to_string()).await.is_ok()
    }

    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    /// The outcome of a reply that ended this way.
    pub(crate) fn outcome(
        self,
        stop: StopReason,
        usage: Usage,
        model: String,
        native: Option<Native>,
    ) -> PlanOutcome {
        PlanOutcome {
            reply: Reply {
                text: self.text,
                native,
            },
            stop: if self.full {
                StopReason::MaxTokens
            } else {
                stop
            },
            usage,
            model,
            asked: true,
            first_text: self.first,
            total: self.started.elapsed(),
        }
    }
}

/// Stream a reply from `run`, which gets the sink for its text. Its errors
/// lose any key a server quoted (see [`http::Redact`]).
pub(crate) fn spawn_reply<F, Fut>(started: Instant, redact: http::Redact, run: F) -> PlanReply
where
    F: FnOnce(TextSink) -> Fut + Send + 'static,
    Fut: Future<Output = Result<PlanOutcome, PlannerError>> + Send + 'static,
{
    let (tx, text) = mpsc::channel(256);
    let (done, outcome) = oneshot::channel();
    let sink = TextSink {
        tx,
        started,
        first: None,
        text: String::new(),
        full: false,
    };
    let task = tokio::spawn(async move {
        let out = run(sink).await.map_err(|e| redact.error(e));
        let _ = done.send(out);
    });
    PlanReply {
        text,
        outcome,
        guard: Cancel { task, keep: None },
    }
}

/// The conversation as providers take it: empty turns dropped (a reply
/// with no text too, whatever its native record: providers reject empty
/// assistant turns), turns of the same speaker merged, starting and ending
/// with the user.
pub(crate) fn conversation(req: &PlanRequest) -> Result<Vec<Turn>, PlannerError> {
    let mut out: Vec<Turn> = Vec::new();
    for t in &req.turns {
        match t {
            Turn::User(parts) => {
                let parts: Vec<Part> = parts
                    .iter()
                    .filter(|p| !matches!(p, Part::Text(s) if s.trim().is_empty()))
                    .cloned()
                    .collect();
                if parts.is_empty() {
                    continue;
                }
                match out.last_mut() {
                    Some(Turn::User(prev)) => prev.extend(parts),
                    _ => out.push(Turn::User(parts)),
                }
            }
            Turn::Assistant(r) => {
                if r.text.trim().is_empty() {
                    continue;
                }
                match out.last_mut() {
                    Some(Turn::Assistant(prev)) => {
                        prev.text.push('\n');
                        prev.text.push_str(&r.text);
                        prev.native = None;
                    }
                    _ => out.push(Turn::Assistant(r.clone())),
                }
            }
        }
    }
    match (out.first(), out.last()) {
        (Some(Turn::User(_)), Some(Turn::User(_))) => Ok(out),
        (None, _) => Err(PlannerError::Config("the conversation is empty".into())),
        (Some(Turn::Assistant(_)), _) => Err(PlannerError::Config(
            "the conversation must start with the user".into(),
        )),
        _ => Err(PlannerError::Config(
            "the conversation must end with the user's turn".into(),
        )),
    }
}

/// The text of a user turn's parts, joined.
pub(crate) fn joined_text(parts: &[Part]) -> String {
    let texts: Vec<&str> = parts
        .iter()
        .filter_map(|p| match p {
            Part::Text(t) => Some(t.as_str()),
            Part::Image(_) => None,
        })
        .collect();
    texts.join("\n\n")
}

/// One planner turn, run into the engine.
#[derive(Debug, PartialEq)]
pub struct PlanTurn {
    /// Actions handed to the runner.
    pub accepted: usize,
    pub outcome: PlanOutcome,
}

#[derive(Debug, Error, PartialEq)]
pub enum TurnError {
    #[error(transparent)]
    Planner(#[from] PlannerError),
    /// The plan text was invalid, or the runner stopped taking actions.
    /// The request was cancelled.
    #[error("{0}")]
    Plan(PumpError),
    /// The model declined. Abort what was already handed over: it is not
    /// a complete plan.
    #[error("the planner declined after {accepted} actions")]
    Refused {
        accepted: usize,
        outcome: Box<PlanOutcome>,
    },
}

/// Ask `planner` for a plan and hand each action to the runner the moment
/// it is complete (see [`pump`]); prose lines go to `on_note`.
pub async fn stream_plan(
    planner: &dyn Planner,
    req: &PlanRequest,
    actions: mpsc::Sender<Action>,
    on_note: impl FnMut(String),
) -> Result<PlanTurn, TurnError> {
    let PlanReply {
        text,
        outcome,
        guard,
    } = planner.plan(req).await?;
    let accepted = match pump(text, actions, on_note).await {
        Ok(n) => n,
        Err(e) => {
            // Stop the model too: nothing more of this plan will run.
            drop(guard);
            return Err(TurnError::Plan(e));
        }
    };
    let outcome = outcome
        .await
        .unwrap_or_else(|_| Err(PlannerError::Stream("the reply task ended".into())))?;
    drop(guard);
    if let StopReason::Refused { .. } = outcome.stop {
        return Err(TurnError::Refused {
            accepted,
            outcome: Box::new(outcome),
        });
    }
    Ok(PlanTurn { accepted, outcome })
}

#[cfg(test)]
mod tests;

//! A model on this machine as the planner: a planning model from
//! [`crate::models`], run by llama.cpp's `llama-server` on a loopback port
//! and asked with the short prompt ([`super::compact`]).
//!
//! The model is loaded with the first question, or when one is expected
//! ([`Planner::warm`]), so a task that a playbook or a rule does loads
//! nothing, and steps that need no model do not wait for it. It is unloaded
//! once nothing has been asked for a while: an app that runs all day does
//! not hold gigabytes all day.

use std::path::PathBuf;
use std::sync::{Arc, Weak};
use std::time::Duration;

use tokio::sync::{Mutex, watch};
use tokio::time::Instant;

use super::compact::{self, CompactPlanner};
use super::compat::{CompatConfig, CompatPlanner};
use super::log::{LoggedPlanner, PlanLog};
use super::{PlanFuture, PlanReply, PlanRequest, Planner, PlannerError, TaskView};
use crate::models::{ModelServer, ServerSpec, kept};

pub const NAME: &str = "local";

/// Tokens the model reads and writes at once: room for the longest short
/// prompt, in any script, and its answer.
pub const CONTEXT: u32 = 16_384;

/// How long the model stays loaded after the last question.
pub const IDLE: Duration = Duration::from_secs(10 * 60);

/// A local planning model. Its server runs only while it is needed, and
/// is stopped when this (and every clone, which shares it) is dropped.
#[derive(Clone)]
pub struct LocalPlanner {
    model: Model,
    /// What needs no model is done without one.
    planner: Arc<CompactPlanner>,
}

/// The model by itself: it answers prompts.
#[derive(Clone)]
struct Model {
    name: Arc<str>,
    spec: ServerSpec,
    idle: Duration,
    log: Option<Arc<PlanLog>>,
    /// Where a note says if another process keeps the model loaded.
    kept_in: Option<PathBuf>,
    slot: Slot,
}

type Slot = Arc<Mutex<Option<Arc<Loaded>>>>;

/// The model, loaded. Its server stops when the last user of this is done.
struct Loaded {
    planner: Arc<dyn Planner>,
    /// When it was last asked something.
    asked: watch::Sender<Instant>,
    /// `None`: another process keeps it.
    _server: Option<std::sync::Mutex<ModelServer>>,
}

impl LocalPlanner {
    /// `model` (its name, for reports), run as `spec` says. Nothing is
    /// started yet.
    pub fn new(model: impl Into<Arc<str>>, spec: ServerSpec) -> Self {
        Self::of(Model {
            name: model.into(),
            spec,
            idle: IDLE,
            log: None,
            kept_in: None,
            slot: Slot::default(),
        })
    }

    fn of(model: Model) -> Self {
        LocalPlanner {
            planner: Arc::new(CompactPlanner::new(Arc::new(model.clone()))),
            model,
        }
    }

    /// Write down what the model is asked and answers.
    pub fn with_log(self, log: Option<Arc<PlanLog>>) -> Self {
        Self::of(Model { log, ..self.model })
    }

    /// Ask the model that another process keeps loaded, if a note in this
    /// directory says so ([`kept`]). Only the user may write there.
    pub fn with_kept_in(self, dir: PathBuf) -> Self {
        Self::of(Model {
            kept_in: Some(dir),
            ..self.model
        })
    }

    /// Unload the model this long after the last question.
    pub fn with_idle(self, idle: Duration) -> Self {
        Self::of(Model { idle, ..self.model })
    }

    /// Asks the model what it may be asked later, and drops the answers. A
    /// graphics driver makes the programs for its card when they are first
    /// needed, and keeps them. That can take more than a minute, and the first
    /// task should not have to wait for it.
    pub async fn prepare(&self) -> Result<(), PlannerError> {
        for question in compact::rehearsal() {
            self.model.plan(&question).await?.finish().await?;
        }
        Ok(())
    }
}

impl Model {
    /// The model, loaded now if it is not. `own`: by this process.
    async fn loaded(&self, own: bool) -> Result<Arc<Loaded>, PlannerError> {
        let mut slot = self.slot.lock().await;
        if let Some(l) = &*slot {
            l.asked.send_replace(Instant::now());
            return Ok(l.clone());
        }
        let dir = self.kept_in.as_deref().filter(|_| !own);
        let (url, key, server) = match dir.and_then(|dir| kept(&self.spec, dir)) {
            Some((url, key)) => (url, key, None),
            None => {
                let spec = self.spec.clone();
                let server = tokio::task::spawn_blocking(move || ModelServer::start(&spec))
                    .await
                    .map_err(|e| PlannerError::Connect(format!("the model server's start: {e}")))?
                    .map_err(|e| PlannerError::Connect(e.to_string()))?;
                (server.url().into(), server.key().clone(), Some(server))
            }
        };
        let mut cfg = CompatConfig::new(url, &*self.name, Some(key));
        cfg.think = Some(false);
        cfg.temperature = Some(0.0);
        cfg.grammars = true;
        cfg.add_on = self.spec.has_add_on();
        let mut planner: Arc<dyn Planner> = Arc::new(CompatPlanner::new(cfg)?);
        if let Some(log) = &self.log {
            planner = Arc::new(LoggedPlanner::new(planner, log.clone()));
        }
        let (asked, watched) = watch::channel(Instant::now());
        let loaded = Arc::new(Loaded {
            planner,
            asked,
            _server: server.map(std::sync::Mutex::new),
        });
        tokio::spawn(unload_when_idle(
            Arc::downgrade(&self.slot),
            watched,
            self.idle,
        ));
        *slot = Some(loaded.clone());
        Ok(loaded)
    }

    /// Let go of `gone`, unless another took its place already.
    async fn forget(&self, gone: &Arc<Loaded>) {
        let mut slot = self.slot.lock().await;
        if slot.as_ref().is_some_and(|l| Arc::ptr_eq(l, gone)) {
            *slot = None;
        }
    }
}

/// Unload the model once nothing has been asked for `idle`. A reply still
/// being written keeps its server until it ends.
async fn unload_when_idle(
    slot: Weak<Mutex<Option<Arc<Loaded>>>>,
    mut asked: watch::Receiver<Instant>,
    idle: Duration,
) {
    loop {
        let until = *asked.borrow_and_update() + idle;
        tokio::select! {
            biased;
            // Asked again; or unloaded some other way, and its sender gone.
            r = asked.changed() => if r.is_err() { return },
            () = tokio::time::sleep_until(until) => {
                let Some(slot) = slot.upgrade() else { return };
                let mut slot = slot.lock().await;
                match asked.has_changed() {
                    // Asked while this waited for the lock.
                    Ok(true) => {}
                    Ok(false) => {
                        let loaded = slot.take();
                        drop(slot);
                        // Stopping a server waits for it to end.
                        let _ = tokio::task::spawn_blocking(move || drop(loaded)).await;
                        return;
                    }
                    Err(_) => return,
                }
            }
        }
    }
}

impl Planner for LocalPlanner {
    fn name(&self) -> &'static str {
        NAME
    }

    fn model(&self) -> &str {
        &self.model.name
    }

    fn sees(&self) -> bool {
        self.planner.sees()
    }

    fn turns(&self) -> u32 {
        self.planner.turns()
    }

    fn reads(&self, task: &TaskView) -> bool {
        self.planner.reads(task)
    }

    fn lists(&self, task: &TaskView) -> bool {
        self.planner.lists(task)
    }

    fn fills_in(&self) -> bool {
        self.planner.fills_in()
    }

    fn ready(&self) -> bool {
        self.model.ready()
    }

    fn warm(&self) {
        self.model.warm();
    }

    fn plan<'a>(&'a self, req: &'a PlanRequest) -> PlanFuture<'a> {
        self.planner.plan(req)
    }
}

impl Planner for Model {
    fn name(&self) -> &'static str {
        NAME
    }

    fn model(&self) -> &str {
        &self.name
    }

    fn sees(&self) -> bool {
        false
    }

    fn ready(&self) -> bool {
        // Held while the model loads.
        self.slot.try_lock().is_ok_and(|s| s.is_some())
    }

    fn warm(&self) {
        let me = self.clone();
        // If it cannot load, the question that needs it says why.
        tokio::spawn(async move { me.loaded(false).await.map(drop) });
    }

    fn plan<'a>(&'a self, req: &'a PlanRequest) -> PlanFuture<'a> {
        Box::pin(async move {
            let mut loaded = self.loaded(false).await?;
            let reply = match loaded.planner.plan(req).await {
                // Its server is gone: it crashed, or something stopped it.
                // Once more, from a fresh start.
                Err(PlannerError::Connect(_)) => {
                    self.forget(&loaded).await;
                    loaded = self.loaded(true).await?;
                    loaded.planner.plan(req).await?
                }
                r => r?,
            };
            Ok(PlanReply {
                guard: reply.guard.keeping(loaded),
                text: reply.text,
                outcome: reply.outcome,
            })
        })
    }
}

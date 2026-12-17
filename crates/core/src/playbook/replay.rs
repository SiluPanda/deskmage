//! Replaying a playbook through the engine, and the firewall.

use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use thiserror::Error;
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::record::host;
use super::template::Args;
use super::{Playbook, StartsIn};
use crate::runner::{BatchCancel, BatchEvent, BatchResult, BatchStatus, Engine, StepError};
use crate::snapshot::Snapshot;
use crate::sovereignty::AbortCause;

/// Why a playbook could not start. Nothing was done.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum ReplayError {
    #[error("the playbook is not valid: {0}")]
    Invalid(String),
    #[error("the playbook needs {{{0}}}")]
    MissingParam(String),
    #[error("the playbook has no parameter {{{0}}}")]
    UnknownParam(String),
    #[error("step {step}: {error}")]
    Step { step: usize, error: String },
    #[error("it starts in {want}, and {have} is in front")]
    WrongStart { want: String, have: String },
    #[error("could not look at the screen: {0}")]
    Observe(String),
}

/// How a replay ended.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ReplayOutcome {
    Completed,
    /// The screen is not what the playbook expects: the planner takes it
    /// from here.
    Drifted(Drift),
    /// The user said no to a step. Nothing more is tried.
    Denied {
        step: usize,
    },
    /// Stopped: by the user, the kill switch, or the physical mouse.
    Aborted {
        cause: AbortCause,
    },
    /// The engine refused a batch.
    Rejected {
        reason: String,
    },
}

/// Where a replay left what the playbook expects.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Drift {
    /// The playbook step.
    pub step: usize,
    /// The step ran, and the check after it failed.
    pub check: bool,
    pub error: StepError,
    /// The step, in words.
    pub what: String,
    /// The screen when it stopped.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observation: Option<Arc<Snapshot>>,
}

impl Drift {
    /// How many of the playbook's steps a healed version keeps: those the
    /// replay got through.
    pub fn kept(&self) -> usize {
        if self.check { self.step + 1 } else { self.step }
    }
}

/// A replay.
#[derive(Clone, Debug, Serialize)]
pub struct Replay {
    pub playbook: String,
    pub version: u32,
    #[serde(flatten)]
    pub outcome: ReplayOutcome,
    pub batches: Vec<BatchResult>,
    #[serde(rename = "elapsed_ms", serialize_with = "ms")]
    pub elapsed: Duration,
}

fn ms<S: serde::Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_f64(d.as_secs_f64() * 1000.0)
}

impl Replay {
    pub fn is_completed(&self) -> bool {
        self.outcome == ReplayOutcome::Completed
    }

    /// Steps the engine completed.
    pub fn steps_done(&self) -> usize {
        self.batches
            .iter()
            .flat_map(|b| &b.steps)
            .filter(|s| s.outcome == crate::runner::StepOutcome::Done)
            .count()
    }
}

/// Run `book` with `args`. Its batches are ordinary batches: the engine
/// classifies every step, Red steps wait for the user, and the decision
/// gate checks Yellow ones, exactly as for a planner's.
pub async fn replay(
    engine: &Engine,
    book: &Playbook,
    args: &Args,
    events: Option<mpsc::UnboundedSender<BatchEvent>>,
    cancel: BatchCancel,
) -> Result<Replay, ReplayError> {
    let started = Instant::now();
    let compiled = book.compile(args)?;
    if let Some(want) = &book.starts_in {
        let snap = engine
            .observe()
            .await
            .map_err(|e| ReplayError::Observe(e.to_string()))?;
        if !starts_ok(want, &snap) {
            return Err(wrong_start(want, &snap));
        }
    }
    let mut batches = Vec::new();
    let mut outcome = ReplayOutcome::Completed;
    for (bi, batch) in compiled.batches.into_iter().enumerate() {
        let r = engine
            .run_batch_with(batch, None, events.clone(), cancel.clone())
            .await;
        let origin = &compiled.origin[bi];
        let at = |i: usize| origin.get(i).copied().unwrap_or((0, false));
        let end = match &r.status {
            BatchStatus::Completed => None,
            BatchStatus::Aborted { cause } => Some(ReplayOutcome::Aborted { cause: *cause }),
            BatchStatus::Denied { step } => Some(ReplayOutcome::Denied { step: at(*step).0 }),
            BatchStatus::Failed { step, error } | BatchStatus::Diverged { step, error } => {
                let (step, check) = at(*step);
                Some(ReplayOutcome::Drifted(Drift {
                    step,
                    check,
                    error: error.clone(),
                    what: book.steps[step].summary(),
                    observation: r.observation.clone(),
                }))
            }
            BatchStatus::Rejected { reason } => Some(ReplayOutcome::Rejected {
                reason: reason.clone(),
            }),
        };
        batches.push(r);
        if let Some(e) = end {
            outcome = e;
            break;
        }
    }
    Ok(Replay {
        playbook: book.name.clone(),
        version: book.version,
        outcome,
        batches,
        elapsed: started.elapsed(),
    })
}

/// Whether the screen is where the playbook starts: its app is there
/// (and its page, for one that starts on a page).
pub(super) fn starts_ok(want: &StartsIn, snap: &Snapshot) -> bool {
    let app_ok =
        snap.apps.iter().any(
            |(_, a)| match (want.bundle_id.as_deref(), a.bundle_id.as_deref()) {
                (Some(w), Some(h)) => w.eq_ignore_ascii_case(h),
                _ => a.name.trim().eq_ignore_ascii_case(want.app.trim()),
            },
        );
    let host_ok = want.host.as_deref().is_none_or(|h| {
        // Kept as recorded: compared as hosts are.
        let h = h.trim_end_matches('.').to_ascii_lowercase();
        snap.apps
            .iter()
            .any(|(_, a)| a.url.as_deref().and_then(host).as_deref() == Some(h.as_str()))
    });
    app_ok && host_ok
}

fn wrong_start(want: &StartsIn, snap: &Snapshot) -> ReplayError {
    let mut want_s = want.app.clone();
    if let Some(h) = &want.host {
        want_s.push_str(&format!(" ({h})"));
    }
    let have = snap
        .apps
        .first()
        .map(|(_, a)| match a.url.as_deref().and_then(host) {
            Some(h) => format!("{} ({h})", a.name),
            None => a.name.clone(),
        })
        .unwrap_or_else(|| "nothing".into());
    ReplayError::WrongStart { want: want_s, have }
}

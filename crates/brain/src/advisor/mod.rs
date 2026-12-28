//! Advisor escalation: a frontier model, woken only when the agent is
//! stuck.
//!
//! Routine steps never wait on a heavy reasoning model. An [`Escalation`]
//! watches a task and calls for advice only when it is stuck: a target
//! failed twice in a row, batches that should have changed the screen
//! changed nothing twice in a row, or the planner said the task was done
//! and the check did not bear it out. Each task has a strict budget: a few
//! advisor calls, and a cap on their tokens. Once it is spent, the
//! escalation says so, and the task stops for the user instead of looping.
//!
//! The [`Advisor`] is any [`Planner`] (a frontier model through any
//! provider), asked once with what was tried and what is on the screen.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::live::Usage;
use crate::planner::{PlanRequest, Planner, PlannerError, Turn};

/// When to ask for advice, and how much a task may spend on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EscalationPolicy {
    /// Failures in a row on one target that call for advice.
    pub failures: u32,
    /// Batches in a row that changed nothing that call for advice.
    pub no_change: u32,
    /// "Done" claims the check did not bear out that call for advice.
    pub unconfirmed_done: u32,
    /// The most advisor calls in one task.
    pub max_calls: u32,
    /// The most tokens (in and out) all of a task's advice may use.
    pub max_task_tokens: u64,
    /// The most tokens one piece of advice may have.
    pub max_tokens: u32,
}

impl Default for EscalationPolicy {
    fn default() -> Self {
        EscalationPolicy {
            failures: 2,
            no_change: 2,
            unconfirmed_done: 1,
            max_calls: 2,
            max_task_tokens: 40_000,
            max_tokens: 800,
        }
    }
}

/// What happened in a task, as the escalation sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal<'a> {
    /// A step failed on this target (its label, ref or description).
    Failed { target: &'a str, error: &'a str },
    /// A batch that sent input changed nothing on the screen.
    NoChange,
    /// The planner said the task was done; the check did not agree.
    DoneNotCorroborated,
    /// A batch completed and changed the screen.
    Progress,
}

/// Why the agent is stuck.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stuck {
    RepeatedFailure { target: String, count: u32 },
    NoChange { count: u32 },
    DoneNotCorroborated,
}

impl std::fmt::Display for Stuck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Stuck::RepeatedFailure { target, count } => {
                write!(f, "acting on {target} failed {count} times in a row")
            }
            Stuck::NoChange { count } => {
                write!(f, "its last {count} batches changed nothing on the screen")
            }
            Stuck::DoneNotCorroborated => {
                f.write_str("it said the goal was reached, but the screen does not show it")
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Escalate {
    /// Keep going.
    No,
    /// Ask the advisor: a call is taken from the budget.
    Ask(Stuck),
    /// Stuck, and the budget is spent: stop and ask the user.
    BudgetSpent(Stuck),
}

/// The escalation state of one task.
#[derive(Clone, Debug)]
pub struct Escalation {
    policy: EscalationPolicy,
    failures: HashMap<String, u32>,
    no_change: u32,
    unconfirmed: u32,
    calls: u32,
    tokens: u64,
    /// Recent failures, oldest first, for the advisor.
    notes: Vec<String>,
}

/// How many failure notes are kept for the advisor.
const NOTES: usize = 12;

impl Escalation {
    pub fn new(policy: EscalationPolicy) -> Self {
        Escalation {
            policy,
            failures: HashMap::new(),
            no_change: 0,
            unconfirmed: 0,
            calls: 0,
            tokens: 0,
            notes: Vec::new(),
        }
    }

    pub fn policy(&self) -> &EscalationPolicy {
        &self.policy
    }

    /// Advisor calls made so far.
    pub fn calls(&self) -> u32 {
        self.calls
    }

    /// Tokens the task's advice has used.
    pub fn tokens(&self) -> u64 {
        self.tokens
    }

    /// Recent failures, oldest first.
    pub fn notes(&self) -> &[String] {
        &self.notes
    }

    fn budget_left(&self) -> bool {
        self.calls < self.policy.max_calls && self.tokens < self.policy.max_task_tokens
    }

    /// Take in what happened; say whether to ask the advisor now.
    pub fn observe(&mut self, s: Signal<'_>) -> Escalate {
        let stuck = match s {
            Signal::Progress => {
                self.failures.clear();
                self.no_change = 0;
                self.unconfirmed = 0;
                None
            }
            Signal::Failed { target, error } => {
                let key = target.trim().to_lowercase();
                let n = self.failures.entry(key.clone()).or_insert(0);
                *n += 1;
                let count = *n;
                self.notes.push(format!("{target}: {error}"));
                if self.notes.len() > NOTES {
                    self.notes.remove(0);
                }
                (count >= self.policy.failures).then(|| {
                    self.failures.remove(&key);
                    Stuck::RepeatedFailure {
                        target: target.to_string(),
                        count,
                    }
                })
            }
            Signal::NoChange => {
                self.no_change += 1;
                let count = self.no_change;
                (count >= self.policy.no_change).then(|| {
                    self.no_change = 0;
                    Stuck::NoChange { count }
                })
            }
            Signal::DoneNotCorroborated => {
                self.unconfirmed += 1;
                (self.unconfirmed >= self.policy.unconfirmed_done).then(|| {
                    self.unconfirmed = 0;
                    Stuck::DoneNotCorroborated
                })
            }
        };
        match stuck {
            None => Escalate::No,
            Some(stuck) if self.budget_left() => {
                self.calls += 1;
                Escalate::Ask(stuck)
            }
            Some(stuck) => Escalate::BudgetSpent(stuck),
        }
    }

    /// Count the tokens a piece of advice used.
    pub fn spent(&mut self, usage: &Usage) {
        let t = if usage.total_tokens > 0 {
            usage.total_tokens
        } else {
            usage.input_tokens + usage.output_tokens
        };
        self.tokens = self.tokens.saturating_add(t);
    }
}

/// What the advisor is told about the agent.
pub const ADVISOR_SYSTEM: &str = "You advise a computer-use agent that is stuck. \
The agent acts on a Mac through its accessibility tree and a browser's DevTools, in small \
batches of steps: click, type, key, scroll, open_app, navigate, and tools that work on files \
directly.\n\nYou are given the user's goal, why the agent is stuck, what it tried, and what is \
on the screen now. In at most five short sentences, say what it should try next, concretely: \
which control, which keys, or which other route (a keyboard shortcut, a menu, a URL, another \
app, a tool). Never suggest an approach that already failed. If the goal cannot be reached \
safely, or needs the user (a password, a payment, a choice only they can make), say so plainly.";

/// What the advisor is asked about.
#[derive(Clone, Debug)]
pub struct AdviceRequest<'a> {
    pub goal: &'a str,
    pub stuck: &'a Stuck,
    /// What was tried, oldest first (no typed secrets: the runner's step
    /// summaries).
    pub attempts: &'a [String],
    /// What is on the screen now (an outline of the observation).
    pub screen: &'a str,
}

/// The advisor's question as it reads it.
pub fn advice_prompt(req: &AdviceRequest<'_>) -> String {
    let mut s = format!(
        "Goal: {}\n\nWhy it is stuck: {}.\n",
        req.goal.trim(),
        req.stuck
    );
    if !req.attempts.is_empty() {
        s.push_str("\nWhat it tried, oldest first:\n");
        for a in req.attempts {
            s.push_str("- ");
            s.push_str(a.trim());
            s.push('\n');
        }
    }
    if !req.screen.trim().is_empty() {
        s.push_str("\nThe screen now:\n");
        s.push_str(req.screen.trim());
        s.push('\n');
    }
    s
}

#[derive(Clone, Debug, PartialEq)]
pub struct Advice {
    pub text: String,
    pub model: String,
    pub usage: Usage,
    pub elapsed: Duration,
}

/// A frontier model asked for advice.
#[derive(Clone)]
pub struct Advisor {
    planner: Arc<dyn Planner>,
    max_tokens: u32,
}

impl Advisor {
    pub fn new(planner: Arc<dyn Planner>, policy: &EscalationPolicy) -> Self {
        Advisor {
            planner,
            max_tokens: policy.max_tokens,
        }
    }

    pub fn model(&self) -> &str {
        self.planner.model()
    }

    /// Ask once. The caller has taken the call from the task's budget
    /// ([`Escalation::observe`]) and counts its tokens after
    /// ([`Escalation::spent`]).
    pub async fn advise(&self, req: &AdviceRequest<'_>) -> Result<Advice, PlannerError> {
        let started = Instant::now();
        let plan = PlanRequest {
            system: ADVISOR_SYSTEM.into(),
            turns: vec![Turn::user(advice_prompt(req))],
            max_tokens: self.max_tokens,
            task: None,
            grammar: None,
        };
        let outcome = self.planner.plan(&plan).await?.finish().await?;
        let text = outcome.reply.text.trim().to_string();
        if text.is_empty() {
            return Err(PlannerError::Protocol("the advisor said nothing".into()));
        }
        Ok(Advice {
            text,
            model: outcome.model,
            usage: outcome.usage,
            elapsed: started.elapsed(),
        })
    }
}

impl std::fmt::Debug for Advisor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Advisor")
            .field("provider", &self.planner.name())
            .field("model", &self.planner.model())
            .field("max_tokens", &self.max_tokens)
            .finish()
    }
}

#[cfg(test)]
mod tests;

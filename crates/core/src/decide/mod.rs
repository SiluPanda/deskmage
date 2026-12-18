//! The 1-pass decision gate: bounded questions answered by one forward
//! pass of a model, not by generated reasoning.
//!
//! "Did the batch do what it was for?", "Does this click send something?":
//! such questions have a few known answers. A [`Decider`] reads the model's
//! probability for each one at once (a local model's next-token
//! log-probabilities over the answers' letters, or a decision API's
//! probabilities), so a question costs one prompt evaluation, about
//! 100–350 ms, where a planner turn costs a second or more.
//!
//! The probabilities are exact: [`prob`] turns log-probabilities into a
//! distribution over the answers with a stable log-sum-exp, and a choice
//! the server did not list gets the most it could have had, never less.
//! [`calibrate`] fits a temperature per kind of question on recorded
//! outcomes, so that "0.8" means right four times in five, and measures it
//! (expected calibration error, Brier score, log loss).
//!
//! Like a grounder, a decider is only ever given a [`MaskedFrame`].

pub mod calibrate;
pub mod prob;

use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::privacy::MaskedFrame;
pub use calibrate::Calibration;

/// The most answers a question may have: one letter each.
pub const MAX_CHOICES: usize = 26;

/// What a question is about. Each kind is calibrated on its own: a model
/// can be overconfident about one and not another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionKind {
    /// Did a batch achieve what it was for?
    Done,
    /// After something unexpected appeared, is the rest of the plan still
    /// right?
    Stale,
    /// Does an action do something that cannot be undone, or that other
    /// people see?
    Risk,
    /// Is an utterance meant for the assistant?
    Addressed,
    /// Anything else.
    Other,
}

impl QuestionKind {
    pub const ALL: [QuestionKind; 5] = [
        QuestionKind::Done,
        QuestionKind::Stale,
        QuestionKind::Risk,
        QuestionKind::Addressed,
        QuestionKind::Other,
    ];

    pub fn name(self) -> &'static str {
        match self {
            QuestionKind::Done => "done",
            QuestionKind::Stale => "stale",
            QuestionKind::Risk => "risk",
            QuestionKind::Addressed => "addressed",
            QuestionKind::Other => "other",
        }
    }
}

impl std::fmt::Display for QuestionKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

impl std::str::FromStr for QuestionKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        QuestionKind::ALL
            .into_iter()
            .find(|k| k.name().eq_ignore_ascii_case(s.trim()))
            .ok_or_else(|| {
                let names: Vec<_> = QuestionKind::ALL.iter().map(|k| k.name()).collect();
                format!("no question kind {s:?} (one of {})", names.join(", "))
            })
    }
}

/// One answer a question allows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    /// Its name: `yes`, `send`.
    pub id: String,
    /// What it means, for the model.
    pub description: String,
}

impl Choice {
    pub fn new(id: impl Into<String>, description: impl Into<String>) -> Self {
        Choice {
            id: id.into(),
            description: description.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    pub kind: QuestionKind,
    /// What the model reads first: the goal, the app, the action.
    pub context: String,
    /// The question itself.
    pub instructions: String,
    /// 2 to [`MAX_CHOICES`] answers, with distinct ids.
    pub choices: Vec<Choice>,
}

impl Question {
    pub fn validate(&self) -> Result<(), DecideError> {
        let n = self.choices.len();
        if !(2..=MAX_CHOICES).contains(&n) {
            return Err(DecideError::Invalid(format!(
                "a question has 2 to {MAX_CHOICES} answers, not {n}"
            )));
        }
        let mut seen = BTreeSet::new();
        for c in &self.choices {
            if c.id.trim().is_empty() {
                return Err(DecideError::Invalid("an answer has no id".into()));
            }
            if !seen.insert(c.id.as_str()) {
                return Err(DecideError::Invalid(format!(
                    "two answers are named {:?}",
                    c.id
                )));
            }
        }
        if self.instructions.trim().is_empty() {
            return Err(DecideError::Invalid("the question is empty".into()));
        }
        Ok(())
    }

    pub fn index_of(&self, id: &str) -> Option<usize> {
        self.choices.iter().position(|c| c.id == id)
    }
}

/// A model's answer: a probability for every choice.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Decision {
    /// Each choice's probability, in the question's order. They sum to 1.
    pub probs: Vec<f64>,
    /// For a model read by its next-token probabilities: the share of that
    /// probability the answers had. A small share means the model wanted
    /// to say something else, and its answer means little.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coverage: Option<f64>,
    pub model: String,
    #[serde(with = "millis")]
    pub elapsed: Duration,
    /// Whether a fitted temperature was applied to `probs`.
    pub calibrated: bool,
}

impl Decision {
    /// The most probable choice, and its probability.
    pub fn best(&self) -> (usize, f64) {
        self.probs
            .iter()
            .copied()
            .enumerate()
            .fold(
                (0, f64::NEG_INFINITY),
                |b, (i, p)| if p > b.1 { (i, p) } else { b },
            )
    }

    /// The probability of the choice named `id`.
    pub fn p(&self, q: &Question, id: &str) -> Option<f64> {
        q.index_of(id).and_then(|i| self.probs.get(i).copied())
    }

    /// Check that `probs` is a distribution over `q`'s choices.
    pub fn check(&self, q: &Question) -> Result<(), DecideError> {
        if self.probs.len() != q.choices.len() {
            return Err(DecideError::BadAnswer(format!(
                "{} probabilities for {} answers",
                self.probs.len(),
                q.choices.len()
            )));
        }
        if self.probs.iter().any(|p| !p.is_finite() || *p < 0.0) {
            return Err(DecideError::BadAnswer("a probability is not one".into()));
        }
        let sum: f64 = self.probs.iter().sum();
        if (sum - 1.0).abs() > 1e-6 {
            return Err(DecideError::BadAnswer(format!(
                "the probabilities sum to {sum}"
            )));
        }
        Ok(())
    }
}

mod millis {
    use std::time::Duration;

    pub fn serialize<S: serde::Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_f64(d.as_secs_f64() * 1000.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DecideError {
    #[error("invalid question: {0}")]
    Invalid(String),
    /// The model could not be reached, or failed.
    #[error("the decision model is not available: {0}")]
    Unavailable(String),
    /// The model answered, but not with one of the answers.
    #[error("the decision model did not answer the question: {0}")]
    BadAnswer(String),
    /// A decision service declined the question.
    #[error("the decision model declined to answer")]
    Refused,
}

pub type DecideFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Decision, DecideError>> + Send + 'a>>;

/// A model that answers a [`Question`] in one pass.
pub trait Decider: Send + Sync {
    /// The model, for reports.
    fn model(&self) -> &str;

    /// Whether it looks at a screenshot. A text-only model is given none.
    fn sees(&self) -> bool {
        false
    }

    /// The model's probabilities for `q`'s choices, uncalibrated.
    fn decide<'a>(&'a self, q: &'a Question, frame: Option<&'a MaskedFrame>) -> DecideFuture<'a>;
}

/// A decider with its calibration: what the rest of the program asks.
#[derive(Clone)]
pub struct DecisionGate {
    decider: Arc<dyn Decider>,
    calibration: Calibration,
}

impl DecisionGate {
    pub fn new(decider: Arc<dyn Decider>, calibration: Calibration) -> Self {
        DecisionGate {
            decider,
            calibration,
        }
    }

    pub fn model(&self) -> &str {
        self.decider.model()
    }

    pub fn sees(&self) -> bool {
        self.decider.sees()
    }

    pub fn calibration(&self) -> &Calibration {
        &self.calibration
    }

    /// Ask `q`. The frame is passed on only to a model that looks at one.
    /// The answer is checked to be a distribution over the choices, and
    /// tempered by the kind's fitted temperature when there is one and the
    /// answer comes from the model it was fitted for, as the server names
    /// the model that answered. An answer from another model (an alias
    /// that moved on to a new snapshot, a server with another model
    /// loaded) is left as it is, and says it is not calibrated.
    pub async fn ask(
        &self,
        q: &Question,
        frame: Option<&MaskedFrame>,
    ) -> Result<Decision, DecideError> {
        q.validate()?;
        let frame = frame.filter(|_| self.decider.sees());
        let mut d = self.decider.decide(q, frame).await?;
        d.check(q)?;
        let fitted = self
            .calibration
            .temperature(q.kind)
            .filter(|_| self.calibration.is_for(&d.model));
        if let Some(t) = fitted {
            d.probs = calibrate::temper(&d.probs, t);
            d.calibrated = true;
        }
        Ok(d)
    }
}

impl std::fmt::Debug for DecisionGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecisionGate")
            .field("model", &self.decider.model())
            .field("calibration", &self.calibration)
            .finish()
    }
}

/// A decider that answers from a function: for tests and simulations.
#[cfg(any(test, feature = "testkit"))]
pub mod testkit {
    use std::sync::Mutex;

    use super::*;
    use crate::geometry::{IRect, Rect};

    type Answer = dyn Fn(&Question) -> Result<Vec<f64>, DecideError> + Send + Sync;

    /// What a [`FnDecider`] was asked.
    #[derive(Clone, Debug)]
    pub struct Call {
        pub question: Question,
        /// The frame's size, when one was given.
        pub frame: Option<(u32, u32)>,
        /// The part of the screen it shows.
        pub region: Option<Rect>,
        /// Its blacked-out rects (secure fields).
        pub masked: Vec<IRect>,
    }

    pub struct FnDecider {
        model: String,
        sees: bool,
        answer: Box<Answer>,
        pub calls: Mutex<Vec<Call>>,
    }

    impl FnDecider {
        pub fn new(
            model: &str,
            sees: bool,
            answer: impl Fn(&Question) -> Result<Vec<f64>, DecideError> + Send + Sync + 'static,
        ) -> Self {
            FnDecider {
                model: model.into(),
                sees,
                answer: Box::new(answer),
                calls: Mutex::default(),
            }
        }

        /// Always gives the choice named `id` probability `p`, and shares
        /// the rest among the others.
        pub fn always(model: &str, id: &'static str, p: f64) -> Self {
            Self::new(model, false, move |q| {
                let n = q.choices.len() as f64;
                let i = q
                    .index_of(id)
                    .ok_or_else(|| DecideError::BadAnswer(format!("no answer {id:?}")))?;
                Ok((0..q.choices.len())
                    .map(|j| if j == i { p } else { (1.0 - p) / (n - 1.0) })
                    .collect())
            })
        }

        pub fn asked(&self) -> Vec<Call> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl Decider for FnDecider {
        fn model(&self) -> &str {
            &self.model
        }
        fn sees(&self) -> bool {
            self.sees
        }
        fn decide<'a>(
            &'a self,
            q: &'a Question,
            frame: Option<&'a MaskedFrame>,
        ) -> DecideFuture<'a> {
            self.calls.lock().unwrap().push(Call {
                question: q.clone(),
                frame: frame.map(|f| (f.width(), f.height())),
                region: frame.map(MaskedFrame::region),
                masked: frame.map(|f| f.masked_rects().to_vec()).unwrap_or_default(),
            });
            let r = (self.answer)(q).map(|probs| Decision {
                probs,
                coverage: None,
                model: self.model.clone(),
                elapsed: Duration::ZERO,
                calibrated: false,
            });
            Box::pin(async move { r })
        }
    }
}

#[cfg(test)]
mod tests;

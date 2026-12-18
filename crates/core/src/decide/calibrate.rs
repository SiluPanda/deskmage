//! Temperature scaling, fitted and measured on recorded outcomes.
//!
//! A model's probabilities are tempered as `softmax(ln p / t)`: `t > 1`
//! softens an overconfident model, `t < 1` sharpens a timid one, and the
//! most probable answer never changes. `t` is fitted per kind of question
//! by minimizing the log loss of recorded decisions whose right answer is
//! known, and the fit is judged by expected calibration error, Brier score
//! and log loss before and after.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::QuestionKind;
use super::prob::softmax;

/// The probability a zero is read as, so that a log loss stays finite.
const EPS: f64 = 1e-12;
/// The temperatures a fit may choose from.
pub const T_MIN: f64 = 0.05;
pub const T_MAX: f64 = 20.0;
/// A kind needs this many samples before its temperature is fitted.
pub const MIN_SAMPLES: usize = 30;
/// Bins for the expected calibration error.
pub const ECE_BINS: usize = 10;

/// A recorded decision: what the model said, and which answer was right.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sample {
    pub kind: QuestionKind,
    /// The model's (uncalibrated) probabilities.
    pub probs: Vec<f64>,
    /// The index of the right answer.
    pub truth: usize,
}

impl Sample {
    pub fn validate(&self) -> Result<(), String> {
        if self.probs.len() < 2 {
            return Err("a sample needs two or more probabilities".into());
        }
        if self.truth >= self.probs.len() {
            return Err(format!(
                "answer {} of {} probabilities",
                self.truth,
                self.probs.len()
            ));
        }
        if self.probs.iter().any(|p| !p.is_finite() || *p < 0.0) {
            return Err("a probability is not one".into());
        }
        let sum: f64 = self.probs.iter().sum();
        if (sum - 1.0).abs() > 1e-3 {
            return Err(format!("the probabilities sum to {sum}"));
        }
        Ok(())
    }
}

/// `softmax(ln p / t)`.
pub fn temper(probs: &[f64], t: f64) -> Vec<f64> {
    let logits: Vec<f64> = probs.iter().map(|p| p.max(EPS).ln() / t).collect();
    softmax(&logits).unwrap_or_else(|| probs.to_vec())
}

fn argmax(p: &[f64]) -> usize {
    p.iter()
        .enumerate()
        .fold(
            (0, f64::NEG_INFINITY),
            |b, (i, &x)| if x > b.1 { (i, x) } else { b },
        )
        .0
}

/// How well probabilities match outcomes.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Metrics {
    pub n: usize,
    /// How often the most probable answer was right.
    pub accuracy: f64,
    /// Expected calibration error: the gap between confidence and accuracy,
    /// averaged over [`ECE_BINS`] equal-width confidence bins weighted by
    /// their samples. 0 is perfect.
    pub ece: f64,
    /// Brier score: the squared distance between the probabilities and the
    /// outcome, summed over answers (0 is perfect, 2 the worst).
    pub brier: f64,
    /// Log loss: the mean of `−ln p(right answer)`.
    pub nll: f64,
}

/// The metrics of `samples` tempered by `t`.
pub fn metrics(samples: &[&Sample], t: f64) -> Metrics {
    let n = samples.len();
    if n == 0 {
        return Metrics {
            n,
            accuracy: 0.0,
            ece: 0.0,
            brier: 0.0,
            nll: 0.0,
        };
    }
    let mut bins = [(0usize, 0.0f64, 0.0f64); ECE_BINS];
    let (mut right, mut brier, mut nll) = (0usize, 0.0, 0.0);
    for s in samples {
        let p = temper(&s.probs, t);
        let best = argmax(&p);
        let ok = best == s.truth;
        right += usize::from(ok);
        let conf = p[best];
        let b = ((conf * ECE_BINS as f64) as usize).min(ECE_BINS - 1);
        bins[b].0 += 1;
        bins[b].1 += conf;
        bins[b].2 += f64::from(u8::from(ok));
        brier += p
            .iter()
            .enumerate()
            .map(|(i, &q)| {
                let y = if i == s.truth { 1.0 } else { 0.0 };
                (q - y) * (q - y)
            })
            .sum::<f64>();
        nll -= p[s.truth].max(EPS).ln();
    }
    let nf = n as f64;
    let ece = bins
        .iter()
        .filter(|b| b.0 > 0)
        .map(|&(k, conf, acc)| (k as f64 / nf) * ((acc - conf) / k as f64).abs())
        .sum();
    Metrics {
        n,
        accuracy: right as f64 / nf,
        ece,
        brier: brier / nf,
        nll: nll / nf,
    }
}

fn log_loss(samples: &[&Sample], t: f64) -> f64 {
    samples
        .iter()
        .map(|s| -temper(&s.probs, t)[s.truth].max(EPS).ln())
        .sum::<f64>()
}

/// The temperature in [`T_MIN`, `T_MAX`] with the lowest log loss.
///
/// The log loss of a tempered softmax is convex in `1/t`, so it has one
/// minimum on any interval of `ln t` too, and a golden-section search on
/// `ln t` finds it.
pub fn fit_temperature(samples: &[&Sample]) -> f64 {
    let f = |u: f64| log_loss(samples, u.exp());
    let g = (5f64.sqrt() - 1.0) / 2.0;
    let (mut a, mut b) = (T_MIN.ln(), T_MAX.ln());
    let mut c = b - g * (b - a);
    let mut d = a + g * (b - a);
    let (mut fc, mut fd) = (f(c), f(d));
    for _ in 0..80 {
        if fc <= fd {
            b = d;
            d = c;
            fd = fc;
            c = b - g * (b - a);
            fc = f(c);
        } else {
            a = c;
            c = d;
            fc = fd;
            d = a + g * (b - a);
            fd = f(d);
        }
    }
    ((a + b) / 2.0).exp()
}

/// The fitted temperatures for one decision model.
/// A file's misspelled key is an error: it would otherwise drop the
/// model binding or the temperatures without a word.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Calibration {
    /// The model they were fitted for.
    #[serde(default)]
    pub model: String,
    /// Each kind's temperature.
    #[serde(default)]
    pub temperatures: BTreeMap<QuestionKind, f64>,
}

/// How one kind's fit went.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct KindFit {
    pub kind: QuestionKind,
    /// The fitted temperature; none when there were too few samples.
    pub temperature: Option<f64>,
    pub before: Metrics,
    /// With the fitted temperature (the same as `before` without one).
    pub after: Metrics,
}

impl Calibration {
    /// Whether these temperatures were fitted for `model`: a temperature
    /// fits one model only, so one fitted for no model fits none.
    pub fn is_for(&self, model: &str) -> bool {
        !self.model.is_empty() && self.model == model
    }

    /// The temperature for `kind`, when one was fitted (and is sane).
    pub fn temperature(&self, kind: QuestionKind) -> Option<f64> {
        self.temperatures
            .get(&kind)
            .copied()
            .filter(|t| t.is_finite() && (T_MIN..=T_MAX).contains(t))
    }

    /// Fit a temperature for every kind with at least `min_samples`
    /// samples. Invalid samples are an error, never skipped silently.
    pub fn fit(
        model: &str,
        samples: &[Sample],
        min_samples: usize,
    ) -> Result<(Calibration, Vec<KindFit>), String> {
        if model.trim().is_empty() {
            return Err("name the model the samples were recorded from".into());
        }
        for (i, s) in samples.iter().enumerate() {
            s.validate().map_err(|e| format!("sample {}: {e}", i + 1))?;
        }
        let mut cal = Calibration {
            model: model.to_string(),
            temperatures: BTreeMap::new(),
        };
        let mut fits = Vec::new();
        for kind in QuestionKind::ALL {
            let of: Vec<&Sample> = samples.iter().filter(|s| s.kind == kind).collect();
            if of.is_empty() {
                continue;
            }
            let before = metrics(&of, 1.0);
            let temperature = (of.len() >= min_samples.max(1)).then(|| fit_temperature(&of));
            if let Some(t) = temperature {
                cal.temperatures.insert(kind, t);
            }
            fits.push(KindFit {
                kind,
                temperature,
                before,
                after: metrics(&of, temperature.unwrap_or(1.0)),
            });
        }
        Ok((cal, fits))
    }
}

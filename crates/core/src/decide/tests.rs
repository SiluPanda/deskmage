use std::sync::Arc;

use super::calibrate::{Calibration, Sample, fit_temperature, metrics, temper};
use super::testkit::FnDecider;
use super::*;
use crate::geometry::Rect;
use crate::privacy::{PixelFormat, RawFrame, SecureFieldMask};

fn close(a: f64, b: f64, tol: f64) -> bool {
    (a - b).abs() < tol
}

fn yes_no(kind: QuestionKind) -> Question {
    Question {
        kind,
        context: "Goal: save the note.".into(),
        instructions: "Was the note saved?".into(),
        choices: vec![
            Choice::new("yes", "It was saved"),
            Choice::new("no", "It was not"),
        ],
    }
}

fn frame() -> MaskedFrame {
    let raw = RawFrame::new(
        8,
        4,
        32,
        PixelFormat::Bgra8,
        vec![0; 128],
        Rect::new(0.0, 0.0, 8.0, 4.0),
    )
    .unwrap();
    SecureFieldMask::default().apply(raw)
}

/// xorshift64*: deterministic samples for the fitting tests.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
    }
    fn normal(&mut self) -> f64 {
        let (u, v) = (self.next().max(1e-300), self.next());
        (-2.0 * u.ln()).sqrt() * (std::f64::consts::TAU * v).cos()
    }
}

/// Samples from a model whose logits are `sharpen` times the true ones:
/// overconfident when `sharpen > 1`. The right temperature is `sharpen`.
fn distorted(n: usize, k: usize, sharpen: f64, seed: u64) -> Vec<Sample> {
    let mut r = Rng(seed);
    (0..n)
        .map(|_| {
            let z: Vec<f64> = (0..k).map(|_| 1.5 * r.normal()).collect();
            let truth_p = prob::softmax(&z).unwrap();
            let u = r.next();
            let mut acc = 0.0;
            let truth = truth_p
                .iter()
                .position(|p| {
                    acc += p;
                    u < acc
                })
                .unwrap_or(k - 1);
            let said: Vec<f64> = z.iter().map(|x| x * sharpen).collect();
            Sample {
                kind: QuestionKind::Done,
                probs: prob::softmax(&said).unwrap(),
                truth,
            }
        })
        .collect()
}

#[test]
fn metrics_match_the_definitions() {
    let a = Sample {
        kind: QuestionKind::Done,
        probs: vec![0.8, 0.2],
        truth: 0,
    };
    let b = Sample {
        kind: QuestionKind::Done,
        probs: vec![0.6, 0.4],
        truth: 1,
    };
    let m = metrics(&[&a, &b], 1.0);
    assert_eq!(m.n, 2);
    assert!(close(m.accuracy, 0.5, 1e-12));
    // Brier: (0.2² + 0.2²) and (0.6² + 0.6²), averaged.
    assert!(close(m.brier, 0.4, 1e-12), "{m:?}");
    assert!(close(m.nll, -(0.8f64.ln() + 0.4f64.ln()) / 2.0, 1e-12));
    // ECE: a right answer at 0.8 (gap 0.2), a wrong one at 0.6 (gap 0.6).
    assert!(close(m.ece, 0.4, 1e-12), "{m:?}");
    // Perfect and certain: all zero.
    let c = Sample {
        kind: QuestionKind::Done,
        probs: vec![0.0, 1.0],
        truth: 1,
    };
    let m = metrics(&[&c], 1.0);
    assert!(m.ece < 1e-9 && m.brier < 1e-9 && m.nll < 1e-9, "{m:?}");
}

#[test]
fn tempering_keeps_the_answer_and_changes_the_confidence() {
    let p = [0.7, 0.2, 0.1];
    assert!(
        temper(&p, 1.0)
            .iter()
            .zip(p)
            .all(|(a, b)| close(*a, b, 1e-9))
    );
    let soft = temper(&p, 2.0);
    let sharp = temper(&p, 0.5);
    assert!(soft[0] < 0.7 && sharp[0] > 0.7, "{soft:?} {sharp:?}");
    // softmax(ln p / 2) is proportional to √p.
    let s: f64 = p.iter().map(|x: &f64| x.sqrt()).sum();
    assert!(close(soft[0], 0.7f64.sqrt() / s, 1e-12));
    for q in [&soft, &sharp] {
        assert!(close(q.iter().sum::<f64>(), 1.0, 1e-12));
        assert!(q[0] > q[1] && q[1] > q[2]);
    }
}

#[test]
fn a_fit_finds_the_temperature_that_undoes_overconfidence() {
    let samples = distorted(4000, 3, 2.5, 7);
    let refs: Vec<&Sample> = samples.iter().collect();
    let t = fit_temperature(&refs);
    assert!((2.2..2.8).contains(&t), "fitted {t}");
    let before = metrics(&refs, 1.0);
    let after = metrics(&refs, t);
    assert!(after.ece < before.ece / 3.0, "{before:?} {after:?}");
    assert!(after.nll < before.nll && after.brier < before.brier);
    assert!(close(after.accuracy, before.accuracy, 1e-12));
    // A timid model is sharpened, and a calibrated one left alone.
    let timid = distorted(4000, 3, 0.5, 11);
    let t = fit_temperature(&timid.iter().collect::<Vec<_>>());
    assert!((0.42..0.6).contains(&t), "fitted {t}");
    let fine = distorted(4000, 3, 1.0, 13);
    let t = fit_temperature(&fine.iter().collect::<Vec<_>>());
    assert!((0.88..1.13).contains(&t), "fitted {t}");
}

#[test]
fn calibration_fits_each_kind_with_enough_samples() {
    let mut samples = distorted(400, 2, 3.0, 3);
    samples.extend(distorted(10, 2, 3.0, 5).into_iter().map(|mut s| {
        s.kind = QuestionKind::Risk;
        s
    }));
    let (cal, fits) = Calibration::fit("m", &samples, 30).unwrap();
    let t = cal.temperature(QuestionKind::Done).unwrap();
    assert!((2.3..3.8).contains(&t), "{t}");
    assert_eq!(cal.temperature(QuestionKind::Risk), None, "10 samples");
    assert_eq!(fits.len(), 2);
    let risk = fits.iter().find(|f| f.kind == QuestionKind::Risk).unwrap();
    assert_eq!((risk.temperature, risk.before), (None, risk.after));
    // It survives a round trip as JSON.
    let json = serde_json::to_string(&cal).unwrap();
    assert!(json.contains("\"done\":"), "{json}");
    let back: Calibration = serde_json::from_str(&json).unwrap();
    assert_eq!(back, cal);
    // A bad sample is named, not skipped.
    let mut bad = samples.clone();
    bad[3].truth = 5;
    let e = Calibration::fit("m", &bad, 30).unwrap_err();
    assert!(e.starts_with("sample 4:"), "{e}");
    // A temperature out of range is not used.
    let odd: Calibration =
        serde_json::from_str(r#"{"temperatures":{"done":0.0,"risk":1e9,"stale":2.0}}"#).unwrap();
    assert_eq!(odd.temperature(QuestionKind::Done), None);
    assert_eq!(odd.temperature(QuestionKind::Risk), None);
    assert_eq!(odd.temperature(QuestionKind::Stale), Some(2.0));
}

#[test]
fn questions_are_checked() {
    let mut q = yes_no(QuestionKind::Done);
    assert!(q.validate().is_ok());
    q.choices.truncate(1);
    assert!(matches!(q.validate(), Err(DecideError::Invalid(_))));
    let mut q = yes_no(QuestionKind::Done);
    q.choices[1].id = "yes".into();
    assert!(matches!(q.validate(), Err(DecideError::Invalid(m)) if m.contains("two answers")));
    let mut q = yes_no(QuestionKind::Done);
    q.choices = (0..27).map(|i| Choice::new(format!("c{i}"), "")).collect();
    assert!(q.validate().is_err());
    assert_eq!("Risk".parse::<QuestionKind>(), Ok(QuestionKind::Risk));
    assert!("risky".parse::<QuestionKind>().is_err());
}

#[tokio::test]
async fn the_gate_checks_answers_and_applies_the_kinds_temperature() {
    let d = Arc::new(FnDecider::always("m", "yes", 0.9));
    let mut cal = Calibration {
        model: "m".into(),
        ..Default::default()
    };
    cal.temperatures.insert(QuestionKind::Done, 2.0);
    let gate = DecisionGate::new(d.clone(), cal);
    let got = gate.ask(&yes_no(QuestionKind::Done), None).await.unwrap();
    assert!(got.calibrated);
    // softmax(ln p / 2) ∝ √p: √0.9 / (√0.9 + √0.1) = 0.75.
    assert!(close(got.probs[0], 0.75, 1e-12), "{got:?}");
    assert_eq!(got.best().0, 0);
    // Another kind has no temperature.
    let got = gate.ask(&yes_no(QuestionKind::Risk), None).await.unwrap();
    assert!(!got.calibrated && close(got.probs[0], 0.9, 1e-12));
    let no = got.p(&yes_no(QuestionKind::Risk), "no").unwrap();
    assert!(close(no, 0.1, 1e-12), "{no}");
    assert_eq!(got.p(&yes_no(QuestionKind::Risk), "maybe"), None);

    // An answer that is not a distribution over the choices is refused.
    let bad = DecisionGate::new(
        Arc::new(FnDecider::new("m", false, |_| Ok(vec![0.5, 0.6]))),
        Calibration::default(),
    );
    let e = bad
        .ask(&yes_no(QuestionKind::Done), None)
        .await
        .unwrap_err();
    assert!(matches!(e, DecideError::BadAnswer(_)), "{e}");
    let short = DecisionGate::new(
        Arc::new(FnDecider::new("m", false, |_| Ok(vec![1.0]))),
        Calibration::default(),
    );
    assert!(short.ask(&yes_no(QuestionKind::Done), None).await.is_err());
    // An invalid question never reaches the model.
    let mut q = yes_no(QuestionKind::Done);
    q.choices.pop();
    assert!(gate.ask(&q, None).await.is_err());
    assert_eq!(d.asked().len(), 2);
}

#[tokio::test]
async fn only_a_model_that_looks_is_given_the_screen() {
    let f = frame();
    let blind = Arc::new(FnDecider::always("text", "yes", 0.9));
    DecisionGate::new(blind.clone(), Calibration::default())
        .ask(&yes_no(QuestionKind::Done), Some(&f))
        .await
        .unwrap();
    assert_eq!(blind.asked()[0].frame, None);
    let seeing = Arc::new(FnDecider::new("vl", true, |_| Ok(vec![0.5, 0.5])));
    DecisionGate::new(seeing.clone(), Calibration::default())
        .ask(&yes_no(QuestionKind::Done), Some(&f))
        .await
        .unwrap();
    assert_eq!(seeing.asked()[0].frame, Some((8, 4)));
}

/// A server that names the model that answered, which need not be the
/// name it was asked by (an alias it resolves to a snapshot).
struct Served(&'static str);

impl Decider for Served {
    fn model(&self) -> &str {
        "luna"
    }

    fn decide<'a>(&'a self, _: &'a Question, _: Option<&'a MaskedFrame>) -> DecideFuture<'a> {
        Box::pin(async move {
            Ok(Decision {
                probs: vec![0.9, 0.1],
                coverage: None,
                model: self.0.to_string(),
                elapsed: std::time::Duration::ZERO,
                calibrated: false,
            })
        })
    }
}

/// A temperature fits the model it was fitted for: it tempers answers
/// that model gave, never those of the snapshot an alias moved on to, and
/// temperatures fitted for no model temper nothing.
#[tokio::test]
async fn a_temperature_tempers_only_answers_from_the_model_it_was_fitted_for() {
    let mut cal = Calibration {
        model: "luna-2026-12-01".into(),
        ..Default::default()
    };
    cal.temperatures.insert(QuestionKind::Done, 2.0);
    let done = yes_no(QuestionKind::Done);
    let same = DecisionGate::new(Arc::new(Served("luna-2026-12-01")), cal.clone());
    let got = same.ask(&done, None).await.unwrap();
    assert!(
        got.calibrated && close(got.probs[0], 0.75, 1e-12),
        "{got:?}"
    );
    let moved = DecisionGate::new(Arc::new(Served("luna-2027-02-01")), cal.clone());
    let got = moved.ask(&done, None).await.unwrap();
    assert!(
        !got.calibrated && close(got.probs[0], 0.9, 1e-12),
        "{got:?}"
    );
    assert_eq!(got.model, "luna-2027-02-01");
    cal.model.clear();
    let unnamed = DecisionGate::new(Arc::new(Served("luna-2026-12-01")), cal);
    assert!(!unnamed.ask(&done, None).await.unwrap().calibrated);
    // A fit names its model, and a file's misspelled key is an error.
    assert!(Calibration::fit(" ", &[], 30).is_err());
    let misspelled = r#"{"modle":"luna","temperatures":{"done":2.0}}"#;
    assert!(serde_json::from_str::<Calibration>(misspelled).is_err());
}

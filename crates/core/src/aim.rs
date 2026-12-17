//! Aim verification: where a model says to act, checked against what is on
//! the screen.
//!
//! Live multimodal models name the right control far more reliably than
//! they point at it. In PLAN.md §1.4, `gemini-4-live` named the right
//! button 6 times out of 6 and missed it by 240–440 pt every time. So the
//! runner resolves a target that has a name by the name (the
//! accessibility tree, the page's DOM, or on-device text recognition), and
//! the model's point only chooses between controls that share the name
//! ([`pick_by_aim`]).
//!
//! Every such resolution is also a free landmark: the model aimed *here*,
//! and the control it named is *there*. [`AimCalibration`] fits the
//! landmarks of one screen with a per-axis linear correction
//! ([`AimModel`]) and applies it to bare points on that screen (canvases,
//! boards, anything without names). The correction is used only when it
//! predicts each landmark from the others better than the raw aim does, so
//! a model whose errors are random is left alone. A different screen
//! starts from nothing: calibration from one screen does not carry over to
//! another (PLAN.md §1.4: 0 sessions out of 5).

use std::collections::VecDeque;

use serde::Serialize;

use crate::geometry::{Point, Rect};

/// How a model's aim was checked, for the step report.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AimHow {
    /// The target's name (or ref) decided where to act.
    Snapped,
    /// Several controls have the name; the model's point chose one.
    Picked,
    /// Found by on-device text recognition: no element had the name.
    Ocr,
    /// A bare point, corrected with this screen's landmarks.
    Calibrated,
    /// A described target (`vla_hint`) a grounding model found.
    Grounded,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AimReport {
    pub how: AimHow,
    /// From the model's point to the control it named, in points.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_pt: Option<f64>,
    /// How far a calibrated point was moved, in points.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub moved_pt: Option<f64>,
    /// The landmarks behind a correction.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub landmarks: Option<u32>,
    /// The grounding model that found a described target.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

fn tenth(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

impl AimReport {
    /// A named control found at `at`; the model aimed at `aimed`.
    pub fn found(how: AimHow, aimed: Point, at: Point) -> Self {
        AimReport {
            how,
            error_pt: Some(tenth(aimed.distance(at))),
            moved_pt: None,
            landmarks: None,
            model: None,
        }
    }

    /// A described target `model` found at `at`; the planner aimed at
    /// `aimed`, if it gave a point.
    pub fn grounded(model: &str, aimed: Option<Point>, at: Point) -> Self {
        AimReport {
            how: AimHow::Grounded,
            error_pt: aimed.map(|a| tenth(a.distance(at))),
            moved_pt: None,
            landmarks: None,
            model: Some(model.to_string()),
        }
    }

    /// A bare point moved from `from` to `to` by `landmarks` landmarks.
    pub fn calibrated(from: Point, to: Point, landmarks: usize) -> Self {
        AimReport {
            how: AimHow::Calibrated,
            error_pt: None,
            moved_pt: Some(tenth(from.distance(to))),
            landmarks: Some(u32::try_from(landmarks).unwrap_or(u32::MAX)),
            model: None,
        }
    }
}

/// Distance from `p` to the nearest point of `r` (0 inside it).
pub fn distance_to(r: &Rect, p: Point) -> f64 {
    let dx = (r.x - p.x).max(p.x - r.max_x()).max(0.0);
    let dy = (r.y - p.y).max(p.y - r.max_y()).max(0.0);
    dx.hypot(dy)
}

/// How much nearer the nearest candidate must be than the next one.
const MARGIN_PT: f64 = 24.0;

/// Which of `frames` (controls that share a name) the model aimed at.
/// That is the smallest frame containing the point, or else the nearest
/// frame, if it is within `reach` points and clearly nearer than the next
/// (at most half as far, and at least 24 pt nearer). `None` means the aim
/// does not decide.
pub fn pick_by_aim(frames: &[Rect], aim: Point, reach: f64) -> Option<usize> {
    if !aim.is_finite() || frames.is_empty() {
        return None;
    }
    let inside = frames
        .iter()
        .enumerate()
        .filter(|(_, r)| r.contains(aim))
        .min_by(|a, b| a.1.area().total_cmp(&b.1.area()));
    if let Some((i, _)) = inside {
        return Some(i);
    }
    let mut near: Vec<(usize, f64)> = frames
        .iter()
        .map(|r| distance_to(r, aim))
        .enumerate()
        .collect();
    near.sort_by(|a, b| a.1.total_cmp(&b.1));
    let (i, d1) = near[0];
    if d1 > reach {
        return None;
    }
    match near.get(1) {
        Some(&(_, d2)) if d2 < 2.0 * d1 || d2 - d1 < MARGIN_PT => None,
        _ => Some(i),
    }
}

/// One landmark: where the model aimed, and where the control it named is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AimSample {
    pub aimed: Point,
    pub truth: Point,
}

/// A per-axis linear correction of a model's aim:
/// `x' = sx·x + tx`, `y' = sy·y + ty`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AimModel {
    pub sx: f64,
    pub tx: f64,
    pub sy: f64,
    pub ty: f64,
}

/// Landmarks must spread this far along an axis to fit a scale on it.
const MIN_SPREAD_PT: f64 = 120.0;
/// A fitted scale outside this range is not believed; an offset is fitted
/// instead.
const SCALE_RANGE: std::ops::RangeInclusive<f64> = 0.5..=2.0;
/// A landmark is an outlier when it is off the fit by more than three
/// times the median, and by this much at least.
const OUTLIER_FLOOR_PT: f64 = 24.0;

fn mean(v: &[f64]) -> f64 {
    v.iter().sum::<f64>() / v.len() as f64
}

fn median(v: &[f64]) -> f64 {
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    let n = s.len();
    if n % 2 == 1 {
        s[n / 2]
    } else {
        (s[n / 2 - 1] + s[n / 2]) / 2.0
    }
}

/// `truth ≈ s·aimed + t` on one axis: a scale too once the landmarks
/// spread out, an offset alone before that.
fn fit_axis(aimed: &[f64], truth: &[f64]) -> (f64, f64) {
    let (ma, mt) = (mean(aimed), mean(truth));
    let lo = aimed.iter().copied().fold(f64::INFINITY, f64::min);
    let hi = aimed.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if aimed.len() >= 2 && hi - lo >= MIN_SPREAD_PT {
        let var: f64 = aimed.iter().map(|a| (a - ma).powi(2)).sum();
        let cov: f64 = aimed
            .iter()
            .zip(truth)
            .map(|(a, t)| (a - ma) * (t - mt))
            .sum();
        let s = cov / var;
        if SCALE_RANGE.contains(&s) {
            return (s, mt - s * ma);
        }
    }
    (1.0, mt - ma)
}

impl AimModel {
    pub const IDENTITY: AimModel = AimModel {
        sx: 1.0,
        tx: 0.0,
        sy: 1.0,
        ty: 0.0,
    };

    pub fn apply(&self, p: Point) -> Point {
        Point::new(self.sx * p.x + self.tx, self.sy * p.y + self.ty)
    }

    fn fit_all(samples: &[AimSample]) -> AimModel {
        let ax: Vec<f64> = samples.iter().map(|s| s.aimed.x).collect();
        let tx: Vec<f64> = samples.iter().map(|s| s.truth.x).collect();
        let ay: Vec<f64> = samples.iter().map(|s| s.aimed.y).collect();
        let ty: Vec<f64> = samples.iter().map(|s| s.truth.y).collect();
        let (sx, tx) = fit_axis(&ax, &tx);
        let (sy, ty) = fit_axis(&ay, &ty);
        AimModel { sx, tx, sy, ty }
    }

    /// Least squares on each axis. A landmark far off the rest (the model
    /// named one control and aimed at another) is dropped, and the fit is
    /// redone without it.
    pub fn fit(samples: &[AimSample]) -> Option<AimModel> {
        if samples.is_empty() {
            return None;
        }
        let first = Self::fit_all(samples);
        if samples.len() < 3 {
            return Some(first);
        }
        let residuals: Vec<f64> = samples
            .iter()
            .map(|s| first.apply(s.aimed).distance(s.truth))
            .collect();
        let cut = (3.0 * median(&residuals)).max(OUTLIER_FLOOR_PT);
        let kept: Vec<AimSample> = samples
            .iter()
            .zip(&residuals)
            .filter(|(_, r)| **r <= cut)
            .map(|(s, _)| *s)
            .collect();
        if kept.len() == samples.len() || kept.len() < 2 {
            return Some(first);
        }
        Some(Self::fit_all(&kept))
    }

    /// Mean distance from the corrected aim to the truth.
    pub fn mean_error(&self, samples: &[AimSample]) -> f64 {
        mean(
            &samples
                .iter()
                .map(|s| self.apply(s.aimed).distance(s.truth))
                .collect::<Vec<_>>(),
        )
    }
}

/// The mean error of predicting each landmark from a fit of the others.
fn leave_one_out_error(samples: &[AimSample]) -> f64 {
    let errors: Vec<f64> = (0..samples.len())
        .map(|i| {
            let rest: Vec<AimSample> = samples
                .iter()
                .enumerate()
                .filter(|(j, _)| *j != i)
                .map(|(_, s)| *s)
                .collect();
            let m = AimModel::fit(&rest).unwrap_or(AimModel::IDENTITY);
            m.apply(samples[i].aimed).distance(samples[i].truth)
        })
        .collect();
    median(&errors)
}

/// What identifies one screen for calibration: the app and its window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenKey {
    pub pid: Option<i32>,
    pub app: String,
    pub window: Option<String>,
}

/// Landmarks before any correction is tried.
const MIN_LANDMARKS: usize = 2;
/// A correction is used only if it brings the landmarks' error down to
/// this fraction of the raw error, or lower.
const MIN_GAIN: f64 = 0.7;

/// The landmarks of the current screen, and the correction they support.
#[derive(Clone, Debug, Default)]
pub struct AimCalibration {
    key: Option<ScreenKey>,
    samples: VecDeque<AimSample>,
    model: Option<AimModel>,
}

impl AimCalibration {
    /// The most recent landmarks kept.
    pub const MAX_LANDMARKS: usize = 16;

    /// The model aimed at `aimed` for the control at `truth` on screen
    /// `key`. Another screen's landmarks are forgotten.
    pub fn record(&mut self, key: &ScreenKey, aimed: Point, truth: Point) {
        if !aimed.is_finite() || !truth.is_finite() {
            return;
        }
        if self.key.as_ref() != Some(key) {
            self.key = Some(key.clone());
            self.samples.clear();
        }
        if self.samples.len() == Self::MAX_LANDMARKS {
            self.samples.pop_front();
        }
        self.samples.push_back(AimSample { aimed, truth });
        self.model = self.refit();
    }

    fn refit(&self) -> Option<AimModel> {
        if self.samples.len() < MIN_LANDMARKS {
            return None;
        }
        let s: Vec<AimSample> = self.samples.iter().copied().collect();
        let raw = median(
            &s.iter()
                .map(|x| x.aimed.distance(x.truth))
                .collect::<Vec<_>>(),
        );
        (leave_one_out_error(&s) <= MIN_GAIN * raw)
            .then(|| AimModel::fit(&s))
            .flatten()
    }

    /// `p` corrected for screen `key`, and the number of landmarks behind
    /// the correction; `None` when there is no trustworthy correction.
    pub fn correct(&self, key: &ScreenKey, p: Point) -> Option<(Point, usize)> {
        if self.key.as_ref() != Some(key) || !p.is_finite() {
            return None;
        }
        Some((self.model?.apply(p), self.samples.len()))
    }

    /// Landmarks recorded for screen `key`.
    pub fn landmarks(&self, key: &ScreenKey) -> usize {
        if self.key.as_ref() == Some(key) {
            self.samples.len()
        } else {
            0
        }
    }

    pub fn model(&self) -> Option<AimModel> {
        self.model
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(window: &str) -> ScreenKey {
        ScreenKey {
            pid: Some(7),
            app: "Chess".into(),
            window: Some(window.into()),
        }
    }

    #[test]
    fn the_aim_picks_between_controls_that_share_a_name() {
        let rows = [
            Rect::new(100.0, 100.0, 80.0, 24.0),
            Rect::new(100.0, 300.0, 80.0, 24.0),
            Rect::new(100.0, 500.0, 80.0, 24.0),
        ];
        // Inside one.
        assert_eq!(pick_by_aim(&rows, Point::new(140.0, 310.0), 400.0), Some(1));
        // Near one, far from the others.
        assert_eq!(pick_by_aim(&rows, Point::new(230.0, 505.0), 400.0), Some(2));
        // Halfway between two: no guess.
        assert_eq!(pick_by_aim(&rows, Point::new(140.0, 212.0), 400.0), None);
        // Out of reach.
        assert_eq!(pick_by_aim(&rows, Point::new(1400.0, 300.0), 400.0), None);
        // Nested frames: the smallest that contains the point.
        let nested = [
            Rect::new(0.0, 0.0, 500.0, 500.0),
            Rect::new(10.0, 10.0, 50.0, 20.0),
        ];
        assert_eq!(pick_by_aim(&nested, Point::new(20.0, 20.0), 100.0), Some(1));
        assert_eq!(pick_by_aim(&[], Point::new(1.0, 1.0), 100.0), None);
        assert_eq!(pick_by_aim(&rows, Point::new(f64::NAN, 1.0), 100.0), None);
    }

    #[test]
    fn a_systematic_aim_error_is_learned_and_outliers_are_ignored() {
        // The model squeezes x by 10 % and aims 180 pt low.
        let truth = |p: Point| Point::new(0.9 * p.x + 60.0, p.y + 180.0);
        let aimed: Vec<Point> = [
            (100.0, 100.0),
            (900.0, 150.0),
            (500.0, 700.0),
            (1200.0, 600.0),
        ]
        .into_iter()
        .map(|(x, y)| Point::new(x, y))
        .collect();
        let mut samples: Vec<AimSample> = aimed
            .iter()
            .map(|&a| AimSample {
                aimed: a,
                truth: truth(a),
            })
            .collect();
        // The model named one control and pointed at another.
        samples.push(AimSample {
            aimed: Point::new(300.0, 300.0),
            truth: Point::new(1300.0, 50.0),
        });
        let m = AimModel::fit(&samples).unwrap();
        assert!(
            (m.sx - 0.9).abs() < 1e-9 && (m.tx - 60.0).abs() < 1e-6,
            "{m:?}"
        );
        assert!(
            (m.sy - 1.0).abs() < 1e-9 && (m.ty - 180.0).abs() < 1e-6,
            "{m:?}"
        );
        let p = Point::new(700.0, 400.0);
        assert!(m.apply(p).distance(truth(p)) < 1e-6);

        // One landmark: an offset only.
        let one = AimModel::fit(&samples[..1]).unwrap();
        assert_eq!((one.sx, one.sy), (1.0, 1.0));
        // Landmarks bunched on one axis: no scale on it.
        let bunched = [
            AimSample {
                aimed: Point::new(100.0, 100.0),
                truth: Point::new(150.0, 90.0),
            },
            AimSample {
                aimed: Point::new(140.0, 600.0),
                truth: Point::new(190.0, 590.0),
            },
        ];
        let b = AimModel::fit(&bunched).unwrap();
        assert_eq!(b.sx, 1.0);
        assert!((b.tx - 50.0).abs() < 1e-9 && (b.ty + 10.0).abs() < 1e-9);
        assert_eq!(AimModel::fit(&[]), None);
    }

    #[test]
    fn calibration_corrects_only_the_screen_it_was_learned_on() {
        let truth = |p: Point| Point::new(p.x - 240.0, p.y + 310.0);
        let mut cal = AimCalibration::default();
        let board = key("Board");
        let p = Point::new(600.0, 300.0);
        assert_eq!(cal.correct(&board, p), None, "no landmarks yet");
        for (x, y) in [(400.0, 100.0), (900.0, 200.0), (700.0, 500.0)] {
            let a = Point::new(x, y);
            cal.record(&board, a, truth(a));
        }
        let (fixed, n) = cal.correct(&board, p).unwrap();
        assert!(fixed.distance(truth(p)) < 1e-6);
        assert_eq!(n, 3);
        // Another window: nothing carries over.
        assert_eq!(cal.correct(&key("Settings"), p), None);
        cal.record(&key("Settings"), p, truth(p));
        assert_eq!(cal.landmarks(&board), 0);
        assert_eq!(cal.landmarks(&key("Settings")), 1);
    }

    #[test]
    fn random_aim_errors_are_not_corrected() {
        // Errors with no pattern: a fit would only add noise.
        let mut cal = AimCalibration::default();
        let k = key("Board");
        let jitter = [
            (90.0, -40.0),
            (-70.0, 85.0),
            (60.0, 75.0),
            (-95.0, -60.0),
            (20.0, -100.0),
            (-30.0, 95.0),
        ];
        for (i, (dx, dy)) in jitter.into_iter().enumerate() {
            let a = Point::new(150.0 + 200.0 * i as f64, 120.0 + 110.0 * i as f64);
            cal.record(&k, a, Point::new(a.x + dx, a.y + dy));
        }
        assert_eq!(cal.model(), None);
        assert_eq!(cal.correct(&k, Point::new(500.0, 500.0)), None);
    }

    #[test]
    fn only_the_latest_landmarks_are_kept() {
        let mut cal = AimCalibration::default();
        let k = key("Board");
        for i in 0..40 {
            let a = Point::new(f64::from(i) * 30.0, f64::from(i) * 20.0);
            cal.record(&k, a, Point::new(a.x + 100.0, a.y));
        }
        assert_eq!(cal.landmarks(&k), AimCalibration::MAX_LANDMARKS);
        let (p, _) = cal.correct(&k, Point::new(10.0, 10.0)).unwrap();
        assert!(p.distance(Point::new(110.0, 10.0)) < 1e-6);
    }

    #[test]
    fn reports_serialize_compactly() {
        let r = AimReport::found(
            AimHow::Snapped,
            Point::new(0.0, 0.0),
            Point::new(300.0, 400.0),
        );
        assert_eq!(
            serde_json::to_value(&r).unwrap(),
            serde_json::json!({ "how": "snapped", "error_pt": 500.0 })
        );
        let c = AimReport::calibrated(Point::new(0.0, 0.0), Point::new(3.0, 4.0), 3);
        assert_eq!(
            serde_json::to_value(&c).unwrap(),
            serde_json::json!({ "how": "calibrated", "moved_pt": 5.0, "landmarks": 3 })
        );
        assert_eq!(
            distance_to(&Rect::new(0.0, 0.0, 10.0, 10.0), Point::new(13.0, 14.0)),
            5.0
        );
        assert_eq!(
            distance_to(&Rect::new(0.0, 0.0, 10.0, 10.0), Point::new(5.0, 5.0)),
            0.0
        );
    }
}

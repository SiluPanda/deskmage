//! 6-clock turn telemetry.
//!
//! Every turn is measured from one origin, `t_speech_end` (the true end of
//! the user's speech, or the moment a typed/MCP command arrived), to six
//! marks:
//!
//! | clock        | meaning                                                   |
//! |--------------|-----------------------------------------------------------|
//! | `endpoint`   | the endpointer declared end-of-utterance                  |
//! | `feedback`   | first visible/audible acknowledgement (pill, earcon)      |
//! | `pointer`    | the companion pointer started moving / first input event  |
//! | `action`     | the first action was dispatched to the OS / browser       |
//! | `ui_settled` | the UI settled after the last action                      |
//! | `done`       | the turn finished and the result was reported             |
//!
//! Marks are first-write-wins and stored as signed microseconds (feedback
//! can legitimately precede `t_speech_end`, e.g. a listening earcon). The
//! one exception is `ui_settled`: each input to the UI reopens it
//! ([`TurnClocks::clear`]), so it is the settle after the last action, not
//! after the first. Records are written as JSON Lines.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tokio::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Clock {
    Endpoint,
    Feedback,
    Pointer,
    Action,
    UiSettled,
    Done,
}

impl Clock {
    pub const ALL: [Clock; 6] = [
        Clock::Endpoint,
        Clock::Feedback,
        Clock::Pointer,
        Clock::Action,
        Clock::UiSettled,
        Clock::Done,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Clock::Endpoint => "endpoint",
            Clock::Feedback => "feedback",
            Clock::Pointer => "pointer",
            Clock::Action => "action",
            Clock::UiSettled => "ui_settled",
            Clock::Done => "done",
        }
    }

    fn idx(self) -> usize {
        self as usize
    }
}

/// Marks for one turn.
#[derive(Debug)]
pub struct TurnClocks {
    origin: Instant,
    marks: Mutex<[Option<i64>; 6]>,
}

fn signed_us(from: Instant, to: Instant) -> i64 {
    if to >= from {
        i64::try_from((to - from).as_micros()).unwrap_or(i64::MAX)
    } else {
        -i64::try_from((from - to).as_micros()).unwrap_or(i64::MAX)
    }
}

impl TurnClocks {
    pub fn new(origin: Instant) -> Self {
        Self {
            origin,
            marks: Mutex::new([None; 6]),
        }
    }

    pub fn origin(&self) -> Instant {
        self.origin
    }

    /// Record `clock` now. Returns false if it was already recorded.
    pub fn mark(&self, clock: Clock) -> bool {
        self.mark_at(clock, Instant::now())
    }

    pub fn mark_at(&self, clock: Clock, at: Instant) -> bool {
        let mut m = self.marks.lock().unwrap_or_else(|e| e.into_inner());
        let slot = &mut m[clock.idx()];
        if slot.is_some() {
            return false;
        }
        *slot = Some(signed_us(self.origin, at));
        true
    }

    /// Forget `clock`, so its next mark counts (an input reopens
    /// `ui_settled`).
    pub fn clear(&self, clock: Clock) {
        self.marks.lock().unwrap_or_else(|e| e.into_inner())[clock.idx()] = None;
    }

    /// Microseconds from the origin.
    pub fn get(&self, clock: Clock) -> Option<i64> {
        self.marks.lock().unwrap_or_else(|e| e.into_inner())[clock.idx()]
    }

    pub fn record(&self, scenario: &str, run: u32) -> ClockRecord {
        let m = *self.marks.lock().unwrap_or_else(|e| e.into_inner());
        ClockRecord {
            scenario: scenario.to_string(),
            run,
            endpoint_us: m[0],
            feedback_us: m[1],
            pointer_us: m[2],
            action_us: m[3],
            ui_settled_us: m[4],
            done_us: m[5],
            notes: BTreeMap::new(),
        }
    }
}

/// One JSONL line.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClockRecord {
    pub scenario: String,
    pub run: u32,
    pub endpoint_us: Option<i64>,
    pub feedback_us: Option<i64>,
    pub pointer_us: Option<i64>,
    pub action_us: Option<i64>,
    pub ui_settled_us: Option<i64>,
    pub done_us: Option<i64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub notes: BTreeMap<String, serde_json::Value>,
}

impl ClockRecord {
    pub fn get(&self, c: Clock) -> Option<i64> {
        match c {
            Clock::Endpoint => self.endpoint_us,
            Clock::Feedback => self.feedback_us,
            Clock::Pointer => self.pointer_us,
            Clock::Action => self.action_us,
            Clock::UiSettled => self.ui_settled_us,
            Clock::Done => self.done_us,
        }
    }

    pub fn note(mut self, key: &str, value: impl Into<serde_json::Value>) -> Self {
        self.notes.insert(key.to_string(), value.into());
        self
    }

    /// Marks that are present must be non-decreasing in pipeline order
    /// (endpoint ≤ action ≤ ui_settled ≤ done; pointer ≤ action).
    pub fn is_consistent(&self) -> bool {
        let le = |a: Option<i64>, b: Option<i64>| match (a, b) {
            (Some(a), Some(b)) => a <= b,
            _ => true,
        };
        le(self.endpoint_us, self.action_us)
            && le(self.pointer_us, self.action_us)
            && le(self.action_us, self.ui_settled_us)
            && le(self.ui_settled_us, self.done_us)
            && le(self.action_us, self.done_us)
            && le(self.endpoint_us, self.done_us)
    }
}

/// JSON Lines writer.
pub struct JsonlWriter<W: Write> {
    w: W,
}

impl<W: Write> JsonlWriter<W> {
    pub fn new(w: W) -> Self {
        Self { w }
    }

    pub fn write<T: Serialize>(&mut self, rec: &T) -> io::Result<()> {
        serde_json::to_writer(&mut self.w, rec)?;
        self.w.write_all(b"\n")?;
        self.w.flush()
    }

    pub fn into_inner(self) -> W {
        self.w
    }
}

/// Nearest-rank summary statistics.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct LatencyStats {
    pub n: usize,
    pub min: f64,
    pub p50: f64,
    pub p90: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
    pub mean: f64,
}

impl LatencyStats {
    pub fn from_samples(samples: &[f64]) -> Option<Self> {
        let mut v: Vec<f64> = samples.iter().copied().filter(|x| x.is_finite()).collect();
        if v.is_empty() {
            return None;
        }
        v.sort_by(f64::total_cmp);
        let n = v.len();
        let pct = |p: f64| {
            // Nearest rank: ceil(p/100 · n), 1-based.
            let rank = ((p / 100.0) * n as f64).ceil().max(1.0) as usize;
            v[rank.min(n) - 1]
        };
        Some(Self {
            n,
            min: v[0],
            p50: pct(50.0),
            p90: pct(90.0),
            p95: pct(95.0),
            p99: pct(99.0),
            max: v[n - 1],
            mean: v.iter().sum::<f64>() / n as f64,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test(start_paused = true)]
    async fn marks_are_first_write_wins_and_signed() {
        let origin = Instant::now();
        let c = TurnClocks::new(origin);
        assert!(c.mark_at(Clock::Feedback, origin - Duration::from_millis(5)));
        tokio::time::advance(Duration::from_millis(12)).await;
        assert!(c.mark(Clock::Endpoint));
        assert!(!c.mark(Clock::Endpoint));
        tokio::time::advance(Duration::from_millis(30)).await;
        c.mark(Clock::Action);
        let r = c.record("t", 0);
        assert_eq!(r.feedback_us, Some(-5_000));
        assert_eq!(r.endpoint_us, Some(12_000));
        assert_eq!(r.action_us, Some(42_000));
        assert_eq!(r.done_us, None);
        assert!(r.is_consistent());
    }

    #[tokio::test(start_paused = true)]
    async fn a_cleared_clock_takes_its_next_mark() {
        let origin = Instant::now();
        let c = TurnClocks::new(origin);
        tokio::time::advance(Duration::from_millis(10)).await;
        assert!(c.mark(Clock::UiSettled));
        tokio::time::advance(Duration::from_millis(20)).await;
        assert!(!c.mark(Clock::UiSettled), "first write wins");
        c.clear(Clock::UiSettled);
        assert_eq!(c.get(Clock::UiSettled), None);
        assert!(c.mark(Clock::UiSettled));
        assert_eq!(c.get(Clock::UiSettled), Some(30_000));
    }

    #[test]
    fn jsonl_roundtrip() {
        let c = TurnClocks::new(Instant::now());
        c.mark(Clock::Done);
        let rec = c.record("quiet_screen", 3).note("tier", "green");
        let mut w = JsonlWriter::new(Vec::new());
        w.write(&rec).unwrap();
        w.write(&rec).unwrap();
        let out = String::from_utf8(w.into_inner()).unwrap();
        let lines: Vec<_> = out.lines().collect();
        assert_eq!(lines.len(), 2);
        let back: ClockRecord = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(back, rec);
    }

    #[test]
    fn nearest_rank_percentiles() {
        let v: Vec<f64> = (1..=100).map(f64::from).collect();
        let s = LatencyStats::from_samples(&v).unwrap();
        assert_eq!(
            (s.min, s.p50, s.p90, s.p95, s.p99, s.max),
            (1.0, 50.0, 90.0, 95.0, 99.0, 100.0)
        );
        let s = LatencyStats::from_samples(&[7.0]).unwrap();
        assert_eq!((s.p50, s.p99), (7.0, 7.0));
        assert!(LatencyStats::from_samples(&[]).is_none());
        let s = LatencyStats::from_samples(&[3.0, 1.0, 2.0, f64::NAN]).unwrap();
        assert_eq!((s.n, s.p50), (3, 2.0));
    }

    #[test]
    fn consistency_check() {
        let mut r = TurnClocks::new(Instant::now()).record("x", 0);
        r.action_us = Some(100);
        r.ui_settled_us = Some(50);
        assert!(!r.is_consistent());
    }
}

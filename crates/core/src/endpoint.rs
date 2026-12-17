//! End-of-utterance detection that steady fan noise and coughs do not break.
//!
//! A frame (10 ms hop) counts as **speech** only when it is both
//!
//! * energetic: more than `snr_db` above an adaptive noise floor (minimum
//!   statistics over the last 1.5 s, so a steady fan *becomes* the floor), and
//! * voiced: the normalized autocorrelation of the pre-emphasized signal
//!   peaks above `voicing` at a pitch lag (80–400 Hz). Pre-emphasis flattens
//!   low-frequency fan rumble, whose raw autocorrelation would otherwise look
//!   periodic; coughs and other broadband bursts are aperiodic.
//!
//! The endpoint fires after `hangover` of non-speech following speech. A
//! voiced burst inside the hangover pauses the countdown and resets it once
//! it lasts `resume` — 60 ms, the same evidence that starts an utterance —
//! so a brief blip does not restart the wait while resumed speech does. A
//! longer resume window is unsafe: in noise a short word can stay voiced
//! for less than it, the gaps on either side of the word then add up, and
//! the turn is cut in two. On the bench's fan sweep a 120 ms window cut off
//! 0.3 % of turns at 9–12 dB SNR and 3.2 % at 6–9 dB; 60 ms cut off none of
//! the 940 turns at 6 dB SNR or better.
//!
//! The streaming transcript shapes the wait ([`Pause`]). When it looks
//! syntactically unfinished ("…open the settings and"), the caller sets a
//! semantic *hold* and the longer `hold_hangover` applies, so mid-sentence
//! thinking pauses do not cut the user off. When it is already a whole
//! command ("scroll down"), the caller says so and the short
//! `quick_hangover` applies: speculative endpointing, so an instant command
//! runs well before the usual hangover is over. Either lasts until the
//! endpoint it shapes.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct EndpointerConfig {
    pub sample_rate: u32,
    /// Hop in samples (10 ms at 16 kHz).
    pub hop: usize,
    /// Analysis window for voicing, in samples.
    pub window: usize,
    pub snr_db: f32,
    pub voicing: f32,
    pub min_lag: usize,
    pub max_lag: usize,
    pub onset_ms: u32,
    pub hangover_ms: u32,
    /// The hangover after a whole command ([`Pause::Quick`]).
    #[serde(default = "default_quick_hangover_ms")]
    pub quick_hangover_ms: u32,
    pub hold_hangover_ms: u32,
    pub resume_ms: u32,
    pub floor_window_ms: u32,
    pub preemphasis: f32,
    /// Frames below this level are silence regardless of the floor.
    pub abs_floor_dbfs: f32,
}

impl Default for EndpointerConfig {
    fn default() -> Self {
        Self {
            sample_rate: 16_000,
            hop: 160,
            window: 480,
            snr_db: 9.0,
            voicing: 0.45,
            min_lag: 40,
            max_lag: 200,
            onset_ms: 60,
            hangover_ms: 300,
            quick_hangover_ms: default_quick_hangover_ms(),
            hold_hangover_ms: 700,
            resume_ms: 60,
            floor_window_ms: 1_500,
            preemphasis: 0.97,
            abs_floor_dbfs: -70.0,
        }
    }
}

fn default_quick_hangover_ms() -> u32 {
    120
}

/// How long a pause ends the utterance, as the streaming transcript so far
/// suggests ([`Vad::set_pause`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pause {
    /// It is already a whole command ("scroll down"): `quick_hangover`.
    Quick,
    /// `hangover`.
    #[default]
    Normal,
    /// It looks unfinished ("…open the settings and"): `hold_hangover`.
    Hold,
}

impl EndpointerConfig {
    fn frames(&self, ms: u32) -> u32 {
        let hop_ms = (self.hop as u64 * 1000 / u64::from(self.sample_rate)).max(1) as u32;
        ms.div_ceil(hop_ms).max(1)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum EndpointEvent {
    /// Speech onset; `sample` is the first sample of the onset run.
    SpeechStart { sample: u64 },
    /// End of utterance, decided at sample `decided_at`. `speech_end` is the
    /// end of the last speech frame.
    Endpoint { decided_at: u64, speech_end: u64 },
}

/// Per-frame classification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameClass {
    Quiet,
    /// Above the floor but aperiodic (fricatives, coughs, clatter).
    Energetic,
    Voiced,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameInfo {
    pub energy_db: f32,
    pub floor_db: f32,
    pub voicing: f32,
    pub class: FrameClass,
}

/// Streaming voice activity / endpoint detector.
pub trait Vad {
    /// Feed samples (any chunking); events are appended to `out`.
    fn push(&mut self, samples: &[f32], out: &mut Vec<EndpointEvent>);
    /// How long a pause ends the current utterance, from the streaming
    /// transcript. It goes back to [`Pause::Normal`] at each endpoint.
    fn set_pause(&mut self, _pause: Pause) {}
    fn name(&self) -> &'static str;
}

fn db(mean_square: f64) -> f32 {
    (10.0 * (mean_square + 1e-12).log10()) as f32
}

/// Normalized autocorrelation peak over `[min_lag, max_lag]`.
pub fn voicing_strength(x: &[f32], min_lag: usize, max_lag: usize) -> f32 {
    let n = x.len();
    if n <= max_lag + 16 {
        return 0.0;
    }
    // Prefix sums of squares for O(1) segment energies.
    let mut pre = Vec::with_capacity(n + 1);
    pre.push(0.0f64);
    for &v in x {
        let last = *pre.last().unwrap_or(&0.0);
        pre.push(last + f64::from(v) * f64::from(v));
    }
    let mut best = 0.0f64;
    for lag in min_lag..=max_lag {
        let m = n - lag;
        let mut num = 0.0f64;
        for i in 0..m {
            num += f64::from(x[i]) * f64::from(x[i + lag]);
        }
        let e0 = pre[m] - pre[0];
        let e1 = pre[n] - pre[lag];
        let den = (e0 * e1).sqrt();
        if den > 1e-12 {
            best = best.max(num / den);
        }
    }
    best as f32
}

/// Per-hop speech evidence: the pluggable half of voice activity detection.
///
/// A detector turns each hop of audio into a speech probability; the
/// [`Endpointing`] state machine around it decides onsets and endpoints
/// (onset run, hangover, semantic hold, resume) the same way for every
/// detector. [`AcousticDetector`] is ours (adaptive noise floor plus
/// voicing); a neural VAD such as Silero (512-sample hops at 16 kHz) drops
/// in by implementing this trait, alone or next to the acoustic one.
pub trait SpeechDetector: Send {
    /// Samples per decision.
    fn hop(&self) -> usize;
    fn sample_rate(&self) -> u32;
    /// Probability in `[0, 1]` that this hop (exactly [`hop`](Self::hop)
    /// samples) is speech.
    fn detect(&mut self, hop: &[f32]) -> f32;
    /// Diagnostics for the last hop, if the detector computes them.
    fn last_frame(&self) -> Option<FrameInfo> {
        None
    }
    fn name(&self) -> &'static str;
}

/// Energy above an adaptive noise floor, and voicing: see the module docs.
#[derive(Clone, Debug)]
pub struct AcousticDetector {
    cfg: EndpointerConfig,
    /// Pre-emphasized analysis window.
    window: Vec<f32>,
    prev_sample: f32,
    energies: Vec<f32>,
    energy_pos: usize,
    energy_len: usize,
    last: Option<FrameInfo>,
}

impl AcousticDetector {
    pub fn new(cfg: EndpointerConfig) -> Self {
        let floor_frames = cfg.frames(cfg.floor_window_ms) as usize;
        Self {
            window: vec![0.0; cfg.window.max(cfg.hop)],
            prev_sample: 0.0,
            energies: vec![0.0; floor_frames.max(1)],
            energy_pos: 0,
            energy_len: 0,
            last: None,
            cfg,
        }
    }

    pub fn config(&self) -> &EndpointerConfig {
        &self.cfg
    }

    fn floor_db(&self) -> f32 {
        self.energies[..self.energy_len]
            .iter()
            .copied()
            .fold(f32::INFINITY, f32::min)
    }

    /// Classify one hop.
    pub fn classify(&mut self, hop: &[f32]) -> FrameInfo {
        // Energy of the raw hop.
        let ms = hop
            .iter()
            .map(|&v| f64::from(v) * f64::from(v))
            .sum::<f64>()
            / hop.len().max(1) as f64;
        let energy_db = db(ms);
        // Slide the pre-emphasized window (window.len() >= hop by construction).
        let w = self.window.len();
        let h = hop.len().min(w);
        let hop = &hop[hop.len() - h..];
        self.window.copy_within(h.., 0);
        for (i, &s) in hop.iter().enumerate() {
            self.window[w - h + i] = s - self.cfg.preemphasis * self.prev_sample;
            self.prev_sample = s;
        }
        // Noise floor: minimum statistics (including this frame).
        self.energies[self.energy_pos] = energy_db;
        self.energy_pos = (self.energy_pos + 1) % self.energies.len();
        self.energy_len = (self.energy_len + 1).min(self.energies.len());
        let floor_db = self.floor_db();

        let energetic =
            energy_db > self.cfg.abs_floor_dbfs && energy_db - floor_db > self.cfg.snr_db;
        let voicing = if energetic {
            voicing_strength(&self.window, self.cfg.min_lag, self.cfg.max_lag)
        } else {
            0.0
        };
        let class = if !energetic {
            FrameClass::Quiet
        } else if voicing >= self.cfg.voicing {
            FrameClass::Voiced
        } else {
            FrameClass::Energetic
        };
        let info = FrameInfo {
            energy_db,
            floor_db,
            voicing,
            class,
        };
        self.last = Some(info);
        info
    }
}

impl SpeechDetector for AcousticDetector {
    fn hop(&self) -> usize {
        self.cfg.hop
    }

    fn sample_rate(&self) -> u32 {
        self.cfg.sample_rate
    }

    fn detect(&mut self, hop: &[f32]) -> f32 {
        // Energetic but aperiodic (coughs, clatter, fan bursts) is not speech.
        if self.classify(hop).class == FrameClass::Voiced {
            1.0
        } else {
            0.0
        }
    }

    fn last_frame(&self) -> Option<FrameInfo> {
        self.last
    }

    fn name(&self) -> &'static str {
        "opendive"
    }
}

/// Endpointing timing, in milliseconds; converted to hops of the detector.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointTiming {
    pub onset_ms: u32,
    pub hangover_ms: u32,
    #[serde(default = "default_quick_hangover_ms")]
    pub quick_hangover_ms: u32,
    pub hold_hangover_ms: u32,
    pub resume_ms: u32,
}

impl Default for EndpointTiming {
    fn default() -> Self {
        EndpointTiming::from(&EndpointerConfig::default())
    }
}

impl From<&EndpointerConfig> for EndpointTiming {
    fn from(c: &EndpointerConfig) -> Self {
        Self {
            onset_ms: c.onset_ms,
            hangover_ms: c.hangover_ms,
            quick_hangover_ms: c.quick_hangover_ms,
            hold_hangover_ms: c.hold_hangover_ms,
            resume_ms: c.resume_ms,
        }
    }
}

/// Hops covering `ms` (at least one), for hops of `hop` samples.
fn hops(ms: u32, hop: usize, sample_rate: u32) -> u32 {
    let hop_us = (hop as u64 * 1_000_000 / u64::from(sample_rate.max(1))).max(1);
    (u64::from(ms) * 1000).div_ceil(hop_us).max(1) as u32
}

/// The endpointing state machine around any [`SpeechDetector`].
#[derive(Clone, Debug)]
pub struct Endpointing<D> {
    detector: D,
    /// Probability at or above which a hop counts as speech.
    threshold: f32,
    onset_frames: u32,
    hangover_frames: u32,
    quick_frames: u32,
    hold_frames: u32,
    resume_frames: u32,
    pending: Vec<f32>,
    samples_seen: u64,
    in_speech: bool,
    voiced_run: u32,
    onset_start: u64,
    trail: u32,
    resume_run: u32,
    last_speech_end: u64,
    pause: Pause,
}

/// Our endpointer: [`Endpointing`] around the [`AcousticDetector`].
pub type Endpointer = Endpointing<AcousticDetector>;

impl Endpointer {
    pub fn new(cfg: EndpointerConfig) -> Self {
        let timing = EndpointTiming::from(&cfg);
        Endpointing::with_detector(AcousticDetector::new(cfg), timing)
    }

    pub fn config(&self) -> &EndpointerConfig {
        self.detector.config()
    }
}

impl<D: SpeechDetector> Endpointing<D> {
    pub fn with_detector(detector: D, timing: EndpointTiming) -> Self {
        let (hop, rate) = (detector.hop().max(1), detector.sample_rate());
        Self {
            threshold: 0.5,
            onset_frames: hops(timing.onset_ms, hop, rate),
            hangover_frames: hops(timing.hangover_ms, hop, rate),
            quick_frames: hops(timing.quick_hangover_ms, hop, rate),
            hold_frames: hops(timing.hold_hangover_ms, hop, rate),
            resume_frames: hops(timing.resume_ms, hop, rate),
            pending: Vec::with_capacity(hop * 4),
            samples_seen: 0,
            in_speech: false,
            voiced_run: 0,
            onset_start: 0,
            trail: 0,
            resume_run: 0,
            last_speech_end: 0,
            pause: Pause::Normal,
            detector,
        }
    }

    /// Speech probability at or above which a hop counts as speech
    /// (default 0.5).
    pub fn with_threshold(mut self, threshold: f32) -> Self {
        self.threshold = threshold;
        self
    }

    pub fn detector(&self) -> &D {
        &self.detector
    }

    pub fn last_frame(&self) -> Option<FrameInfo> {
        self.detector.last_frame()
    }

    pub fn in_speech(&self) -> bool {
        self.in_speech
    }

    /// Samples consumed so far (the clock of every event).
    pub fn samples_seen(&self) -> u64 {
        self.samples_seen
    }

    fn frame(&mut self, hop: &[f32], out: &mut Vec<EndpointEvent>) {
        let start = self.samples_seen;
        self.samples_seen += hop.len() as u64;
        let end = self.samples_seen;
        let voiced = self.detector.detect(hop) >= self.threshold;

        if !self.in_speech {
            if voiced {
                if self.voiced_run == 0 {
                    self.onset_start = start;
                }
                self.voiced_run += 1;
                if self.voiced_run >= self.onset_frames {
                    self.in_speech = true;
                    self.trail = 0;
                    self.resume_run = 0;
                    self.last_speech_end = end;
                    out.push(EndpointEvent::SpeechStart {
                        sample: self.onset_start,
                    });
                }
            } else {
                self.voiced_run = 0;
            }
            return;
        }

        if voiced {
            if self.trail == 0 {
                self.last_speech_end = end;
            } else {
                // Countdown paused; resumes speech only if sustained.
                self.resume_run += 1;
                if self.resume_run >= self.resume_frames {
                    self.trail = 0;
                    self.resume_run = 0;
                    self.last_speech_end = end;
                }
            }
            return;
        }
        self.resume_run = 0;
        self.trail += 1;
        let limit = match self.pause {
            Pause::Quick => self.quick_frames,
            Pause::Normal => self.hangover_frames,
            Pause::Hold => self.hold_frames,
        };
        if self.trail >= limit {
            out.push(EndpointEvent::Endpoint {
                decided_at: end,
                speech_end: self.last_speech_end,
            });
            self.in_speech = false;
            self.voiced_run = 0;
            self.trail = 0;
            self.pause = Pause::Normal;
        }
    }
}

impl<D: SpeechDetector> Vad for Endpointing<D> {
    fn push(&mut self, samples: &[f32], out: &mut Vec<EndpointEvent>) {
        let hop = self.detector.hop().max(1);
        let mut rest = samples;
        if !self.pending.is_empty() {
            let need = hop - self.pending.len();
            let take = need.min(rest.len());
            self.pending.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
            if self.pending.len() == hop {
                let buf = std::mem::take(&mut self.pending);
                self.frame(&buf, out);
                self.pending = buf;
                self.pending.clear();
            }
        }
        let mut chunks = rest.chunks_exact(hop);
        for c in &mut chunks {
            self.frame(c, out);
        }
        self.pending.extend_from_slice(chunks.remainder());
    }

    fn set_pause(&mut self, pause: Pause) {
        self.pause = pause;
    }

    fn name(&self) -> &'static str {
        self.detector.name()
    }
}

/// Baseline: fixed-threshold energy VAD with a fixed hangover (the classic
/// approach that steady fan noise breaks).
#[derive(Clone, Debug)]
pub struct NaiveEnergyVad {
    hop: usize,
    threshold_dbfs: f32,
    onset_frames: u32,
    hangover_frames: u32,
    pending: Vec<f32>,
    seen: u64,
    in_speech: bool,
    run: u32,
    onset_start: u64,
    silence: u32,
    last_speech_end: u64,
}

impl NaiveEnergyVad {
    pub fn new(sample_rate: u32, threshold_dbfs: f32, hangover_ms: u32) -> Self {
        let hop = (sample_rate / 100) as usize;
        Self {
            hop,
            threshold_dbfs,
            onset_frames: 6,
            hangover_frames: hangover_ms.div_ceil(10),
            pending: Vec::new(),
            seen: 0,
            in_speech: false,
            run: 0,
            onset_start: 0,
            silence: 0,
            last_speech_end: 0,
        }
    }

    fn frame(&mut self, hop: &[f32], out: &mut Vec<EndpointEvent>) {
        let start = self.seen;
        self.seen += hop.len() as u64;
        let ms = hop
            .iter()
            .map(|&v| f64::from(v) * f64::from(v))
            .sum::<f64>()
            / hop.len() as f64;
        let speech = db(ms) > self.threshold_dbfs;
        if !self.in_speech {
            if speech {
                if self.run == 0 {
                    self.onset_start = start;
                }
                self.run += 1;
                if self.run >= self.onset_frames {
                    self.in_speech = true;
                    self.silence = 0;
                    self.last_speech_end = self.seen;
                    out.push(EndpointEvent::SpeechStart {
                        sample: self.onset_start,
                    });
                }
            } else {
                self.run = 0;
            }
        } else if speech {
            self.silence = 0;
            self.last_speech_end = self.seen;
        } else {
            self.silence += 1;
            if self.silence >= self.hangover_frames {
                out.push(EndpointEvent::Endpoint {
                    decided_at: self.seen,
                    speech_end: self.last_speech_end,
                });
                self.in_speech = false;
                self.run = 0;
            }
        }
    }
}

impl Vad for NaiveEnergyVad {
    fn push(&mut self, samples: &[f32], out: &mut Vec<EndpointEvent>) {
        self.pending.extend_from_slice(samples);
        let hop = self.hop;
        let full = self.pending.len() / hop * hop;
        let buf: Vec<f32> = self.pending.drain(..full).collect();
        for c in buf.chunks_exact(hop) {
            self.frame(c, out);
        }
    }

    fn name(&self) -> &'static str {
        "naive_energy"
    }
}

/// Does a partial transcript look syntactically unfinished? (Trailing
/// conjunction, preposition, article or comma.) Used to set the semantic
/// hold while the user pauses mid-sentence.
pub fn looks_incomplete(partial: &str) -> bool {
    let t = partial.trim_end();
    if t.is_empty() {
        return false;
    }
    if t.ends_with([',', ':', ';', '-']) {
        return true;
    }
    let last = t
        .rsplit(|c: char| c.is_whitespace())
        .next()
        .unwrap_or("")
        .trim_matches(|c: char| !c.is_alphanumeric());
    const OPEN: &[&str] = &[
        "and", "or", "but", "then", "so", "the", "a", "an", "to", "of", "in", "on", "at", "for",
        "from", "with", "into", "onto", "my", "your", "this", "that", "these", "those", "is",
        "are", "and then", "called", "named", "about", "by", "under", "over", "after", "before",
        "if", "because", "where", "which", "um", "uh",
    ];
    OPEN.iter().any(|w| last.eq_ignore_ascii_case(w))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const SR: f32 = 16_000.0;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> f32 {
            // SplitMix64 → uniform [-1, 1).
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            (z >> 40) as f32 / (1u64 << 23) as f32 - 1.0
        }
    }

    fn amp(dbfs: f32) -> f32 {
        10f32.powf(dbfs / 20.0)
    }

    /// Harmonic "vowel" with a slowly varying pitch.
    fn voiced(ms: u32, f0: f32, dbfs: f32, phase: &mut f32) -> Vec<f32> {
        let n = (ms as f32 * SR / 1000.0) as usize;
        let a = amp(dbfs) * 0.5;
        (0..n)
            .map(|i| {
                let f = f0 * (1.0 + 0.05 * (i as f32 / n as f32));
                *phase += std::f32::consts::TAU * f / SR;
                let p = *phase;
                a * (p.sin()
                    + 0.6 * (2.0 * p).sin()
                    + 0.4 * (3.0 * p).sin()
                    + 0.25 * (4.0 * p).sin())
            })
            .collect()
    }

    fn silence(ms: u32) -> Vec<f32> {
        vec![0.0; (ms as f32 * SR / 1000.0) as usize]
    }

    /// Brown-ish fan noise (one-pole low-passed white noise).
    fn fan(ms: u32, dbfs: f32, rng: &mut Rng) -> Vec<f32> {
        let n = (ms as f32 * SR / 1000.0) as usize;
        let mut y = 0.0f32;
        let mut v: Vec<f32> = (0..n)
            .map(|_| {
                y = 0.98 * y + 0.02 * rng.next();
                y
            })
            .collect();
        let rms = (v.iter().map(|x| x * x).sum::<f32>() / n as f32)
            .sqrt()
            .max(1e-9);
        let g = amp(dbfs) / rms;
        v.iter_mut().for_each(|x| *x *= g);
        v
    }

    fn cough(ms: u32, dbfs: f32, rng: &mut Rng) -> Vec<f32> {
        let n = (ms as f32 * SR / 1000.0) as usize;
        let a = amp(dbfs) * 1.7;
        let mut lp = 0.0f32;
        (0..n)
            .map(|i| {
                let t = i as f32 / n as f32;
                let env = (t * 20.0).min(1.0) * (-4.0 * t).exp();
                let w = rng.next();
                lp = 0.6 * lp + 0.4 * w;
                a * env * (w - lp)
            })
            .collect()
    }

    fn mix(base: &mut [f32], add: &[f32]) {
        for (b, a) in base.iter_mut().zip(add) {
            *b += a;
        }
    }

    fn run(v: &mut dyn Vad, audio: &[f32], chunk: usize) -> Vec<EndpointEvent> {
        let mut out = Vec::new();
        for c in audio.chunks(chunk.max(1)) {
            v.push(c, &mut out);
        }
        out
    }

    fn utterance(rng_phase: &mut f32) -> Vec<f32> {
        let mut a = Vec::new();
        for (i, ms) in [180u32, 220, 160, 240].iter().enumerate() {
            a.extend(voiced(*ms, 120.0 + 15.0 * i as f32, -20.0, rng_phase));
            a.extend(silence(60));
        }
        a.truncate(a.len() - (60.0 * SR / 1000.0) as usize);
        a
    }

    fn endpoint_ms(ev: &[EndpointEvent], speech_end_sample: usize) -> Option<f32> {
        ev.iter().find_map(|e| match e {
            EndpointEvent::Endpoint { decided_at, .. } => {
                Some((*decided_at as f32 - speech_end_sample as f32) * 1000.0 / SR)
            }
            _ => None,
        })
    }

    #[test]
    fn quiet_room_endpoint_after_hangover() {
        let mut phase = 0.0;
        let mut a = silence(300);
        a.extend(utterance(&mut phase));
        let end = a.len();
        a.extend(silence(1_000));
        let ev = run(&mut Endpointer::new(EndpointerConfig::default()), &a, 160);
        assert!(matches!(ev[0], EndpointEvent::SpeechStart { .. }));
        let ms = endpoint_ms(&ev, end).expect("endpoint");
        assert!(
            (290.0..=320.0).contains(&ms),
            "endpoint {ms} ms after speech end"
        );
        assert_eq!(ev.len(), 2, "{ev:?}");
    }

    #[test]
    fn steady_fan_does_not_hang_endpointing() {
        let mut rng = Rng(7);
        let mut phase = 0.0;
        let mut speech = silence(1_600);
        speech.extend(utterance(&mut phase));
        let end = speech.len();
        speech.extend(silence(1_500));
        let mut a = fan(speech.len() as u32 * 1000 / 16_000 + 1, -38.0, &mut rng);
        a.truncate(speech.len());
        mix(&mut a, &speech);
        let ours = run(&mut Endpointer::new(EndpointerConfig::default()), &a, 333);
        let ms = endpoint_ms(&ours, end).expect("our endpoint fires under fan noise");
        assert!((280.0..=340.0).contains(&ms), "endpoint {ms} ms");
        assert_eq!(
            ours.iter()
                .filter(|e| matches!(e, EndpointEvent::SpeechStart { .. }))
                .count(),
            1
        );
        // The naive energy VAD never ends the utterance.
        let naive = run(&mut NaiveEnergyVad::new(16_000, -40.0, 300), &a, 333);
        assert!(endpoint_ms(&naive, end).is_none(), "{naive:?}");
    }

    #[test]
    fn cough_after_speech_does_not_delay_endpoint() {
        let mut rng = Rng(11);
        let mut phase = 0.0;
        let mut a = silence(300);
        a.extend(utterance(&mut phase));
        let end = a.len();
        a.extend(silence(80));
        a.extend(cough(220, -14.0, &mut rng));
        a.extend(silence(1_000));
        let ours = run(&mut Endpointer::new(EndpointerConfig::default()), &a, 160);
        let ms = endpoint_ms(&ours, end).expect("endpoint");
        assert!(ms <= 320.0, "cough delayed our endpoint to {ms} ms");
        let naive = run(&mut NaiveEnergyVad::new(16_000, -40.0, 300), &a, 160);
        let naive_ms = endpoint_ms(&naive, end).expect("naive endpoint");
        assert!(
            naive_ms >= ms + 150.0,
            "naive should wait out the cough: {naive_ms} vs {ms}"
        );
    }

    /// A short word inside an utterance (voiced for 100 ms) must reset the
    /// hangover. With the old 120 ms resume window it only paused the
    /// countdown, the gaps on either side added up to the hangover, and the
    /// turn was cut in two.
    #[test]
    fn short_word_mid_utterance_resets_the_hangover() {
        let mut phase = 0.0;
        let mut a = silence(300);
        a.extend(voiced(200, 130.0, -20.0, &mut phase));
        a.extend(silence(190));
        a.extend(voiced(100, 135.0, -20.0, &mut phase));
        a.extend(silence(150));
        a.extend(voiced(200, 125.0, -20.0, &mut phase));
        let end = a.len();
        a.extend(silence(1_000));
        let ev = run(&mut Endpointer::new(EndpointerConfig::default()), &a, 160);
        assert_eq!(ev.len(), 2, "a single utterance: {ev:?}");
        let ms = endpoint_ms(&ev, end).expect("endpoint");
        assert!(
            (290.0..=320.0).contains(&ms),
            "endpoint {ms} ms after speech end"
        );
        let old = run(
            &mut Endpointer::new(EndpointerConfig {
                resume_ms: 120,
                ..EndpointerConfig::default()
            }),
            &a,
            160,
        );
        assert!(
            endpoint_ms(&old, end).is_some_and(|ms| ms < 0.0),
            "the 120 ms window cuts this turn: {old:?}"
        );
    }

    /// A brief voiced blip after the utterance (shorter than `resume`) only
    /// pauses the countdown: it neither restarts the wait nor moves the end
    /// of speech.
    #[test]
    fn brief_blip_after_speech_only_pauses_the_countdown() {
        let mut phase = 0.0;
        let mut a = silence(300);
        a.extend(utterance(&mut phase));
        let end = a.len();
        a.extend(silence(100));
        a.extend(voiced(30, 200.0, -20.0, &mut phase));
        a.extend(silence(1_000));
        let ev = run(&mut Endpointer::new(EndpointerConfig::default()), &a, 160);
        assert_eq!(ev.len(), 2, "{ev:?}");
        let ms = endpoint_ms(&ev, end).expect("endpoint");
        assert!(
            (290.0..=350.0).contains(&ms),
            "endpoint {ms} ms after speech end"
        );
        let EndpointEvent::Endpoint { speech_end, .. } = ev[1] else {
            panic!("{ev:?}")
        };
        assert!(
            speech_end as usize <= end + 160,
            "the blip is not speech: {speech_end} vs {end}"
        );
    }

    #[test]
    fn semantic_hold_bridges_thinking_pause() {
        let mut phase = 0.0;
        let mut a = silence(300);
        a.extend(utterance(&mut phase));
        let pause_start = a.len();
        a.extend(silence(500));
        a.extend(utterance(&mut phase));
        let end = a.len();
        a.extend(silence(1_000));
        // Without hold: cut off inside the pause.
        let ev = run(&mut Endpointer::new(EndpointerConfig::default()), &a, 160);
        let first = endpoint_ms(&ev, pause_start).unwrap();
        assert!(first < 400.0);
        // With hold during the pause: one endpoint, after the real end.
        let mut ep = Endpointer::new(EndpointerConfig::default());
        let mut out = Vec::new();
        ep.push(&a[..pause_start], &mut out);
        ep.set_pause(Pause::Hold);
        ep.push(&a[pause_start..], &mut out);
        let ends: Vec<_> = out
            .iter()
            .filter(|e| matches!(e, EndpointEvent::Endpoint { .. }))
            .collect();
        assert_eq!(ends.len(), 1, "{out:?}");
        // The hold expires with the endpoint it produced; the hold length
        // applies only while the caller keeps it set.
        let ms = endpoint_ms(&out, end).unwrap();
        assert!((290.0..=720.0).contains(&ms), "{ms}");
    }

    /// A whole command ends after the quick hangover, and only that
    /// utterance: the next one waits the usual hangover again.
    #[test]
    fn a_whole_command_ends_after_the_quick_hangover() {
        let mut phase = 0.0;
        let mut a = silence(300);
        a.extend(utterance(&mut phase));
        let first_end = a.len();
        a.extend(silence(600));
        let second_start = a.len();
        a.extend(utterance(&mut phase));
        let second_end = a.len();
        a.extend(silence(600));
        let mut ep = Endpointer::new(EndpointerConfig::default());
        let mut out = Vec::new();
        ep.push(&a[..first_end], &mut out);
        ep.set_pause(Pause::Quick);
        ep.push(&a[first_end..second_start], &mut out);
        let quick = endpoint_ms(&out, first_end).expect("an endpoint");
        assert!((110.0..=140.0).contains(&quick), "{quick} ms");
        out.clear();
        ep.push(&a[second_start..], &mut out);
        let normal = endpoint_ms(&out, second_end).expect("an endpoint");
        assert!((290.0..=320.0).contains(&normal), "{normal} ms");
    }

    #[test]
    fn voicing_separates_tones_from_noise() {
        let mut phase = 0.0;
        let mut rng = Rng(3);
        let pre = |v: &[f32]| {
            let mut p = 0.0;
            v.iter()
                .map(|&s| {
                    let y = s - 0.97 * p;
                    p = s;
                    y
                })
                .collect::<Vec<f32>>()
        };
        let tone = pre(&voiced(30, 140.0, -20.0, &mut phase));
        assert!(voicing_strength(&tone, 40, 200) > 0.8);
        let noise = pre(&fan(30, -20.0, &mut rng));
        assert!(voicing_strength(&noise, 40, 200) < 0.45);
        let c = pre(&cough(30, -20.0, &mut rng));
        assert!(voicing_strength(&c, 40, 200) < 0.45);
    }

    /// A detector with Silero's shape (512-sample hops at 16 kHz, a speech
    /// probability per hop) drives the same endpointing: onset, hangover
    /// and semantic hold are converted to its 32 ms hops.
    #[test]
    fn any_speech_detector_drives_the_endpointing() {
        struct Scripted {
            probs: Vec<f32>,
            at: usize,
        }
        impl SpeechDetector for Scripted {
            fn hop(&self) -> usize {
                512
            }
            fn sample_rate(&self) -> u32 {
                16_000
            }
            fn detect(&mut self, hop: &[f32]) -> f32 {
                assert_eq!(hop.len(), 512);
                let p = self.probs.get(self.at).copied().unwrap_or(0.0);
                self.at += 1;
                p
            }
            fn name(&self) -> &'static str {
                "scripted"
            }
        }
        // 3 quiet hops, 10 speech hops (one dip to 0.4 inside), then quiet.
        let mut probs = vec![0.1, 0.2, 0.1];
        probs.extend([0.9, 0.8, 0.95, 0.9, 0.4, 0.9, 0.9, 0.85, 0.9, 0.9]);
        probs.extend(vec![0.05; 40]);
        let timing = EndpointTiming::default(); // 60 / 300 / 700 / 60 ms
        let mut ep = Endpointing::with_detector(Scripted { probs, at: 0 }, timing);
        assert_eq!(ep.name(), "scripted");
        let ev = run(&mut ep, &vec![0.0; 512 * 53], 1000);
        // Onset needs 60 ms = 2 hops of 32 ms: it starts at hop 3.
        assert_eq!(ev[0], EndpointEvent::SpeechStart { sample: 3 * 512 });
        // Speech ends after hop 12; 300 ms = 10 hops of hangover.
        assert_eq!(
            ev[1],
            EndpointEvent::Endpoint {
                decided_at: 23 * 512,
                speech_end: 13 * 512
            }
        );
        assert_eq!(ev.len(), 2);
        // The threshold is the endpointer's: above every probability the
        // detector gives, nothing counts as speech.
        let mut probs = vec![0.0; 3];
        probs.extend([0.9; 10]);
        probs.extend(vec![0.0; 40]);
        let mut strict =
            Endpointing::with_detector(Scripted { probs, at: 0 }, timing).with_threshold(0.95);
        assert!(run(&mut strict, &vec![0.0; 512 * 53], 512).is_empty());
    }

    #[test]
    fn incomplete_utterances() {
        assert!(looks_incomplete("open the settings and"));
        assert!(looks_incomplete("send it to"));
        assert!(looks_incomplete("first,"));
        assert!(!looks_incomplete("open the settings"));
        assert!(!looks_incomplete("scroll down"));
        assert!(!looks_incomplete(""));
    }

    proptest! {
        /// Chunking never changes the result.
        #[test]
        fn chunking_invariance(chunks in proptest::collection::vec(1usize..700, 1..40)) {
            let mut rng = Rng(5);
            let mut phase = 0.0;
            let mut a = silence(200);
            a.extend(utterance(&mut phase));
            a.extend(cough(150, -16.0, &mut rng));
            a.extend(silence(600));
            let reference = run(&mut Endpointer::new(EndpointerConfig::default()), &a, 160);
            let mut ep = Endpointer::new(EndpointerConfig::default());
            let mut out = Vec::new();
            let mut pos = 0;
            let mut i = 0;
            while pos < a.len() {
                let n = chunks[i % chunks.len()].min(a.len() - pos);
                ep.push(&a[pos..pos + n], &mut out);
                pos += n;
                i += 1;
            }
            prop_assert_eq!(out, reference);
        }
    }
}

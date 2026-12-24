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
//! unfinished ("…open the settings and", or the start of a command such as
//! "go to"), the caller sets a semantic *hold* and the longer
//! `hold_hangover` applies, so mid-sentence thinking pauses do not cut the
//! user off. The hold lasts until the endpoint it shapes.
//!
//! Being a whole command does not, alone, earn a shorter wait. This
//! detector hears unvoiced consonants as silence, so "search" (a whole
//! command) then "for" can leave a gap longer than a short hangover: the
//! bench's `mid_sentence_pause` cut 6 of 20 turns at "search" with a
//! 120 ms wait. And a transcript can lag the speech, showing a whole
//! command while the user is still talking. The *quick* pause
//! ([`Pause::Quick`], `quick_hangover`) is safe from both. It is only for
//! a command no more words can change ("new tab", unlike "search" or
//! "scroll down"). It needs a recognizer that gives word timings
//! ([`WordTiming`]), and it applies only while that transcript has
//! [caught up](Endpointing::caught_up) with the speech: the endpointer
//! heard no speech after its last word.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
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
    pub hold_hangover_ms: u32,
    /// The wait after a command no more words can change, on a transcript
    /// that has caught up with the speech ([`Pause::Quick`]). Never longer
    /// than `hangover_ms`.
    pub quick_hangover_ms: u32,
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
            hold_hangover_ms: 700,
            quick_hangover_ms: 150,
            resume_ms: 60,
            floor_window_ms: 1_500,
            preemphasis: 0.97,
            abs_floor_dbfs: -70.0,
        }
    }
}

/// How long a pause ends the utterance, as the streaming transcript so far
/// suggests ([`Vad::set_pause`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pause {
    /// `hangover`.
    #[default]
    Normal,
    /// It looks unfinished ("…open the settings and"): `hold_hangover`.
    Hold,
    /// A command no more words can change ("new tab"), on a transcript with
    /// word timings that has heard the speech through `heard_to_ms` (the
    /// end of its last word, on the clock of [`WordTiming`]). The wait is
    /// `quick_hangover` while that transcript has
    /// [caught up](Endpointing::caught_up) with the speech, and `hangover`
    /// otherwise.
    Quick { heard_to_ms: u64 },
}

/// A recognized word and when it was said. Times are milliseconds from the
/// start of the audio stream that the endpointer hears too (its first
/// sample is at 0 ms). On-device recognizers usually give word timings;
/// the live speech-to-speech APIs give text alone. Word timings are what
/// make a quick endpoint safe ([`Pause::Quick`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WordTiming {
    pub word: String,
    pub start_ms: u64,
    pub end_ms: u64,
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
        "deskmage"
    }
}

/// Endpointing timing, in milliseconds; converted to hops of the detector.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EndpointTiming {
    pub onset_ms: u32,
    pub hangover_ms: u32,
    pub hold_hangover_ms: u32,
    pub quick_hangover_ms: u32,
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
            hold_hangover_ms: c.hold_hangover_ms,
            quick_hangover_ms: c.quick_hangover_ms,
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
    /// While the user is speaking, the probability a hop needs to still
    /// count as speech ([`with_thresholds`](Self::with_thresholds)).
    keep: f32,
    onset_frames: u32,
    hangover_frames: u32,
    hold_frames: u32,
    quick_frames: u32,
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
        let quick_ms = timing.quick_hangover_ms.min(timing.hangover_ms);
        Self {
            threshold: 0.5,
            keep: 0.5,
            onset_frames: hops(timing.onset_ms, hop, rate),
            hangover_frames: hops(timing.hangover_ms, hop, rate),
            hold_frames: hops(timing.hold_hangover_ms, hop, rate),
            quick_frames: hops(quick_ms, hop, rate),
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
        self.keep = threshold;
        self
    }

    /// Two thresholds, as learned detectors want. A hop starts speech at
    /// `start` or above. While the user speaks, a hop still counts as
    /// speech down to `keep`, so a probability that wavers inside a word
    /// does not start the countdown. Once the countdown runs, only `start`
    /// pauses it. Silero's own setting is 0.5 and 0.35.
    pub fn with_thresholds(mut self, start: f32, keep: f32) -> Self {
        self.threshold = start;
        self.keep = keep.min(start);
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

    /// Whether a transcript that has heard the speech through `heard_to_ms`
    /// (the end of its last word: see [`WordTiming`]) has caught up with
    /// it, so that the words it shows are all the user said. It has when
    /// the endpointer heard no speech after that word. Speech that resumed
    /// after it would have moved the end of speech at least `resume` past
    /// it, since a hop counts as speech again only after `resume` of it. A
    /// time past the audio heard so far means the two clocks disagree, and
    /// that is not caught up either.
    pub fn caught_up(&self, heard_to_ms: u64) -> bool {
        let rate = u64::from(self.detector.sample_rate().max(1));
        let heard_to = heard_to_ms.saturating_mul(rate) / 1000;
        let resume = u64::from(self.resume_frames) * self.detector.hop().max(1) as u64;
        heard_to <= self.samples_seen && self.last_speech_end < heard_to.saturating_add(resume)
    }

    fn frame(&mut self, hop: &[f32], out: &mut Vec<EndpointEvent>) {
        let start = self.samples_seen;
        self.samples_seen += hop.len() as u64;
        let end = self.samples_seen;
        let p = self.detector.detect(hop);
        let voiced = p
            >= if self.in_speech && self.trail == 0 {
                self.keep
            } else {
                self.threshold
            };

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
            Pause::Normal => self.hangover_frames,
            Pause::Hold => self.hold_frames,
            Pause::Quick { heard_to_ms } if self.caught_up(heard_to_ms) => self.quick_frames,
            Pause::Quick { .. } => self.hangover_frames,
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

    /// A detector with Silero's shape: 512-sample hops at 16 kHz, and a
    /// speech probability per hop, here from a script.
    struct Scripted {
        probs: Vec<f32>,
        at: usize,
    }

    impl Scripted {
        fn new(probs: Vec<f32>) -> Self {
            Self { probs, at: 0 }
        }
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

    /// A detector with Silero's shape drives the same endpointing: onset,
    /// hangover and semantic hold are converted to its 32 ms hops.
    #[test]
    fn any_speech_detector_drives_the_endpointing() {
        // 3 quiet hops, 10 speech hops (one dip to 0.4 inside), then quiet.
        let mut probs = vec![0.1, 0.2, 0.1];
        probs.extend([0.9, 0.8, 0.95, 0.9, 0.4, 0.9, 0.9, 0.85, 0.9, 0.9]);
        probs.extend(vec![0.05; 40]);
        let timing = EndpointTiming::default(); // 60 / 300 / 700 / 60 ms
        let mut ep = Endpointing::with_detector(Scripted::new(probs), timing);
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
            Endpointing::with_detector(Scripted::new(probs), timing).with_threshold(0.95);
        assert!(run(&mut strict, &vec![0.0; 512 * 53], 512).is_empty());
    }

    /// A learned detector's probability wavers inside words. With two
    /// thresholds, a hop between them keeps the user speaking, so a stretch
    /// of them does not end the turn. Once the countdown runs, only a
    /// confident hop pauses it.
    #[test]
    fn two_thresholds_keep_a_wavering_probability_inside_the_turn() {
        // Speech, 12 hops at 0.45 (384 ms, more than the 300 ms hangover),
        // speech again, then quiet.
        let mut probs = vec![0.1; 3];
        probs.extend([0.9; 4]);
        probs.extend([0.45; 12]);
        probs.extend([0.9; 4]);
        probs.extend(vec![0.05; 40]);
        let audio = vec![0.0; 512 * probs.len()];
        let timing = EndpointTiming::default();
        // One threshold: the wavering stretch is silence, and it ends the
        // turn 10 hops (300 ms) after the last confident hop.
        let ev = run(
            &mut Endpointing::with_detector(Scripted::new(probs.clone()), timing),
            &audio,
            512,
        );
        assert_eq!(
            ev[1],
            EndpointEvent::Endpoint {
                decided_at: 17 * 512,
                speech_end: 7 * 512
            }
        );
        // Two: one turn, ended 10 hops after the speech that followed.
        let mut two =
            Endpointing::with_detector(Scripted::new(probs), timing).with_thresholds(0.5, 0.35);
        let ev = run(&mut two, &audio, 512);
        assert_eq!(
            ev,
            [
                EndpointEvent::SpeechStart { sample: 3 * 512 },
                EndpointEvent::Endpoint {
                    decided_at: 33 * 512,
                    speech_end: 23 * 512
                }
            ]
        );
        // The countdown started (0.1): hops at 0.45 do not pause it.
        let mut probs = vec![0.1; 3];
        probs.extend([0.9; 4]);
        probs.push(0.1);
        probs.extend([0.45; 12]);
        probs.extend(vec![0.05; 20]);
        let audio = vec![0.0; 512 * probs.len()];
        let mut two =
            Endpointing::with_detector(Scripted::new(probs), timing).with_thresholds(0.5, 0.35);
        let ev = run(&mut two, &audio, 512);
        assert_eq!(
            ev[1],
            EndpointEvent::Endpoint {
                decided_at: 17 * 512,
                speech_end: 7 * 512
            }
        );
    }

    /// Samples at 16 kHz → milliseconds.
    fn ms_of(samples: usize) -> u64 {
        samples as u64 / 16
    }

    /// A command no more words can change, on a transcript with word
    /// timings: once that transcript has caught up with the speech, the
    /// quick pause ends the turn. The transcript may come after the speech.
    #[test]
    fn a_caught_up_transcript_of_a_final_command_ends_the_turn_quickly() {
        let mut phase = 0.0;
        let mut a = silence(300);
        a.extend(utterance(&mut phase));
        let end = a.len();
        a.extend(silence(1_000));
        let quick = Pause::Quick {
            heard_to_ms: ms_of(end),
        };
        // The transcript arrives 100 ms after the speech: the quick pause
        // (150 ms) ends the turn.
        let late = end + 16 * 100;
        let mut ep = Endpointer::new(EndpointerConfig::default());
        let mut out = Vec::new();
        ep.push(&a[..late], &mut out);
        assert!(ep.caught_up(ms_of(end)));
        ep.set_pause(quick);
        ep.push(&a[late..], &mut out);
        let ms = endpoint_ms(&out, end).expect("endpoint");
        assert!((140.0..=170.0).contains(&ms), "{ms}");
        // 220 ms after: the quick pause is over, and the turn ends at once.
        let later = end + 16 * 220;
        let mut ep = Endpointer::new(EndpointerConfig::default());
        let mut out = Vec::new();
        ep.push(&a[..later], &mut out);
        assert!(out.len() == 1, "no endpoint yet: {out:?}");
        ep.set_pause(quick);
        ep.push(&a[later..], &mut out);
        let ms = endpoint_ms(&out, end).expect("endpoint");
        assert!((220.0..=240.0).contains(&ms), "{ms}");
    }

    /// The transcript shows a command, but the user went on speaking after
    /// its last word: the usual pause.
    #[test]
    fn speech_after_the_transcripts_last_word_keeps_the_usual_pause() {
        let mut phase = 0.0;
        let mut a = silence(300);
        a.extend(utterance(&mut phase));
        let first_end = a.len();
        a.extend(silence(100));
        a.extend(voiced(200, 130.0, -20.0, &mut phase));
        let end = a.len();
        a.extend(silence(1_000));
        // The transcript of the first part arrives during the second.
        let at = first_end + 16 * 200;
        let mut ep = Endpointer::new(EndpointerConfig::default());
        let mut out = Vec::new();
        ep.push(&a[..at], &mut out);
        assert!(!ep.caught_up(ms_of(first_end)));
        ep.set_pause(Pause::Quick {
            heard_to_ms: ms_of(first_end),
        });
        ep.push(&a[at..], &mut out);
        let ends = out
            .iter()
            .filter(|e| matches!(e, EndpointEvent::Endpoint { .. }))
            .count();
        assert_eq!(ends, 1, "{out:?}");
        let ms = endpoint_ms(&out, end).expect("endpoint");
        assert!((290.0..=320.0).contains(&ms), "{ms}");
    }

    /// Word times past the audio the endpointer has heard: the clocks
    /// disagree, so the transcript has not caught up, and the usual pause
    /// applies.
    #[test]
    fn a_transcript_ahead_of_the_audio_has_not_caught_up() {
        let mut phase = 0.0;
        let mut a = silence(300);
        a.extend(utterance(&mut phase));
        let end = a.len();
        a.extend(silence(1_000));
        let at = end + 16 * 100;
        let ahead = ms_of(at) + 2_000;
        let mut ep = Endpointer::new(EndpointerConfig::default());
        let mut out = Vec::new();
        ep.push(&a[..at], &mut out);
        assert!(!ep.caught_up(ahead));
        assert!(ep.caught_up(ms_of(end)));
        ep.set_pause(Pause::Quick { heard_to_ms: ahead });
        ep.push(&a[at..], &mut out);
        let ms = endpoint_ms(&out, end).expect("endpoint");
        assert!((290.0..=320.0).contains(&ms), "{ms}");
    }

    /// The voice session applies its pause to every chunk, so a quick
    /// pause stays set past its turn's endpoint. It does not shorten the
    /// next turn, whose speech came after that transcript's last word.
    #[test]
    fn a_quick_pause_left_from_the_last_turn_does_not_shorten_the_next() {
        let mut phase = 0.0;
        let mut a = silence(300);
        a.extend(utterance(&mut phase));
        let first_end = a.len();
        a.extend(silence(500));
        a.extend(utterance(&mut phase));
        let end = a.len();
        a.extend(silence(1_000));
        let quick = Pause::Quick {
            heard_to_ms: ms_of(first_end),
        };
        let mut ep = Endpointer::new(EndpointerConfig::default());
        let mut out = Vec::new();
        for c in a.chunks(160) {
            ep.set_pause(quick);
            ep.push(c, &mut out);
        }
        let ends: Vec<u64> = out
            .iter()
            .filter_map(|e| match e {
                EndpointEvent::Endpoint { decided_at, .. } => Some(*decided_at),
                EndpointEvent::SpeechStart { .. } => None,
            })
            .collect();
        assert_eq!(ends.len(), 2, "{out:?}");
        let first_ms = (ends[0] - first_end as u64) / 16;
        let second_ms = (ends[1] - end as u64) / 16;
        assert!((140..=170).contains(&first_ms), "{first_ms}");
        assert!((290..=320).contains(&second_ms), "{second_ms}");
    }

    /// The quick pause, like the others, is converted to the detector's
    /// hops: 150 ms is 5 hops of 32 ms.
    #[test]
    fn the_quick_pause_is_converted_to_the_detectors_hops() {
        let mut probs = vec![0.1; 3];
        probs.extend([0.9; 4]);
        probs.extend(vec![0.05; 30]);
        let audio = vec![0.0; 512 * probs.len()];
        let mut ep = Endpointing::with_detector(Scripted::new(probs), EndpointTiming::default());
        let mut out = Vec::new();
        ep.push(&audio[..8 * 512], &mut out);
        // Speech ended with hop 6, at 7 × 32 ms = 224 ms.
        ep.set_pause(Pause::Quick { heard_to_ms: 224 });
        ep.push(&audio[8 * 512..], &mut out);
        assert_eq!(
            out[1],
            EndpointEvent::Endpoint {
                decided_at: 12 * 512,
                speech_end: 7 * 512
            }
        );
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

//! Synthetic, seeded audio fixtures for endpointing benchmarks.
//!
//! These are **synthetic** signals, not recordings: voiced syllables are
//! harmonic series (−6 dB/octave source tilt) shaped by three formant
//! resonances taken from measured adult vowel formants, with a falling pitch
//! contour and syllable envelopes; consonants are shaped noise; the fan is
//! low-passed (brown-ish) noise and a cough is a band-limited aperiodic
//! burst. Speech is calibrated to a stated **active speech level** (RMS over
//! the active 10 ms hops, in the spirit of ITU-T P.56), so a scene's SNR is
//! what its parameters say. They exercise exactly the
//! properties the endpointer relies on (energy above an adaptive floor plus
//! periodicity) and are documented as such in BENCHMARKS.md. Real
//! microphone fixtures replace them when the audio pipeline lands.
//!
//! Each fixture also carries an *oracle* word timeline that stands in for a
//! streaming recognizer's partial transcripts (with a modeled lag).

use deskmage_brain::instant::{Grammar, KeyStyle, Tier0};
use deskmage_brain::voice::pause_for;
use deskmage_core::endpoint::{EndpointEvent, Vad};

use crate::rng::SplitMix64;

pub const SR: u32 = 16_000;

fn samples(ms: f64) -> usize {
    (ms * f64::from(SR) / 1000.0).round() as usize
}

fn amp(dbfs: f32) -> f32 {
    10f32.powf(dbfs / 20.0)
}

/// Background noise of a scene.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Noise {
    /// Quiet room tone.
    Room { dbfs: f32 },
    /// Steady laptop/desk fan.
    Fan { dbfs: f32 },
}

/// A complete scene: lead-in noise, an utterance, a tail.
#[derive(Clone, Debug)]
pub struct Fixture {
    pub samples: Vec<f32>,
    /// First and one-past-last sample of speech.
    pub speech_start: usize,
    pub speech_end: usize,
    /// `(sample at which the word ends, word)`.
    pub words: Vec<(usize, String)>,
    /// Sample index where a mid-sentence pause starts, if any.
    pub pause_start: Option<usize>,
}

impl Fixture {
    pub fn duration_ms(&self) -> f64 {
        self.samples.len() as f64 * 1000.0 / f64::from(SR)
    }

    /// Oracle partial transcript as a streaming recognizer would show it at
    /// `sample`, `lag_ms` behind the audio.
    pub fn partial_at(&self, sample: usize, lag_ms: f64) -> String {
        let lag = samples(lag_ms);
        let words: Vec<&str> = self
            .words
            .iter()
            .filter(|(end, _)| end + lag <= sample)
            .map(|(_, w)| w.as_str())
            .collect();
        words.join(" ")
    }

    /// What a recognizer that gives word timings shows at `sample`,
    /// `lag_ms` behind the audio, and where its last word ends (ms from the
    /// start of the fixture, the endpointer's clock).
    pub fn heard_at(&self, sample: usize, lag_ms: f64) -> (String, Option<u64>) {
        let lag = samples(lag_ms);
        let heard = self.words.iter().filter(|(end, _)| end + lag <= sample);
        let to = heard
            .clone()
            .next_back()
            .map(|(end, _)| *end as u64 * 1000 / u64::from(SR));
        let said = heard.map(|(_, w)| w.as_str()).collect::<Vec<_>>().join(" ");
        (said, to)
    }

    pub fn transcript(&self) -> String {
        self.words
            .iter()
            .map(|(_, w)| w.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

fn starts_unvoiced(w: &str) -> bool {
    matches!(
        w.chars().next(),
        Some('s' | 'f' | 't' | 'k' | 'p' | 'c' | 'h' | 'x')
    )
}

fn ends_unvoiced(w: &str) -> bool {
    matches!(
        w.chars().last(),
        Some('s' | 'f' | 't' | 'k' | 'p' | 'h' | 'x')
    )
}

fn syllables(w: &str) -> usize {
    let mut n = 0;
    let mut prev_vowel = false;
    for c in w.chars() {
        let v = "aeiouy".contains(c);
        if v && !prev_vowel {
            n += 1;
        }
        prev_vowel = v;
    }
    n.clamp(1, 4)
}

/// Shaped noise for a consonant.
fn fricative(out: &mut Vec<f32>, ms: f64, level: f32, rng: &mut SplitMix64) {
    let n = samples(ms);
    let mut lp = 0.0f32;
    for i in 0..n {
        let t = i as f32 / n as f32;
        let env = (t * 8.0).min(1.0) * ((1.0 - t) * 8.0).min(1.0);
        let w = rng.pm1();
        lp = 0.5 * lp + 0.5 * w;
        out.push(level * env * (w - lp));
    }
}

/// Typical adult vowel formants F1–F3 in Hz (Peterson & Barney, 1952).
const VOWEL_FORMANTS: [[f32; 3]; 6] = [
    [730.0, 1090.0, 2440.0], // /ɑ/ "father"
    [270.0, 2290.0, 3010.0], // /i/ "beet"
    [300.0, 870.0, 2240.0],  // /u/ "boot"
    [530.0, 1840.0, 2480.0], // /ɛ/ "bet"
    [570.0, 840.0, 2410.0],  // /ɔ/ "bought"
    [640.0, 1190.0, 2390.0], // /ʌ/ "but"
];

/// A voiced syllable: a harmonic source with a −6 dB/octave tilt (glottal
/// source plus lip radiation) shaped by three formant resonances, so —
/// like a real vowel — it carries energy up to ~3.5 kHz and not only in
/// its first few harmonics. Falling pitch glide, syllable envelope, unit
/// RMS before the envelope (`speech` calibrates the level).
fn vowel(out: &mut Vec<f32>, ms: f64, f0: f32, formants: [f32; 3], phase: &mut f32) {
    const BANDWIDTH_HZ: [f32; 3] = [80.0, 100.0, 140.0];
    const GAIN: [f32; 3] = [1.0, 1.0, 0.7];
    let n = samples(ms);
    let harmonics = ((3_800.0 / f0) as usize).clamp(1, 40);
    let mut amps: Vec<f32> = (1..=harmonics)
        .map(|h| {
            let f = f0 * h as f32;
            let resonance: f32 = (0..3)
                .map(|i| GAIN[i] / (1.0 + ((f - formants[i]) / BANDWIDTH_HZ[i]).powi(2)))
                .sum();
            (0.05 + resonance) / h as f32
        })
        .collect();
    let rms = (amps.iter().map(|a| a * a).sum::<f32>() / 2.0)
        .sqrt()
        .max(1e-9);
    amps.iter_mut().for_each(|a| *a /= rms);
    for i in 0..n {
        let t = i as f32 / n as f32;
        let env = (t * 6.0).min(1.0) * ((1.0 - t) * 5.0).min(1.0);
        let f = f0 * (1.05 - 0.1 * t);
        *phase = (*phase + std::f32::consts::TAU * f / SR as f32) % std::f32::consts::TAU;
        let p = *phase;
        let s: f32 = amps
            .iter()
            .enumerate()
            .map(|(k, a)| a * ((k + 1) as f32 * p).sin())
            .sum();
        out.push(env * s);
    }
}

/// Active speech level (dBFS): RMS over the 10 ms hops within 20 dB of the
/// loudest one, so pauses and fades do not dilute it.
pub fn active_level_dbfs(x: &[f32]) -> f32 {
    let hop = (SR / 100) as usize;
    let energies: Vec<f32> = x
        .chunks(hop)
        .map(|c| c.iter().map(|v| v * v).sum::<f32>() / c.len() as f32)
        .collect();
    let max = energies.iter().copied().fold(0.0f32, f32::max);
    let active: Vec<f32> = energies.into_iter().filter(|e| *e > max * 0.01).collect();
    if active.is_empty() {
        return f32::NEG_INFINITY;
    }
    10.0 * (active.iter().sum::<f32>() / active.len() as f32)
        .max(1e-20)
        .log10()
}

/// Synthesize words at an active speech level of `level_dbfs` (see
/// [`active_level_dbfs`]). `pause_after` = (word index, pause ms) inserts a
/// thinking pause after that word.
pub fn speech(
    words: &[&str],
    level_dbfs: f32,
    pause_after: Option<(usize, f64)>,
    rng: &mut SplitMix64,
) -> (Vec<f32>, Vec<(usize, String)>, Option<usize>) {
    let mut out = Vec::new();
    let mut timeline = Vec::new();
    let mut pause_start = None;
    let mut phase = 0.0f32;
    let base_f0 = rng.range_f64(105.0, 190.0) as f32;
    for (i, w) in words.iter().enumerate() {
        let w_l = w.to_lowercase();
        if starts_unvoiced(&w_l) {
            fricative(&mut out, rng.range_f64(40.0, 80.0), 0.5, rng);
        }
        for s in 0..syllables(&w_l) {
            if s > 0 {
                // Short intra-word transition.
                out.extend(std::iter::repeat_n(0.0, samples(rng.range_f64(15.0, 35.0))));
            }
            let f0 = base_f0 * (1.0 - 0.015 * i as f32);
            let formants = VOWEL_FORMANTS[rng.range_u64(0, VOWEL_FORMANTS.len() as u64) as usize];
            vowel(
                &mut out,
                rng.range_f64(110.0, 210.0),
                f0,
                formants,
                &mut phase,
            );
        }
        if ends_unvoiced(&w_l) {
            fricative(&mut out, rng.range_f64(50.0, 100.0), 0.45, rng);
        }
        timeline.push((out.len(), (*w).to_string()));
        if i + 1 < words.len() {
            match pause_after {
                Some((k, ms)) if k == i => {
                    pause_start = Some(out.len());
                    out.extend(std::iter::repeat_n(0.0, samples(ms)));
                }
                _ => out.extend(std::iter::repeat_n(0.0, samples(rng.range_f64(40.0, 90.0)))),
            }
        }
    }
    let gain = amp(level_dbfs - active_level_dbfs(&out));
    out.iter_mut().for_each(|x| *x *= gain);
    (out, timeline, pause_start)
}

/// Steady fan: low-passed noise normalized to `dbfs` RMS.
pub fn fan(n: usize, dbfs: f32, rng: &mut SplitMix64) -> Vec<f32> {
    let mut y = 0.0f32;
    let mut v: Vec<f32> = (0..n)
        .map(|_| {
            y = 0.98 * y + 0.02 * rng.pm1();
            y
        })
        .collect();
    normalize(&mut v, dbfs);
    v
}

/// Quiet room tone: white noise at `dbfs` RMS.
pub fn room(n: usize, dbfs: f32, rng: &mut SplitMix64) -> Vec<f32> {
    let mut v: Vec<f32> = (0..n).map(|_| rng.pm1()).collect();
    normalize(&mut v, dbfs);
    v
}

fn normalize(v: &mut [f32], dbfs: f32) {
    if v.is_empty() {
        return;
    }
    let rms = (v.iter().map(|x| x * x).sum::<f32>() / v.len() as f32)
        .sqrt()
        .max(1e-9);
    let g = amp(dbfs) / rms;
    v.iter_mut().for_each(|x| *x *= g);
}

/// A cough: fast attack, exponential decay, aperiodic and band-limited.
pub fn cough(ms: f64, peak_dbfs: f32, rng: &mut SplitMix64) -> Vec<f32> {
    let n = samples(ms);
    let a = amp(peak_dbfs) * 1.7;
    let mut lp = 0.0f32;
    (0..n)
        .map(|i| {
            let t = i as f32 / n as f32;
            let env = (t * 20.0).min(1.0) * (-4.0 * t).exp();
            let w = rng.pm1();
            lp = 0.6 * lp + 0.4 * w;
            a * env * (w - lp)
        })
        .collect()
}

/// Build a scene.
pub fn scene(
    words: &[&str],
    noise: Noise,
    pause_after: Option<(usize, f64)>,
    cough_after_ms: Option<(f64, f64)>,
    seed: u64,
) -> Fixture {
    let mut rng = SplitMix64::new(seed);
    let lead = samples(1_600.0 + rng.range_f64(0.0, 200.0));
    let (sp, words_tl, pause) = speech(
        words,
        -24.0 + rng.range_f64(-2.0, 2.0) as f32,
        pause_after,
        &mut rng,
    );
    let tail = samples(2_500.0);
    let total = lead + sp.len() + tail;
    let mut out = match noise {
        Noise::Room { dbfs } => room(total, dbfs, &mut rng),
        Noise::Fan { dbfs } => fan(total, dbfs, &mut rng),
    };
    for (i, s) in sp.iter().enumerate() {
        out[lead + i] += s;
    }
    let speech_end = lead + sp.len();
    if let Some((gap, ms)) = cough_after_ms {
        let c = cough(ms, -14.0, &mut rng);
        let at = speech_end + samples(gap);
        for (i, s) in c.iter().enumerate() {
            if let Some(o) = out.get_mut(at + i) {
                *o += s;
            }
        }
    }
    Fixture {
        samples: out,
        speech_start: lead,
        speech_end,
        words: words_tl.into_iter().map(|(e, w)| (lead + e, w)).collect(),
        pause_start: pause.map(|p| lead + p),
    }
}

/// What the endpointer learns from the streaming transcript.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transcript {
    /// Nothing: the acoustic endpoint alone.
    None,
    /// The words, lagging the audio, as the live speech-to-speech APIs give
    /// them.
    Words,
    /// The words and their timings, as on-device recognizers give them.
    Timed,
}

/// Result of streaming a fixture through a VAD.
#[derive(Clone, Debug, PartialEq)]
pub struct EndpointRun {
    /// Sample at which the (first) endpoint was decided.
    pub decided_at: Option<usize>,
    /// Endpoint fired before the speaker had finished.
    pub premature: bool,
    /// Endpoint latency after the true end of speech (ms), excluding
    /// processing time.
    pub latency_ms: Option<f64>,
    /// Transcript at the endpoint (what a planner would receive).
    pub transcript_at_endpoint: String,
    /// Mean / max wall-clock processing time per 10 ms hop (µs).
    pub cpu_mean_us: f64,
    pub cpu_max_us: f64,
}

/// Feed a fixture hop by hop, as a microphone would deliver it. With a
/// `transcript`, the oracle partial transcript (lagging the audio by
/// `asr_lag_ms`) sets the endpointer's pause by the voice session's rule
/// ([`deskmage_brain::voice::pause_for`]): a hold while it looks
/// unfinished or is the start of a command, and, when it is timed, a quick
/// pause after a command no more words can change.
pub fn run_vad(
    vad: &mut dyn Vad,
    fx: &Fixture,
    transcript: Transcript,
    asr_lag_ms: f64,
) -> EndpointRun {
    let hop = (SR / 100) as usize;
    let mut events = Vec::new();
    let mut cpu = Vec::new();
    let mut decided = None;
    let tier0 = (transcript != Transcript::None).then(|| Tier0::new(Grammar::new(KeyStyle::Mac)));
    for (k, chunk) in fx.samples.chunks(hop).enumerate() {
        let pos = k * hop;
        if let Some(t) = &tier0 {
            let (said, heard_to_ms) = fx.heard_at(pos, asr_lag_ms);
            let timed = heard_to_ms.filter(|_| transcript == Transcript::Timed);
            vad.set_pause(pause_for(t, &said, timed));
        }
        let t = std::time::Instant::now();
        vad.push(chunk, &mut events);
        cpu.push(t.elapsed().as_secs_f64() * 1e6);
        if decided.is_none()
            && let Some(EndpointEvent::Endpoint { decided_at, .. }) = events
                .iter()
                .find(|e| matches!(e, EndpointEvent::Endpoint { .. }))
        {
            decided = Some(*decided_at as usize);
        }
    }
    let premature = decided.is_some_and(|d| d < fx.speech_end);
    let latency_ms = decided.map(|d| (d as f64 - fx.speech_end as f64) * 1000.0 / f64::from(SR));
    let transcript_at_endpoint = decided.map(|d| fx.partial_at(d, 0.0)).unwrap_or_default();
    let cpu_mean_us = cpu.iter().sum::<f64>() / cpu.len().max(1) as f64;
    let cpu_max_us = cpu.iter().copied().fold(0.0, f64::max);
    EndpointRun {
        decided_at: decided,
        premature,
        latency_ms,
        transcript_at_endpoint,
        cpu_mean_us,
        cpu_max_us,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deskmage_core::endpoint::{Endpointer, EndpointerConfig, NaiveEnergyVad};

    const WORDS: &[&str] = &["click", "new", "note"];

    #[test]
    fn fixtures_are_deterministic() {
        let a = scene(WORDS, Noise::Fan { dbfs: -38.0 }, None, None, 9);
        let b = scene(WORDS, Noise::Fan { dbfs: -38.0 }, None, None, 9);
        assert_eq!(a.samples, b.samples);
        assert_eq!(a.speech_end, b.speech_end);
        assert_eq!(a.transcript(), "click new note");
    }

    #[test]
    fn partial_transcripts_lag_the_audio() {
        let fx = scene(WORDS, Noise::Room { dbfs: -65.0 }, None, None, 1);
        let end_first = fx.words[0].0;
        assert_eq!(fx.partial_at(end_first, 0.0), "click");
        assert_eq!(fx.partial_at(end_first, 150.0), "");
        assert_eq!(fx.partial_at(fx.samples.len(), 150.0), "click new note");
    }

    /// With word timings, "new tab" (no more words can change it) ends on
    /// the quick pause; "search" (a whole command that "for trip ideas"
    /// goes on from) is never cut, timed or not.
    #[test]
    fn word_timings_end_a_final_command_sooner_and_cut_nothing_else() {
        let quiet = Noise::Room { dbfs: -65.0 };
        let ep = || Endpointer::new(EndpointerConfig::default());
        let mut gains = Vec::new();
        for seed in 0..20 {
            let fx = scene(&["new", "tab"], quiet, None, None, seed);
            let words = run_vad(&mut ep(), &fx, Transcript::Words, 150.0);
            let timed = run_vad(&mut ep(), &fx, Transcript::Timed, 150.0);
            assert!(!words.premature && !timed.premature, "seed {seed}");
            assert_eq!(timed.transcript_at_endpoint, "new tab");
            let (w, t) = (words.latency_ms.unwrap(), timed.latency_ms.unwrap());
            // The transcript lags 150 ms: the quick pause can end the turn
            // no sooner than that.
            assert!((150.0..=180.0).contains(&t), "seed {seed}: {t} ms");
            assert!((290.0..=320.0).contains(&w), "seed {seed}: {w} ms");
            gains.push(w - t);
        }
        assert!(gains.iter().all(|g| *g >= 120.0), "{gains:?}");
        for seed in 0..20 {
            let words = ["search", "for", "trip", "ideas"];
            let fx = scene(&words, quiet, Some((1, 600.0)), None, seed);
            let timed = run_vad(&mut ep(), &fx, Transcript::Timed, 150.0);
            assert!(!timed.premature, "seed {seed}: {timed:?}");
            assert_eq!(timed.transcript_at_endpoint, "search for trip ideas");
        }
    }

    #[test]
    fn ours_vs_naive_on_every_noise() {
        for seed in 0..5 {
            for noise in [Noise::Room { dbfs: -65.0 }, Noise::Fan { dbfs: -38.0 }] {
                let fx = scene(WORDS, noise, None, None, seed);
                let r = run_vad(
                    &mut Endpointer::new(EndpointerConfig::default()),
                    &fx,
                    Transcript::Words,
                    150.0,
                );
                let ms = r
                    .latency_ms
                    .unwrap_or_else(|| panic!("no endpoint for {noise:?} seed {seed}"));
                assert!(!r.premature, "{noise:?} seed {seed}");
                assert!(
                    (0.0..=400.0).contains(&ms),
                    "{noise:?} seed {seed}: {ms} ms"
                );
                assert_eq!(r.transcript_at_endpoint, "click new note");
            }
            let fx = scene(WORDS, Noise::Fan { dbfs: -38.0 }, None, None, seed);
            let naive = run_vad(
                &mut NaiveEnergyVad::new(SR, -40.0, 300),
                &fx,
                Transcript::None,
                150.0,
            );
            assert!(
                naive.decided_at.is_none(),
                "naive VAD should hang under fan noise"
            );
        }
    }

    /// "search" is a whole command (it opens the find bar), and also how
    /// "search for … trip ideas" begins: the turn must not end in the
    /// gap after it. "scroll" is the start of a command, so a thinking
    /// pause after it is bridged.
    #[test]
    fn neither_a_command_inside_a_sentence_nor_the_start_of_one_ends_a_turn() {
        for seed in 0..20 {
            for (words, pause_after, said) in [
                (
                    &["search", "for", "trip", "ideas"][..],
                    (1, 600.0),
                    "search for trip ideas",
                ),
                (&["scroll", "down"][..], (0, 500.0), "scroll down"),
            ] {
                let fx = scene(
                    words,
                    Noise::Room { dbfs: -65.0 },
                    Some(pause_after),
                    None,
                    seed,
                );
                let r = run_vad(
                    &mut Endpointer::new(EndpointerConfig::default()),
                    &fx,
                    Transcript::Words,
                    150.0,
                );
                assert!(!r.premature, "{said:?} seed {seed}");
                assert_eq!(r.transcript_at_endpoint, said, "seed {seed}");
            }
        }
    }

    #[test]
    fn speech_is_calibrated_to_its_active_level() {
        let mut rng = SplitMix64::new(11);
        for level in [-30.0f32, -24.0, -18.0] {
            let (sp, _, _) = speech(
                &["search", "for", "trip", "ideas"],
                level,
                Some((1, 400.0)),
                &mut rng,
            );
            assert!((active_level_dbfs(&sp) - level).abs() < 0.05, "{level}");
        }
        assert_eq!(active_level_dbfs(&[0.0; 320]), f32::NEG_INFINITY);
    }

    /// Noise margin: at 8 dB nominal SNR and above (fan up to -32 dBFS
    /// against speech at a -24 ± 2 dBFS active level, so >= 6 dB actual)
    /// every run endpoints within 400 ms of the true end of speech and never
    /// cuts the speaker off — 0 of 940 such runs did in a 1 500-run sweep.
    /// Lower SNRs do produce cut-offs; the bench publishes them
    /// (`endpoint_sweep`) rather than this test hiding them.
    #[test]
    fn endpoints_reliably_at_8_db_snr_and_above() {
        for fan in [-38.0f32, -35.0, -32.0] {
            for seed in 100..110 {
                let fx = scene(WORDS, Noise::Fan { dbfs: fan }, None, None, seed);
                let r = run_vad(
                    &mut Endpointer::new(EndpointerConfig::default()),
                    &fx,
                    Transcript::Words,
                    150.0,
                );
                let ms = r
                    .latency_ms
                    .unwrap_or_else(|| panic!("no endpoint, fan {fan} seed {seed}"));
                assert!(
                    !r.premature && (0.0..=400.0).contains(&ms),
                    "fan {fan} seed {seed}: {ms} ms"
                );
                assert_eq!(r.transcript_at_endpoint, "click new note");
            }
        }
    }
}

//! The microphone path. It runs on the audio backend's capture thread
//! (an ordinary thread, never the device's real-time one).
//!
//! Everything the microphone hears goes to the model in 20 ms chunks.
//! The same samples feed the endpointer. When it decides the user started
//! speaking, the agent's speech is flushed right there, on this thread,
//! before the session task hears of it: a barge-in costs one atomic store
//! plus the next device buffer, however busy the async runtime is.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use opendive_core::audio::{Flush, Playback};
use opendive_core::endpoint::{EndpointEvent, Pause, Vad};
use opendive_core::platform::{AudioSink, PlatformAudio};
use tokio::sync::mpsc;

use crate::live::{ClientMsg, LiveSender};

/// Microphone samples per message to the model: 20 ms at 16 kHz.
const CHUNK: usize = crate::live::INPUT_RATE as usize / 50;

/// What the capture thread (or the Esc tap) tells the session task. Times
/// are on the audio clock ([`PlatformAudio::clock_ns`]).
#[derive(Debug)]
pub(super) enum Signal {
    /// The user started speaking. The agent's speech was flushed already.
    SpeechStart {
        /// When the speech began (within a hop).
        onset_ns: u64,
        /// When the endpointer decided it was speech.
        at_ns: u64,
        flush: Flush,
    },
    /// The user stopped speaking.
    Endpoint { at_ns: u64, speech_end_ns: u64 },
    /// A single Esc. The agent's speech was flushed already.
    Hush { flush: Flush },
}

/// Silences the agent at once (a single Esc): safe to call from any
/// thread, including an event tap's, and never blocks.
#[derive(Clone)]
pub struct Hush {
    pub(super) playback: Playback,
    pub(super) audio: Arc<dyn PlatformAudio>,
    pub(super) signals: mpsc::UnboundedSender<Signal>,
}

impl Hush {
    pub fn hush(&self) {
        let flush = self.playback.flush(self.audio.clock_ns());
        let _ = self.signals.send(Signal::Hush { flush });
    }
}

impl std::fmt::Debug for Hush {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hush").finish_non_exhaustive()
    }
}

/// A [`Pause`] the session sets and the capture thread applies, in one
/// word: the kind in the low two bits, and a quick pause's `heard_to_ms`
/// above them.
#[derive(Clone, Debug, Default)]
pub(super) struct SharedPause(Arc<AtomicU64>);

impl SharedPause {
    pub fn set(&self, pause: Pause) {
        let code = match pause {
            Pause::Normal => 0,
            Pause::Hold => 1,
            Pause::Quick { heard_to_ms } => 2 | (heard_to_ms.min(u64::MAX >> 2) << 2),
        };
        self.0.store(code, Ordering::Relaxed);
    }

    pub fn get(&self) -> Pause {
        let code = self.0.load(Ordering::Relaxed);
        match code & 3 {
            1 => Pause::Hold,
            2 => Pause::Quick {
                heard_to_ms: code >> 2,
            },
            _ => Pause::Normal,
        }
    }
}

pub(super) struct Mic {
    pub vad: Box<dyn Vad + Send>,
    pub live: LiveSender,
    pub playback: Playback,
    pub audio: Arc<dyn PlatformAudio>,
    pub signals: mpsc::UnboundedSender<Signal>,
    /// How long a pause ends the utterance, from the transcript so far.
    pub pause: SharedPause,
    /// Chunks the model's session could not take (it was backed up).
    pub dropped: Arc<AtomicU64>,
    pub rate: u32,
}

impl Mic {
    pub fn into_sink(self) -> AudioSink {
        let mut m = self;
        let mut pcm: Vec<i16> = Vec::with_capacity(CHUNK * 2);
        let mut events: Vec<EndpointEvent> = Vec::new();
        let mut seen: u64 = 0;
        Box::new(move |samples: &[f32]| {
            let now = m.audio.clock_ns();
            pcm.extend(
                samples
                    .iter()
                    .map(|&s| (s.clamp(-1.0, 1.0) * 32767.0).round() as i16),
            );
            while pcm.len() >= CHUNK {
                let chunk: Vec<i16> = pcm.drain(..CHUNK).collect();
                if !m.live.try_send(ClientMsg::Audio(chunk)) {
                    m.dropped.fetch_add(1, Ordering::Relaxed);
                }
            }
            m.vad.set_pause(m.pause.get());
            m.vad.push(samples, &mut events);
            seen += samples.len() as u64;
            // A sample index's time: this chunk ends now.
            let rate = u64::from(m.rate.max(1));
            let at = |sample: u64| {
                now.saturating_sub(seen.saturating_sub(sample) * 1_000_000_000 / rate)
            };
            for e in events.drain(..) {
                let signal = match e {
                    EndpointEvent::SpeechStart { sample } => Signal::SpeechStart {
                        onset_ns: at(sample),
                        at_ns: now,
                        flush: m.playback.flush(now),
                    },
                    EndpointEvent::Endpoint {
                        decided_at,
                        speech_end,
                    } => Signal::Endpoint {
                        at_ns: at(decided_at),
                        speech_end_ns: at(speech_end),
                    },
                };
                let _ = m.signals.send(signal);
            }
        })
    }
}

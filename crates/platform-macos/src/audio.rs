//! [`PlatformAudio`] over AVAudioEngine and Apple's voice processing
//! (`swift/Audio.swift`).
//!
//! The device's real-time callbacks only move samples. Capture pushes the
//! microphone's channel 0 (the echo-cancelled one) into a lock-free ring;
//! a capture thread resamples it to [`AudioConfig::sample_rate`] and feeds
//! the sink. Playback renders straight from the caller's
//! [`PlaybackReader`], so a flush (barge-in, Esc) takes effect at the very
//! next render callback, and the reader learns when each buffer leaves the
//! speaker (render timestamp plus the device's output latency).
//!
//! Nothing here prompts: capture is refused until the microphone is
//! granted ([`MacAudio::request_microphone`] asks).

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use deskmage_core::audio::{self, CaptureReader, PlaybackReader, Resampler};
use deskmage_core::platform::{
    AudioConfig, AudioSink, AudioStream, AudioStreamInfo, MicAccess, PlatformAudio, PlatformError,
    PlatformResult, StreamHandle,
};

use crate::ffi;

/// Samples the capture ring holds: about 1.4 s at 48 kHz.
const CAPTURE_RING: usize = 1 << 16;

/// The macOS audio backend. Stateless: each stream owns its engine.
#[derive(Clone, Copy, Debug, Default)]
pub struct MacAudio;

impl MacAudio {
    pub fn new() -> Self {
        Self
    }

    /// Whether macOS lets deskmage recognize speech, which hold-to-talk
    /// needs besides the microphone. `None`: it does not on this macOS (26
    /// and later). Never prompts.
    pub fn speech_access(&self) -> Option<MicAccess> {
        match ffi::speech_status() {
            0 => Some(MicAccess::NotDetermined),
            3 => Some(MicAccess::Granted),
            4 => None,
            _ => Some(MicAccess::Denied),
        }
    }

    /// Ask for the microphone, waiting at most `timeout` for the user.
    /// macOS prompts only while the permission is undetermined; otherwise
    /// this returns at once. Never call it on the main thread.
    pub fn request_microphone(&self, timeout: Duration) -> MicAccess {
        let ms = i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX);
        mic_access(ffi::audio_request_mic(ms))
    }
}

fn mic_access(code: i32) -> MicAccess {
    match code {
        0 => MicAccess::NotDetermined,
        1 => MicAccess::Restricted,
        2 => MicAccess::Denied,
        3 => MicAccess::Granted,
        _ => MicAccess::Unknown,
    }
}

fn bridge_error(code: &str, message: String) -> PlatformError {
    match code {
        "permission" => PlatformError::PermissionDenied(message),
        "unsupported" => PlatformError::Unsupported(message),
        _ => PlatformError::Backend(message),
    }
}

/// Resample capture to the sink's rate, off the real-time thread. Exits
/// once the ring is closed (the stream stopped) and drained.
fn spawn_capture_thread(
    mut reader: CaptureReader,
    device_rate: Arc<AtomicU32>,
    out_rate: u32,
    mut sink: AudioSink,
) -> PlatformResult<JoinHandle<()>> {
    std::thread::Builder::new()
        .name("deskmage-audio-in".into())
        .spawn(move || {
            let mut buf = vec![0f32; 4096];
            let mut out = Vec::with_capacity(4096);
            let mut resampler: Option<Resampler> = None;
            loop {
                let n = reader.read_blocking(&mut buf);
                if n == 0 {
                    return;
                }
                let hz = device_rate.load(Ordering::Acquire);
                if hz == 0 {
                    continue;
                }
                // A device change (headphones) can change the rate.
                if resampler.as_ref().is_none_or(|r| r.in_rate() != hz) {
                    resampler = Some(Resampler::new(hz, out_rate));
                }
                out.clear();
                if let Some(r) = resampler.as_mut() {
                    r.process(&buf[..n], &mut out);
                }
                if !out.is_empty() {
                    sink(&out);
                }
            }
        })
        .map_err(|e| PlatformError::Backend(format!("could not start the capture thread: {e}")))
}

impl PlatformAudio for MacAudio {
    fn start_duplex(
        &self,
        cfg: AudioConfig,
        capture: Option<AudioSink>,
        playback: Option<PlaybackReader>,
    ) -> PlatformResult<AudioStream> {
        if capture.is_none() && playback.is_none() {
            return Err(PlatformError::Backend(
                "an audio stream needs capture, playback or both".into(),
            ));
        }
        if cfg.sample_rate == 0 {
            return Err(PlatformError::Backend("capture rate 0".into()));
        }
        let mut flags = 0;
        let mut consumer = None;
        let mut input: Option<ffi::AudioInput> = None;
        if let Some(sink) = capture {
            flags |= ffi::AUDIO_CAPTURE;
            if cfg.voice_processing {
                flags |= ffi::AUDIO_VOICE_PROCESSING;
            }
            let (mut writer, reader) = audio::capture(0, CAPTURE_RING);
            let rate = Arc::new(AtomicU32::new(0));
            consumer = Some(spawn_capture_thread(
                reader,
                rate.clone(),
                cfg.sample_rate,
                sink,
            )?);
            input = Some(Box::new(move |samples: &[f32], hz: f64, at_ns: u64| {
                rate.store(hz.round() as u32, Ordering::Release);
                let span = (samples.len() as f64 * 1e9 / hz.max(1.0)) as u64;
                writer.push(samples, at_ns + span);
            }));
        }
        let mut play_rate = 0u32;
        let output = playback.map(|mut reader| {
            flags |= ffi::AUDIO_PLAY;
            play_rate = reader.rate();
            Box::new(move |out: &mut [f32], at_ns: u64| reader.render(out, at_ns))
                as ffi::AudioOutput
        });
        if cfg.duck_others {
            flags |= ffi::AUDIO_DUCK_OTHERS;
        }
        let started = ffi::audio_start(
            flags,
            f64::from(play_rate),
            cfg.io_buffer_frames,
            ffi::AudioCallbacks { input, output },
        );
        let (stream, info) = match started {
            Ok(s) => s,
            Err((code, message)) => {
                // The callbacks are gone, so the capture ring is closed and
                // its thread is on its way out.
                if let Some(t) = consumer {
                    let _ = t.join();
                }
                return Err(bridge_error(&code, message));
            }
        };
        let info = AudioStreamInfo {
            input_rate: info.input_rate.round() as u32,
            input_channels: info.input_channels,
            output_rate: info.output_rate.round() as u32,
            voice_processing: info.voice_processing,
            output_latency_ns: info.output_latency_ns,
        };
        let handle = StreamHandle::new(move || {
            // Stops the engine and frees the callbacks, which closes the
            // capture ring: the thread drains it and exits.
            drop(stream);
            if let Some(t) = consumer
                && t.thread().id() != std::thread::current().id()
            {
                let _ = t.join();
            }
        });
        Ok(AudioStream { info, handle })
    }

    fn clock_ns(&self) -> u64 {
        ffi::audio_now_ns()
    }

    fn microphone_access(&self) -> MicAccess {
        mic_access(ffi::audio_mic_status())
    }

    fn output_muted(&self) -> PlatformResult<bool> {
        match ffi::audio_output_muted() {
            1 => Ok(true),
            0 => Ok(false),
            _ => Err(PlatformError::unsupported(
                "the default output has no mute control",
            )),
        }
    }

    fn set_output_muted(&self, muted: bool) -> PlatformResult<bool> {
        match ffi::audio_set_output_muted(muted) {
            1 => Ok(true),
            0 => Ok(false),
            -1 => Err(PlatformError::unsupported(
                "the default output has no mute control",
            )),
            -2 => Err(PlatformError::unsupported(
                "the default output's mute cannot be changed",
            )),
            _ => Err(PlatformError::Backend(
                "CoreAudio refused to change the mute".into(),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::ffi::speech_words;

    /// One result per line; "|" marks those that ended an utterance.
    #[test]
    fn hold_to_talk_keeps_what_was_said_before_a_pause() {
        for (results, words) in [
            ("", ""),
            ("open\nopen male\nopen mail", "open mail"),
            // A pause: the recognizer starts its text over.
            (
                "add milk\nadd milk and eggs\n|add milk and eggs\nto\nto my groceries",
                "add milk and eggs to my groceries",
            ),
            // The same without a word about the pause.
            (
                "text Anna that\ntext Anna that I'm late\nand\nand call Ben",
                "text Anna that I'm late and call Ben",
            ),
            // The last result has all of it again, or just the end.
            (
                "|open notes\nthen\n|then type hello\nopen notes then type hello",
                "open notes then type hello",
            ),
            (
                "|open notes\nthen\n|then type hello\n|then type hello",
                "open notes then type hello",
            ),
            // It thinks again about what it has heard.
            (
                "wreck a nice\nwreck a nice beach\nrecognize speech",
                "recognize speech",
            ),
            ("all right\nalright", "alright"),
            (
                "|set a timer\nset a timer for five minutes",
                "set a timer for five minutes",
            ),
            ("stop\n\n", "stop"),
        ] {
            assert_eq!(speech_words(results, false), words, "{results:?}");
        }
    }

    /// One result per line: when it was, then its words and when they were.
    #[test]
    fn hold_to_talk_keeps_words_that_macos_does_not_say_again() {
        for (results, words) in [
            ("", ""),
            (
                "0 1|0 .4 Open|.4 1  gate\n0 2|0 .4 Open|.4 2  github.com",
                "Open github.com",
            ),
            // What is final comes once, and the next result goes on there.
            (
                "0 .3|0 .3 Add\n.3 .9|.3 .9 Anna\n.9 2|.9 1.2 Silva|1.2 2  to my contacts",
                "Add Anna Silva to my contacts",
            ),
            // One that begins in the middle of what was said before.
            (
                "0 1.6|0 .3 At|.3 .7  Anna|.7 1.2  silver|1.2 1.6  to\n\
                 .7 2|.7 1.1 Silva|1.1 1.5  to|1.5 2  my\n0 .3|0 .3 Add",
                "Add Anna Silva to my",
            ),
            // It thinks again, and there was no word.
            ("0 1|0 .5 Yes|.5 1  uh\n.5 1", "Yes"),
            // The first results begin with the recording, and the exact one
            // where the voice does: here after a second and a half.
            (
                "0 2.2|0 2.2 Yes\n1.7 3.1|1.7 2.1 Yes\n1.7 3.1|1.7 2.1  Yes",
                "Yes",
            ),
            (
                "0 1.9|0 1.9 Scroll\n0 2.4|0 2.4 Scroll down\n\
                 1.5 3|1.5 1.9 Scroll|1.9 2.3  down",
                "Scroll down",
            ),
            // All of it again at the end.
            (
                "0 1|0 1 open\n1 2|1 2 notes\n0 2|0 1 Open|1 2  Notes",
                "Open Notes",
            ),
        ] {
            assert_eq!(speech_words(results, true), words, "{results:?}");
        }
    }
}

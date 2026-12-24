//! The macOS audio backend on the real devices.
//!
//! What runs in every `cargo test` plays only silence and never changes the
//! user's mute. Tests that open the microphone (its indicator turns on, and
//! voice processing ducks other apps a little) are `#[ignore]`d; run them
//! with `cargo test -p deskmage-platform-macos --test audio -- --ignored`.
//!
//! "Reaches the speaker" below is CoreAudio's schedule: the render
//! callback's presentation time plus the device's output latency. An
//! acoustic loopback would need sound, so it is not done here.

#![cfg(target_os = "macos")]

use std::time::Duration;

use deskmage_core::audio::{MODEL_OUTPUT_RATE, measure_flushes, playback};
use deskmage_core::platform::{AudioConfig, AudioSink, MicAccess, PlatformAudio, PlatformError};
use deskmage_platform_macos::audio::MacAudio;
use deskmage_platform_macos::fixture::skip_desktop_test;
use tokio::time::timeout;

fn summary(ns: &[u64]) -> String {
    let mut v: Vec<f64> = ns.iter().map(|&n| n as f64 / 1e6).collect();
    v.sort_by(f64::total_cmp);
    let q = |p: f64| v[((v.len() - 1) as f64 * p).round() as usize];
    format!(
        "min {:.1} ms, p50 {:.1} ms, p95 {:.1} ms, max {:.1} ms over {}",
        v[0],
        q(0.5),
        q(0.95),
        v[v.len() - 1],
        v.len()
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flush_silences_the_speaker_within_30_ms() {
    if skip_desktop_test() {
        return;
    }
    let audio = MacAudio::new();
    let (mut w, r, ctl) = playback(MODEL_OUTPUT_RATE, 4096);
    let stream = audio
        .start_duplex(AudioConfig::default(), None, Some(r))
        .expect("an output stream");
    assert!(stream.info.output_rate >= 8_000, "{:?}", stream.info);
    assert_eq!(stream.info.input_rate, 0, "no microphone was asked for");
    assert!(!stream.info.voice_processing);
    let ns = measure_flushes(&|| audio.clock_ns(), &mut w, &ctl, 24)
        .await
        .unwrap();
    eprintln!("flush to silence at the speaker: {}", summary(&ns));
    assert!(ns.iter().all(|&n| n > 0 && n < 30_000_000), "{ns:?}");
    // Everything rendered was the silence queued.
    let st = ctl.stats();
    assert_eq!(st.flushes, 24);
    assert!(st.played > 0 && st.skipped > 0, "{st:?}");
    // Stopping drops the device side: a writer waiting for room is
    // released instead of hanging.
    drop(stream);
    assert!(!w.wait_space(w.capacity()).await);
}

#[test]
fn output_mute_is_read_and_set_idempotently() {
    if skip_desktop_test() {
        return;
    }
    let audio = MacAudio::new();
    match audio.output_muted() {
        Ok(muted) => {
            // Asking for the state it is in already writes nothing: the
            // user's mute is never changed by a test.
            assert_eq!(audio.set_output_muted(muted), Ok(false));
            assert_eq!(audio.output_muted(), Ok(muted));
        }
        // An output without a mute control (some HDMI and AirPlay ones).
        Err(PlatformError::Unsupported(m)) => eprintln!("skipped: {m}"),
        Err(e) => panic!("{e}"),
    }
}

#[test]
fn the_microphone_permission_is_read_without_prompting() {
    assert_ne!(MacAudio::new().microphone_access(), MicAccess::Unknown);
}

#[test]
fn a_stream_needs_something_to_do() {
    let err = MacAudio::new()
        .start_duplex(AudioConfig::default(), None, None)
        .expect_err("nothing to capture or play");
    assert!(matches!(err, PlatformError::Backend(_)), "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "opens the microphone: its indicator turns on and voice processing ducks other audio"]
async fn voice_processing_captures_at_16_khz_and_flushes_within_30_ms() {
    let audio = MacAudio::new();
    assert_eq!(
        audio.microphone_access(),
        MicAccess::Granted,
        "grant this terminal the microphone first"
    );
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(usize, f32)>();
    let sink: AudioSink = Box::new(move |s: &[f32]| {
        let peak = s.iter().fold(0f32, |m, v| m.max(v.abs()));
        let _ = tx.send((s.len(), peak));
    });
    let (mut w, r, ctl) = playback(MODEL_OUTPUT_RATE, 4096);
    let stream = audio
        .start_duplex(AudioConfig::default(), Some(sink), Some(r))
        .expect("a voice stream");
    eprintln!("{:?}", stream.info);
    assert!(stream.info.voice_processing, "{:?}", stream.info);
    assert!(stream.info.input_rate >= 16_000, "{:?}", stream.info);

    // One second of microphone at 16 kHz arrives in about one second.
    let (first, _) = timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("capture starts")
        .expect("the sink is alive");
    let t0 = audio.clock_ns();
    let (mut got, mut peak) = (0usize, 0f32);
    while got < 16_000 {
        let (n, p) = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("capture continues")
            .expect("the sink is alive");
        got += n;
        peak = peak.max(p);
    }
    let rate = got as f64 / ((audio.clock_ns() - t0) as f64 / 1e9);
    eprintln!("capture: first chunk {first} samples, {rate:.0} samples/s, peak {peak:.3}");
    assert!((14_000.0..18_500.0).contains(&rate), "{rate}");

    let ns = measure_flushes(&|| audio.clock_ns(), &mut w, &ctl, 16)
        .await
        .unwrap();
    eprintln!(
        "flush to silence at the speaker (voice processing on): {}",
        summary(&ns)
    );
    assert!(ns.iter().all(|&n| n > 0 && n < 30_000_000), "{ns:?}");

    // Once stopped, the capture thread drains and drops the sink.
    drop(stream);
    loop {
        match timeout(Duration::from_secs(2), rx.recv()).await {
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(_) => panic!("the sink outlived its stream"),
        }
    }
}

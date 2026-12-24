//! Opt-in probes against the real live services. They are ignored by
//! default, and spend a few cents of tokens each:
//!
//! ```sh
//! GEMINI_API_KEY=… OPENAI_API_KEY=… \
//!   cargo test -p deskmage-brain --test live_probe -- --ignored --nocapture
//! ```
//!
//! A probe without its key reports that it was skipped. Keys come from
//! the environment only, and never appear in output.

use std::time::{Duration, Instant};

use deskmage_brain::live::gemini::{GeminiConfig, GeminiLive};
use deskmage_brain::live::openai::{OpenAiConfig, OpenAiRealtime};
use deskmage_brain::live::{ClientMsg, LiveBackend, LiveEvent, LiveSetup};
use deskmage_core::secret::{Provider, find_key, process_env};

const TURN: Duration = Duration::from_secs(30);

/// Ask for a short spoken answer to a typed question; report the time to
/// set up and to the first audio.
async fn probe(backend: &dyn LiveBackend) {
    let setup = LiveSetup {
        instructions: "Answer in one short sentence.".into(),
        ..Default::default()
    };
    let t = Instant::now();
    let mut s = backend.connect(&setup).await.expect("the session starts");
    let setup_took = t.elapsed();
    assert_eq!(s.events.recv().await, Some(LiveEvent::Ready));
    s.tx.send(ClientMsg::Text("Say hello to the tester.".into()))
        .await
        .unwrap();
    let asked = Instant::now();
    let (mut first_audio, mut samples, mut said) = (None, 0usize, String::new());
    loop {
        match tokio::time::timeout(TURN, s.events.recv()).await {
            Ok(Some(LiveEvent::Audio { pcm, .. })) => {
                first_audio.get_or_insert_with(|| asked.elapsed());
                samples += pcm.len();
            }
            Ok(Some(LiveEvent::OutputTranscript { text, .. })) => said.push_str(&text),
            Ok(Some(LiveEvent::TurnComplete)) => break,
            Ok(Some(LiveEvent::Closed { code, reason })) => panic!("closed ({code:?}): {reason}"),
            Ok(Some(_)) => {}
            Ok(None) => panic!("the session ended"),
            Err(_) => panic!("no complete reply within {TURN:?}"),
        }
    }
    println!(
        "{}: setup {setup_took:?}, first audio {first_audio:?}, {:.2} s of speech: {said:?}",
        backend.name(),
        samples as f64 / f64::from(deskmage_brain::live::OUTPUT_RATE),
    );
    assert!(samples > 0, "a spoken answer");
    s.close().await;
}

#[tokio::test]
#[ignore = "talks to the Gemini Live API; needs GEMINI_API_KEY"]
async fn gemini_live_answers_with_speech() {
    let Some((key, _)) = find_key(Provider::Gemini, process_env, None).unwrap() else {
        eprintln!("skipped: no GEMINI_API_KEY");
        return;
    };
    probe(&GeminiLive::new(GeminiConfig::new(key)).unwrap()).await;
}

#[tokio::test]
#[ignore = "talks to the OpenAI Realtime API; needs OPENAI_API_KEY"]
async fn openai_realtime_answers_with_speech() {
    let Some((key, _)) = find_key(Provider::OpenAi, process_env, None).unwrap() else {
        eprintln!("skipped: no OPENAI_API_KEY");
        return;
    };
    probe(&OpenAiRealtime::new(OpenAiConfig::new(key)).unwrap()).await;
}

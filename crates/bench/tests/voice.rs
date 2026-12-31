//! The voice session against the simulated desktop, its virtual sound
//! device, and a model the test plays: barge-in, tool calls with masked
//! screenshots, calls the model cancels, instant commands and their
//! deduplication, and Esc.
//!
//! Time is tokio's paused clock, and the sound device's clock moves only
//! when a test drives it, so every latency here is exact.

use std::sync::Arc;

use deskmage_bench::audio::{room, speech};
use deskmage_bench::rig::Rig;
use deskmage_bench::rng::SplitMix64;
use deskmage_bench::sim::{SimConfig, SimLog};
use deskmage_brain::instant::{Grammar, KeyStyle, Route, Tier0};
use deskmage_brain::live::mock::{FakeBackend, FakeModel, WAIT};
use deskmage_brain::live::{
    ClientMsg, LiveEvent, LiveSetup, OUTPUT_RATE, Scheduling, ToolCall, ToolResult,
};
use deskmage_brain::voice::{VoiceConfig, VoiceError, VoiceEvent, VoiceParts, VoiceSession};
use deskmage_core::endpoint::{Endpointer, EndpointerConfig, WordTiming};
use deskmage_core::keys::Key;
use deskmage_core::runner::BatchStatus;
use deskmage_core::sovereignty::AbortCause;
use serde_json::{Value, json};

/// One period of the sound device: 10 ms at 16 kHz.
const PERIOD: usize = 160;
/// Output samples per millisecond.
const OUT_PER_MS: usize = OUTPUT_RATE as usize / 1000;

struct Live {
    rig: Rig,
    voice: VoiceSession,
    model: FakeModel,
    setup: LiveSetup,
    rng: SplitMix64,
}

async fn start(cfg: VoiceConfig) -> Live {
    let rig = Rig::basic(SimConfig::default());
    rig.engine.observe().await.unwrap();
    let (backend, mut models) = FakeBackend::new();
    let voice = VoiceSession::start(
        VoiceParts {
            engine: rig.engine.clone(),
            audio: rig.sim.clone(),
            live: Arc::new(backend),
            tier0: Tier0::new(Grammar::new(KeyStyle::Mac)),
            vad: Box::new(Endpointer::new(EndpointerConfig::default())),
        },
        cfg,
    )
    .await
    .expect("the session starts");
    let (setup, model) = models.recv().await.expect("a connection");
    let mut l = Live {
        rig,
        voice,
        model,
        setup,
        rng: SplitMix64::new(7),
    };
    l.event(|e| *e == VoiceEvent::Ready).await;
    l
}

impl Live {
    /// The next event `pick` accepts, skipping the others.
    async fn event(&mut self, mut pick: impl FnMut(&VoiceEvent) -> bool) -> VoiceEvent {
        loop {
            let e = tokio::time::timeout(WAIT, self.voice.events.recv())
                .await
                .expect("the event came")
                .expect("the session runs");
            if pick(&e) {
                return e;
            }
        }
    }

    /// The microphone hears `mic`, one device period at a time, and the
    /// session gets to run after each.
    async fn hear(&mut self, mic: &[f32]) {
        for chunk in mic.chunks(PERIOD) {
            assert!(self.rig.sim.audio_period(chunk), "the stream runs");
            for _ in 0..4 {
                tokio::task::yield_now().await;
            }
        }
    }

    fn quiet(&mut self, ms: usize) -> Vec<f32> {
        room(ms * 16, -62.0, &mut self.rng)
    }

    fn words(&mut self, words: &[&str]) -> Vec<f32> {
        speech(words, -24.0, None, &mut self.rng).0
    }

    /// The model speaks for `ms`, in 100 ms messages. Never a zero sample,
    /// so silence at the speaker means none of it played.
    async fn reply(&self, turn: u64, ms: usize) {
        let pcm: Vec<i16> = (0..ms * OUT_PER_MS)
            .map(|i| 2000 + (i % 100) as i16 * 50)
            .collect();
        for chunk in pcm.chunks(100 * OUT_PER_MS) {
            self.model
                .send(LiveEvent::Audio {
                    turn,
                    pcm: chunk.to_vec(),
                })
                .await;
        }
    }

    async fn call(&self, id: &str, name: &str, args: Value) {
        self.model
            .send(LiveEvent::ToolCall(ToolCall {
                id: id.into(),
                name: name.into(),
                args,
            }))
            .await;
    }

    async fn result(&mut self) -> ToolResult {
        self.model
            .next_where(|m| match m {
                ClientMsg::ToolResult(r) => Some(r),
                _ => None,
            })
            .await
    }

    fn scrolls(&self) -> usize {
        self.rig
            .sim
            .log()
            .iter()
            .filter(|l| matches!(l, SimLog::Scroll { .. }))
            .count()
    }
}

/// A batch that waits for what never comes, until it is stopped or
/// `timeout_ms` passes.
fn waits(timeout_ms: u32) -> Value {
    json!({ "actions": [{
        "op": "wait_for",
        "any": [{ "element_exists": { "label": "Never" } }],
        "timeout_ms": timeout_ms,
    }] })
}

/// The one stretch of the model's voice the speaker played, in ms from the
/// start of the stream: `(first, last)`.
fn played_span(heard: &[f32]) -> Option<(usize, usize)> {
    let first = heard.iter().position(|&s| s != 0.0)?;
    let last = heard.iter().rposition(|&s| s != 0.0)?;
    assert!(
        heard[first..=last].iter().all(|&s| s != 0.0),
        "the voice played in one stretch"
    );
    Some((first / OUT_PER_MS, last / OUT_PER_MS))
}

#[tokio::test(start_paused = true)]
async fn the_model_gets_act_and_observe_and_the_operating_instructions() {
    let l = start(VoiceConfig::default()).await;
    let names: Vec<(&str, bool)> = l
        .setup
        .tools
        .iter()
        .map(|t| (t.name.as_str(), t.non_blocking))
        .collect();
    assert_eq!(names, [("act", true), ("observe", false)]);
    assert!(l.setup.instructions.contains("Call `act`"));
    assert!(l.setup.instructions.contains("# Targets"));
    let today = "Today is Thursday, December 24, 2026.";
    assert!(l.setup.instructions.contains(today));
}

#[tokio::test(start_paused = true)]
async fn speaking_over_the_agent_cuts_its_voice_tells_the_model_and_stops_its_batch() {
    let mut l = start(VoiceConfig::default()).await;
    // The model talks for 3 s while a batch of its runs.
    l.reply(1, 3000).await;
    l.call("c1", "act", waits(30_000)).await;
    l.event(|e| matches!(e, VoiceEvent::Acting { .. })).await;
    let lead = l.quiet(500);
    l.hear(&lead).await;
    // The user talks over it.
    let words = l.words(&["wait", "use", "my", "work", "email"]);
    let tail = l.quiet(1000);
    l.hear(&[words, tail].concat()).await;

    let VoiceEvent::UserSpeaking {
        barge_in: Some(cut),
    } = l
        .event(|e| matches!(e, VoiceEvent::UserSpeaking { .. }))
        .await
    else {
        panic!("a barge-in");
    };
    assert_eq!(cut.stopped, ["c1"], "the running batch stopped");
    assert!(cut.dropped_ms > 1000, "the rest of the reply never played");

    // The speaker played the reply up to the onset, then nothing of it.
    let heard = l.rig.sim.take_heard();
    let (first, last) = played_span(&heard).expect("the reply played");
    assert!(first < 100, "the reply started at once ({first} ms)");
    assert!(
        (500..700).contains(&last),
        "cut within the onset evidence and a period of the speech at 500 ms, not {last} ms"
    );
    assert!(heard.len() / OUT_PER_MS > last + 900, "and silence after");

    // The model hears how much of it the user heard.
    let played_ms = l
        .model
        .next_where(|m| match m {
            ClientMsg::Interrupt { played_ms } => Some(played_ms),
            _ => None,
        })
        .await
        .expect("a reply was playing");
    assert_eq!(Some(u64::from(played_ms)), cut.heard_ms);
    assert!(u64::from(played_ms).abs_diff((last + 1 - first) as u64) <= 1);

    // The stopped batch's result goes into its context without a reply.
    let r = l.result().await;
    assert_eq!(r.id, "c1");
    assert_eq!(r.scheduling, Scheduling::Silent);
    assert_eq!(r.response["status"], "aborted");
    assert_eq!(r.response["cause"], "barge_in");
    assert!(r.response["screen"].as_str().is_some());
    assert_eq!(r.attachments.len(), 1, "with a screenshot");

    // From the flush request to its first silent sample at the speaker:
    // one device period plus the output latency.
    let st = l.voice.stats();
    assert_eq!(st.last_flush_ms, Some(15.0));
    assert!(st.last_flush_ms.unwrap() < 30.0, "PLAN.md: under 30 ms");
    assert_eq!(st.barge_ins, 1);
    let onset = st.last_onset_ms.expect("measured");
    assert!((50.0..=120.0).contains(&onset), "onset evidence {onset} ms");
}

#[tokio::test(start_paused = true)]
async fn act_and_observe_answer_with_the_screen_and_a_masked_screenshot() {
    let mut l = start(VoiceConfig::default()).await;
    l.call(
        "a1",
        "act",
        json!({ "actions": [{ "op": "press", "target": { "label": "New Note" } }] }),
    )
    .await;
    let r = l.result().await;
    assert_eq!(r.id, "a1");
    assert_eq!(r.scheduling, Scheduling::WhenIdle);
    assert_eq!(r.response["status"], "completed");
    assert_eq!(r.response["steps"][0]["outcome"], "done");
    assert!(
        r.response["steps"][0]["tier"].is_string(),
        "the firewall judged it"
    );
    assert!(r.response["steps"][0].get("elapsed_us").is_none());
    assert!(r.response.get("observation").is_none() && r.response.get("id").is_none());
    let screen = r.response["screen"].as_str().unwrap();
    assert!(screen.contains("\"New Note\"") && screen.contains("secure"));
    assert!(
        l.rig
            .sim
            .log()
            .iter()
            .any(|e| matches!(e, SimLog::Pressed { label, .. } if label == "New Note")),
        "the button was pressed"
    );

    // The screenshot: the screen, with the password field blacked out.
    assert_eq!(r.attachments.len(), 1);
    let a = &r.attachments[0];
    assert_eq!(a.mime, "image/jpeg");
    let generation = r.response["snapshot"].as_u64().unwrap();
    assert_eq!(a.name, format!("screen-{generation}.jpg"));
    let mut d = jpeg_decoder::Decoder::new(a.data.as_slice());
    let px = d.decode().expect("a JPEG");
    let info = d.info().unwrap();
    let screen_w = 1470.0;
    let luma = |x_pt: f64, y_pt: f64| {
        let s = f64::from(info.width) / screen_w;
        let (x, y) = ((x_pt * s) as usize, (y_pt * s) as usize);
        px[y * usize::from(info.width) + x]
    };
    assert!(luma(705.0, 134.0) < 20, "the password field is black");
    assert!(luma(165.0, 134.0) > 90, "a button is not");

    // Observe: the screen, without acting.
    l.call("o1", "observe", json!({})).await;
    let r = l.result().await;
    assert_eq!(
        (r.id.as_str(), &r.response["status"]),
        ("o1", &json!("completed"))
    );
    assert!(r.response["screen"].as_str().is_some());
    assert_eq!(r.attachments.len(), 1);

    // What cannot run is answered with the reason, and nothing runs.
    let before = l.rig.sim.log().len();
    l.call("b1", "act", json!({ "actions": [{ "op": "fly" }] }))
        .await;
    let r = l.result().await;
    assert_eq!(r.response["status"], "rejected");
    assert!(r.response["reason"].as_str().unwrap().contains("action 0"));
    l.call("b2", "teleport", json!({})).await;
    assert_eq!(l.result().await.response["status"], "rejected");
    assert_eq!(l.rig.sim.log().len(), before);
}

/// Whether something may be sent is up to the user's last word on it, spoken or
/// typed. What says nothing about that changes nothing.
#[tokio::test(start_paused = true)]
async fn not_to_send_something_holds_until_the_user_says_to() {
    let mut l = start(VoiceConfig::default()).await;
    let press = json!({ "actions": [{ "op": "press", "target": { "label": "Share" } }] });
    for (i, (said, typed, status)) in [
        ("open my note", false, "completed"),
        ("wait, don't share it yet", false, "denied"),
        ("what does it say", false, "denied"),
        ("my email is ann@example.com", false, "denied"),
        ("okay, share it now", false, "completed"),
        ("stop, do not share anything", true, "denied"),
        ("yes", true, "denied"),
        ("share it", true, "completed"),
    ]
    .into_iter()
    .enumerate()
    {
        if typed {
            l.voice.say(said);
        } else {
            let lead = l.quiet(300);
            l.hear(&lead).await;
            let words: Vec<&str> = said.split(' ').collect();
            let words = l.words(&words);
            l.hear(&words).await;
            let text = said.into();
            let transcript = LiveEvent::InputTranscript {
                text,
                interim: false,
                words: vec![],
            };
            l.model.send(transcript).await;
            let tail = l.quiet(800);
            l.hear(&tail).await;
            l.event(|e| *e == VoiceEvent::UserDone).await;
        }
        l.call(&format!("c{i}"), "act", press.clone()).await;
        assert_eq!(l.result().await.response["status"], status, "{said}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_call_the_model_cancels_is_stopped_and_never_answered() {
    let mut l = start(VoiceConfig::default()).await;
    l.call("c1", "act", waits(30_000)).await;
    l.event(|e| matches!(e, VoiceEvent::Acting { .. })).await;
    l.model
        .send(LiveEvent::ToolCancelled {
            ids: vec!["c1".into()],
        })
        .await;
    let e = l.event(|e| matches!(e, VoiceEvent::Acted { .. })).await;
    assert_eq!(
        e,
        VoiceEvent::Acted {
            call: "c1".into(),
            status: BatchStatus::Aborted {
                cause: AbortCause::ClientRequest
            },
            answered: false,
        }
    );
    // The next result the model gets is for its next call.
    l.call(
        "c2",
        "act",
        json!({ "actions": [{ "op": "press", "target": { "label": "Share" } }] }),
    )
    .await;
    assert_eq!(l.result().await.id, "c2");
}

/// The actions Tier 0 runs for `said`.
fn instant(said: &str) -> Vec<deskmage_core::action::Action> {
    match Tier0::new(Grammar::new(KeyStyle::Mac)).route(said) {
        Route::Run { actions, .. } => actions,
        other => panic!("{said:?} is not an instant command: {other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn an_instant_command_runs_once_when_the_user_stops_and_the_model_gets_that_run() {
    let mut l = start(VoiceConfig::default()).await;
    let lead = l.quiet(300);
    l.hear(&lead).await;
    let words = l.words(&["scroll", "down"]);
    l.hear(&words).await;
    // The recognizer settles the words while the user finishes.
    l.model
        .send(LiveEvent::InputTranscript {
            text: "scroll down".into(),
            interim: false,
            words: vec![],
        })
        .await;
    assert_eq!(
        l.event(|e| matches!(e, VoiceEvent::UserSaid { .. })).await,
        VoiceEvent::UserSaid {
            text: "scroll down".into(),
            settled: true
        }
    );
    assert_eq!(l.scrolls(), 0, "nothing runs before the user stops");
    let tail = l.quiet(800);
    l.hear(&tail).await;
    l.event(|e| *e == VoiceEvent::UserDone).await;
    let e = l.event(|e| matches!(e, VoiceEvent::Instant { .. })).await;
    assert!(matches!(
        e,
        VoiceEvent::Instant {
            status: BatchStatus::Completed,
            ..
        }
    ));
    assert_eq!(l.scrolls(), 1);
    // A whole command, but on a transcript with no timing: the usual
    // pause, since a lagging transcript can show a whole command ("search")
    // while the user is still speaking ("search for trip ideas").
    let endpoint = l.voice.stats().last_endpoint_ms.expect("measured");
    assert!(
        (290.0..=330.0).contains(&endpoint),
        "ended after {endpoint} ms"
    );

    // The model asks for the same: it gets that run, and nothing runs
    // twice.
    l.call(
        "m1",
        "act",
        json!({ "actions": serde_json::to_value(instant("scroll down")).unwrap() }),
    )
    .await;
    let r = l.result().await;
    assert_eq!(r.id, "m1");
    assert_eq!(r.response["status"], "completed");
    assert!(
        r.response["note"]
            .as_str()
            .unwrap()
            .contains("did not run again")
    );
    assert_eq!(r.attachments.len(), 1);
    assert_eq!(l.scrolls(), 1);
    let st = l.voice.stats();
    assert_eq!((st.instant_runs, st.deduplicated), (1, 1));
}

/// The user says `words`, a whole instant command, the recognizer
/// settles them, and the user stops: the command runs.
async fn say_instant(l: &mut Live, words: &[&str]) {
    let lead = l.quiet(300);
    l.hear(&lead).await;
    let speech = l.words(words);
    l.hear(&speech).await;
    l.model
        .send(LiveEvent::InputTranscript {
            text: words.join(" "),
            interim: false,
            words: vec![],
        })
        .await;
    let tail = l.quiet(800);
    l.hear(&tail).await;
    l.event(|e| *e == VoiceEvent::UserDone).await;
    let e = l.event(|e| matches!(e, VoiceEvent::Instant { .. })).await;
    assert!(
        matches!(
            e,
            VoiceEvent::Instant {
                status: BatchStatus::Completed,
                ..
            }
        ),
        "{e:?}"
    );
}

fn act(said: &str) -> Value {
    json!({ "actions": serde_json::to_value(instant(said)).unwrap() })
}

/// Whether the model's call was answered with an instant command's run.
fn echoed(r: &ToolResult) -> bool {
    r.response["note"]
        .as_str()
        .is_some_and(|n| n.contains("did not run again"))
}

#[tokio::test(start_paused = true)]
async fn an_instant_run_answers_one_model_call_and_a_repeat_runs_again() {
    let mut l = start(VoiceConfig::default()).await;
    say_instant(&mut l, &["scroll", "down"]).await;
    assert_eq!(l.scrolls(), 1);
    // The user types while the model's call for the words is on its way:
    // that call still gets the run.
    l.voice.say("and then?");
    l.call("m1", "act", act("scroll down")).await;
    let r = l.result().await;
    assert!(echoed(&r), "{:?}", r.response);
    assert_eq!(l.scrolls(), 1);
    // The model looks at the page, and scrolls further: that runs.
    l.call("m2", "act", act("scroll down")).await;
    let r = l.result().await;
    assert_eq!(r.id, "m2");
    assert_eq!(r.response["status"], "completed");
    assert!(!echoed(&r), "{:?}", r.response);
    assert_eq!(l.scrolls(), 2);
    let st = l.voice.stats();
    assert_eq!((st.instant_runs, st.deduplicated), (1, 1));
}

#[tokio::test(start_paused = true)]
async fn the_model_s_calls_for_two_quick_commands_each_get_their_run() {
    let mut l = start(VoiceConfig::default()).await;
    say_instant(&mut l, &["scroll", "down"]).await;
    say_instant(&mut l, &["scroll", "down"]).await;
    assert_eq!(l.scrolls(), 2);
    // The model's calls come once the user said both.
    for id in ["m1", "m2"] {
        l.call(id, "act", act("scroll down")).await;
        let r = l.result().await;
        assert_eq!(r.id, id);
        assert!(echoed(&r), "{id}: {:?}", r.response);
    }
    assert_eq!(l.scrolls(), 2, "nothing ran twice");
    let st = l.voice.stats();
    assert_eq!((st.instant_runs, st.deduplicated), (2, 2));
}

#[tokio::test(start_paused = true)]
async fn the_provider_s_late_report_of_speech_already_over_starts_nothing() {
    let mut l = start(VoiceConfig::default()).await;
    say_instant(&mut l, &["scroll", "down"]).await;
    // The provider's voice detection reports that speech now, late (a slow
    // network), then the model's call for it comes.
    l.model.send(LiveEvent::SpeechStarted).await;
    l.model.send(LiveEvent::SpeechStopped).await;
    l.call("m1", "act", act("scroll down")).await;
    let r = l.result().await;
    assert!(echoed(&r), "{:?}", r.response);
    assert_eq!(l.scrolls(), 1);
    let st = l.voice.stats();
    assert_eq!((st.utterances, st.barge_ins, st.deduplicated), (1, 0, 1));

    // Speech only the provider hears, well after the last the endpointer
    // heard (which the provider never reported), is the user speaking.
    say_instant(&mut l, &["scroll", "down"]).await;
    let later = l.quiet(1500);
    l.hear(&later).await;
    l.model.send(LiveEvent::SpeechStarted).await;
    l.event(|e| matches!(e, VoiceEvent::UserSpeaking { .. }))
        .await;
    assert_eq!(l.voice.stats().utterances, 3);
}

#[tokio::test(start_paused = true)]
async fn an_instant_run_the_model_never_asked_for_lapses() {
    let mut l = start(VoiceConfig::default()).await;
    say_instant(&mut l, &["scroll", "down"]).await;
    // The model answered in words only. Much later, the user types a
    // request that comes to the same actions: they run.
    let later = l.quiet(10_000);
    l.hear(&later).await;
    l.voice.say("scroll down please");
    l.call("m1", "act", act("scroll down")).await;
    let r = l.result().await;
    assert!(!echoed(&r), "{:?}", r.response);
    assert_eq!(l.scrolls(), 2);
    assert_eq!(l.voice.stats().deduplicated, 0);
}

#[tokio::test(start_paused = true)]
async fn stretches_of_speech_join_as_words_and_secrets_never_show() {
    let mut l = start(VoiceConfig::default()).await;
    // One command the provider heard as two stretches of speech, each a
    // new word (as the OpenAI client gives them).
    let lead = l.quiet(300);
    l.hear(&lead).await;
    let words = l.words(&["scroll", "down"]);
    l.hear(&words).await;
    for piece in [" scroll", " down"] {
        l.model
            .send(LiveEvent::InputTranscript {
                text: piece.into(),
                interim: false,
                words: vec![],
            })
            .await;
    }
    let tail = l.quiet(800);
    l.hear(&tail).await;
    l.event(|e| matches!(e, VoiceEvent::Instant { .. })).await;
    assert_eq!(l.scrolls(), 1, "the two pieces were one command");

    // The user reads out a key: shown without it.
    let lead = l.quiet(300);
    l.hear(&lead).await;
    let words = l.words(&["my", "key", "is"]);
    l.hear(&words).await;
    let key = "sk-proj-abcdefghijklmnopqrstuvwxyz0123";
    l.model
        .send(LiveEvent::InputTranscript {
            text: format!(" my key is {key}"),
            interim: false,
            words: vec![],
        })
        .await;
    let said = l.event(|e| matches!(e, VoiceEvent::UserSaid { .. })).await;
    assert_eq!(
        said,
        VoiceEvent::UserSaid {
            text: "my key is [redacted: OpenAI API key]".into(),
            settled: true
        }
    );
    // The agent reads it back, in pieces none of which holds all of it.
    for piece in [
        "It is sk-proj-abc",
        "defghijklmnopqrstuvwxyz",
        "0123",
        " for now.",
    ] {
        l.model
            .send(LiveEvent::OutputTranscript {
                turn: 1,
                text: piece.into(),
            })
            .await;
    }
    l.model.send(LiveEvent::TurnComplete).await;
    let mut shown = String::new();
    while !shown.ends_with('.') {
        if let VoiceEvent::AgentSaid { text, .. } =
            l.event(|e| matches!(e, VoiceEvent::AgentSaid { .. })).await
        {
            assert!(!text.contains("abcdef"), "{text}");
            shown.push_str(&text);
        }
    }
    assert_eq!(shown, "It is [redacted: OpenAI API key] for now.");
}

#[tokio::test(start_paused = true)]
async fn a_reconnect_ends_the_reply_and_a_new_conversation_drops_the_old_calls() {
    let mut l = start(VoiceConfig::default()).await;
    // The model is replying, and acting, when its connection drops.
    l.reply(1, 300).await;
    l.call("m1", "act", waits(60_000)).await;
    l.event(|e| matches!(e, VoiceEvent::Acting { .. })).await;
    // What came of its voice plays out.
    let quiet = l.quiet(1000);
    l.hear(&quiet).await;
    // It is back, as a new conversation: the old one could not resume.
    l.model
        .send(LiveEvent::Reconnected { resumed: false })
        .await;
    // The call it never made in this conversation stops, unanswered.
    assert_eq!(
        l.event(|e| matches!(e, VoiceEvent::Acted { .. })).await,
        VoiceEvent::Acted {
            call: "m1".into(),
            status: BatchStatus::Aborted {
                cause: AbortCause::ClientRequest
            },
            answered: false
        }
    );
    // The user speaks: there is no reply to cut off.
    let words = l.words(&["hello", "there"]);
    l.hear(&words).await;
    assert_eq!(
        l.event(|e| matches!(e, VoiceEvent::UserSpeaking { .. }))
            .await,
        VoiceEvent::UserSpeaking { barge_in: None }
    );
    assert_eq!(l.voice.stats().barge_ins, 0);
    let mut interrupts = 0;
    while let Ok(m) = l.model.cmds.try_recv() {
        interrupts += usize::from(matches!(m, ClientMsg::Interrupt { .. }));
        assert!(
            !matches!(m, ClientMsg::ToolResult(_)),
            "a result for a call the new conversation never made: {m:?}"
        );
    }
    assert_eq!(interrupts, 0, "the new conversation was told of a cut");
}

#[tokio::test(start_paused = true)]
async fn a_connection_closed_while_idle_has_no_reply_to_cut() {
    let mut l = start(VoiceConfig::default()).await;
    l.reply(1, 300).await;
    let quiet = l.quiet(1000);
    l.hear(&quiet).await;
    // Its end never came, and the connection closed while idle.
    l.model.send(LiveEvent::Dormant).await;
    let words = l.words(&["hello", "there"]);
    l.hear(&words).await;
    assert_eq!(
        l.event(|e| matches!(e, VoiceEvent::UserSpeaking { .. }))
            .await,
        VoiceEvent::UserSpeaking { barge_in: None }
    );
    assert_eq!(l.voice.stats().barge_ins, 0);
}

#[tokio::test(start_paused = true)]
async fn an_instant_run_answers_only_the_conversation_that_heard_it() {
    let mut l = start(VoiceConfig::default()).await;
    // The connection moved and the conversation resumed: it heard the
    // words, and its call for them gets their run.
    say_instant(&mut l, &["scroll", "down"]).await;
    l.model.send(LiveEvent::Reconnected { resumed: true }).await;
    l.call("m1", "act", act("scroll down")).await;
    let r = l.result().await;
    assert!(echoed(&r), "{:?}", r.response);
    assert_eq!(l.scrolls(), 1);

    // A new conversation never heard them: its call is a request of its
    // own, and runs.
    say_instant(&mut l, &["scroll", "down"]).await;
    l.model
        .send(LiveEvent::Reconnected { resumed: false })
        .await;
    l.call("n1", "act", act("scroll down")).await;
    let r = l.result().await;
    assert_eq!(r.id, "n1");
    assert!(!echoed(&r), "{:?}", r.response);
    assert_eq!(l.scrolls(), 3);

    // The old conversation's call came while the run was going (the
    // simulated scroll takes time): the run goes on, and its result goes
    // to no call of the new conversation.
    let lead = l.quiet(300);
    l.hear(&lead).await;
    let speech = l.words(&["scroll", "down"]);
    l.hear(&speech).await;
    l.model
        .send(LiveEvent::InputTranscript {
            text: " scroll down".into(),
            interim: false,
            words: vec![],
        })
        .await;
    let tail = l.quiet(800);
    l.hear(&tail).await;
    l.event(|e| *e == VoiceEvent::UserDone).await;
    l.call("m2", "act", act("scroll down")).await;
    l.model
        .send(LiveEvent::Reconnected { resumed: false })
        .await;
    let e = l.event(|e| matches!(e, VoiceEvent::Instant { .. })).await;
    assert!(
        matches!(
            e,
            VoiceEvent::Instant {
                status: BatchStatus::Completed,
                ..
            }
        ),
        "{e:?}"
    );
    assert_eq!(l.scrolls(), 4);
    assert_eq!(l.voice.stats().deduplicated, 2, "m2 was taken for the run");
    let late = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        l.model.next_where(|m| match m {
            ClientMsg::ToolResult(r) => Some(r.id),
            _ => None,
        }),
    )
    .await;
    assert!(
        late.is_err(),
        "a result for the old conversation's call: {late:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn the_microphone_must_come_at_the_rate_the_endpointer_and_model_hear() {
    let rig = Rig::basic(SimConfig::default());
    let (backend, mut models) = FakeBackend::new();
    let mut cfg = VoiceConfig::default();
    cfg.audio.sample_rate = 48_000;
    let started = VoiceSession::start(
        VoiceParts {
            engine: rig.engine.clone(),
            audio: rig.sim.clone(),
            live: Arc::new(backend),
            tier0: Tier0::new(Grammar::new(KeyStyle::Mac)),
            vad: Box::new(Endpointer::new(EndpointerConfig::default())),
        },
        cfg,
    )
    .await;
    assert!(
        matches!(started, Err(VoiceError::Config(ref m)) if m.contains("16000 Hz")),
        "{:?}",
        started.err()
    );
    assert!(models.try_recv().is_err(), "nothing connected");
}

/// The recognizer's word timings for `timeline` (word ends, in samples
/// after `lead_ms` of quiet), on the microphone's clock.
fn timings(timeline: &[(usize, String)], lead_ms: u64) -> Vec<WordTiming> {
    let mut start_ms = lead_ms;
    timeline
        .iter()
        .map(|(end, word)| {
            let end_ms = lead_ms + *end as u64 / 16;
            let w = WordTiming {
                word: word.clone(),
                start_ms,
                end_ms,
            };
            start_ms = end_ms;
            w
        })
        .collect()
}

/// "new tab", timed, then quiet: the command runs, and the pause it
/// ended on.
async fn timed_new_tab(cfg: VoiceConfig) -> f64 {
    let mut l = start(cfg).await;
    let lead = l.quiet(300);
    l.hear(&lead).await;
    let (words, timeline, _) = speech(&["new", "tab"], -24.0, None, &mut l.rng);
    l.hear(&words).await;
    l.model
        .send(LiveEvent::InputTranscript {
            text: "new tab".into(),
            interim: false,
            words: timings(&timeline, 300),
        })
        .await;
    l.event(|e| matches!(e, VoiceEvent::UserSaid { .. })).await;
    let tail = l.quiet(800);
    l.hear(&tail).await;
    l.event(|e| *e == VoiceEvent::UserDone).await;
    let e = l.event(|e| matches!(e, VoiceEvent::Instant { .. })).await;
    assert!(matches!(
        e,
        VoiceEvent::Instant {
            status: BatchStatus::Completed,
            ..
        }
    ));
    assert!(l.rig.sim.log().iter().any(|e| matches!(
        e,
        SimLog::Key {
            key: Key::Char('t'),
            down: true,
            ..
        }
    )));
    l.voice.stats().last_endpoint_ms.expect("measured")
}

#[tokio::test(start_paused = true)]
async fn a_timed_transcript_of_a_command_no_word_can_change_ends_the_turn_sooner() {
    // The quick pause (150 ms), not the usual 300 ms.
    let endpoint = timed_new_tab(VoiceConfig::default()).await;
    assert!(
        (140.0..=180.0).contains(&endpoint),
        "ended after {endpoint} ms"
    );
}

#[tokio::test(start_paused = true)]
async fn with_the_quick_pause_off_a_timed_command_waits_the_usual_pause() {
    let endpoint = timed_new_tab(VoiceConfig {
        quick_pause: false,
        ..VoiceConfig::default()
    })
    .await;
    assert!(
        (290.0..=330.0).contains(&endpoint),
        "ended after {endpoint} ms"
    );
}

#[tokio::test(start_paused = true)]
async fn speech_the_timed_transcript_has_not_reached_keeps_the_usual_pause() {
    let mut l = start(VoiceConfig::default()).await;
    let lead = l.quiet(300);
    l.hear(&lead).await;
    let (words, timeline, _) = speech(&["new", "tab", "and", "reload"], -24.0, None, &mut l.rng);
    l.hear(&words).await;
    // The recognizer is behind: it has "new tab" so far.
    l.model
        .send(LiveEvent::InputTranscript {
            text: "new tab".into(),
            interim: true,
            words: timings(&timeline[..2], 300),
        })
        .await;
    l.event(|e| matches!(e, VoiceEvent::UserSaid { .. })).await;
    let tail = l.quiet(800);
    l.hear(&tail).await;
    l.event(|e| *e == VoiceEvent::UserDone).await;
    let endpoint = l.voice.stats().last_endpoint_ms.expect("measured");
    assert!(
        (290.0..=330.0).contains(&endpoint),
        "ended after {endpoint} ms"
    );
    assert_eq!(l.voice.stats().instant_runs, 0, "a guess runs nothing");
}

#[tokio::test(start_paused = true)]
async fn when_the_model_acts_first_the_instant_command_does_not_run_too() {
    let mut l = start(VoiceConfig::default()).await;
    let lead = l.quiet(300);
    l.hear(&lead).await;
    let words = l.words(&["scroll", "down"]);
    l.hear(&words).await;
    l.event(|e| matches!(e, VoiceEvent::UserSpeaking { .. }))
        .await;
    // The model is quicker than the endpointer this time.
    l.call(
        "m1",
        "act",
        json!({ "actions": serde_json::to_value(instant("scroll down")).unwrap() }),
    )
    .await;
    assert_eq!(l.result().await.response["status"], "completed");
    l.model
        .send(LiveEvent::InputTranscript {
            text: "scroll down".into(),
            interim: false,
            words: vec![],
        })
        .await;
    let tail = l.quiet(800);
    l.hear(&tail).await;
    l.event(|e| *e == VoiceEvent::UserDone).await;
    assert_eq!(l.scrolls(), 1);
    assert_eq!(l.voice.stats().instant_runs, 0);
}

#[tokio::test(start_paused = true)]
async fn an_unfinished_sentence_holds_the_endpoint_longer() {
    let mut l = start(VoiceConfig::default()).await;
    let lead = l.quiet(300);
    l.hear(&lead).await;
    let words = l.words(&["open", "the", "settings", "and"]);
    l.hear(&words).await;
    l.model
        .send(LiveEvent::InputTranscript {
            text: "open the settings and".into(),
            interim: true,
            words: vec![],
        })
        .await;
    l.event(|e| matches!(e, VoiceEvent::UserSaid { .. })).await;
    let tail = l.quiet(1200);
    l.hear(&tail).await;
    l.event(|e| *e == VoiceEvent::UserDone).await;
    let endpoint = l.voice.stats().last_endpoint_ms.expect("measured");
    assert!((690.0..=730.0).contains(&endpoint), "held: {endpoint} ms");
    assert_eq!(l.scrolls(), 0);
}

#[tokio::test(start_paused = true)]
async fn esc_silences_the_agent_without_stopping_its_batch() {
    let mut l = start(VoiceConfig::default()).await;
    l.reply(1, 2000).await;
    l.call("c1", "act", waits(2000)).await;
    l.event(|e| matches!(e, VoiceEvent::Acting { .. })).await;
    let before = l.quiet(300);
    l.hear(&before).await;
    l.voice.hush();
    let after = l.quiet(300);
    l.hear(&after).await;
    l.event(|e| *e == VoiceEvent::Hushed).await;
    let heard = l.rig.sim.take_heard();
    let (_, last) = played_span(&heard).expect("the reply played");
    assert!(
        (290..=320).contains(&last),
        "silenced at the Esc, not {last} ms"
    );
    let played_ms = l
        .model
        .next_where(|m| match m {
            ClientMsg::Interrupt { played_ms } => Some(played_ms),
            _ => None,
        })
        .await;
    assert!(played_ms.is_some());
    // The batch was not stopped: it runs to its own end.
    let r = l.result().await;
    assert_eq!(r.id, "c1");
    assert_eq!(r.response["status"], "failed", "it timed out by itself");
    assert_eq!(r.scheduling, Scheduling::WhenIdle);
}

#[tokio::test(start_paused = true)]
async fn the_reply_latency_is_measured_from_the_end_of_speech() {
    let mut l = start(VoiceConfig::default()).await;
    let lead = l.quiet(300);
    l.hear(&lead).await;
    let words = l.words(&["what", "is", "on", "my", "screen"]);
    let n = words.len();
    l.hear(&words).await;
    let tail = l.quiet(400);
    l.hear(&tail).await;
    l.event(|e| *e == VoiceEvent::UserDone).await;
    // A question, not a command: the usual hangover.
    let endpoint = l.voice.stats().last_endpoint_ms.expect("measured");
    assert!(
        (290.0..=330.0).contains(&endpoint),
        "ended after {endpoint} ms"
    );
    // The model answers 100 ms of device time after the endpoint.
    let gap = l.quiet(100);
    l.hear(&gap).await;
    l.reply(1, 200).await;
    let e = l
        .event(|e| matches!(e, VoiceEvent::AgentSpeaking { .. }))
        .await;
    let VoiceEvent::AgentSpeaking {
        turn: 1,
        after_ms: Some(after),
    } = e
    else {
        panic!("{e:?}");
    };
    // Speech ended at 300 ms + the words; the clock is now 400 ms later,
    // and the first sample leaves the speaker 5 ms after that.
    let speech_end = 300.0 + n as f64 / 16.0;
    let now = 300.0 + n as f64 / 16.0 + 400.0 + 100.0;
    assert!(
        (after - (now + 5.0 - speech_end)).abs() <= 25.0,
        "reply after {after} ms"
    );
    assert_eq!(l.voice.stats().last_reply_ms, Some(after));
}

/// The same session over the real `gemini-4-live` client, against a local
/// mock of the Live API: what goes on the wire.
#[tokio::test]
async fn the_session_speaks_gemini_live_on_the_wire() {
    use base64::Engine as _;
    use deskmage_brain::live::gemini::{GeminiConfig, GeminiLive};
    use deskmage_brain::live::mock::MockServer;
    use deskmage_core::secret::Secret;

    let mut server = MockServer::start().await;
    let mut cfg = GeminiConfig::new(Secret::new("test-key-123").unwrap());
    cfg.url =
        server.url("/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent");
    let rig = Rig::basic(SimConfig::default());
    rig.engine.observe().await.unwrap();
    let parts = VoiceParts {
        engine: rig.engine.clone(),
        audio: rig.sim.clone(),
        live: Arc::new(GeminiLive::new(cfg).unwrap()),
        tier0: Tier0::new(Grammar::new(KeyStyle::Mac)),
        vad: Box::new(Endpointer::new(EndpointerConfig::default())),
    };
    let starting = tokio::spawn(VoiceSession::start(parts, VoiceConfig::default()));
    let mut conn = server.accept().await;
    let setup = conn.recv().await;
    let decls = &setup["setup"]["tools"][0]["functionDeclarations"];
    assert_eq!(decls[0]["name"], "act");
    assert_eq!(decls[0]["behavior"], "NON_BLOCKING");
    assert_eq!(decls[1]["name"], "observe");
    assert!(
        setup["setup"]["systemInstruction"]["parts"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Call `act`")
    );
    conn.send(json!({ "setupComplete": {} })).await;
    let mut voice = starting.await.unwrap().expect("the session starts");

    // The microphone streams to the model at 16 kHz.
    let mut rng = SplitMix64::new(3);
    for chunk in room(1600, -62.0, &mut rng).chunks(PERIOD) {
        rig.sim.audio_period(chunk);
    }
    let audio = conn.recv_with("realtimeInput").await;
    assert_eq!(
        audio["realtimeInput"]["audio"]["mimeType"],
        "audio/pcm;rate=16000"
    );

    // A call: run through the engine; the answer carries the screen and
    // the masked screenshot as a part the response refers to.
    conn.send(json!({ "toolCall": { "functionCalls": [{
        "id": "t1", "name": "act",
        "args": { "actions": [{ "op": "press", "target": { "label": "New Note" } }] },
    }] } }))
    .await;
    let v = conn.recv_with("toolResponse").await;
    let fr = &v["toolResponse"]["functionResponses"][0];
    assert_eq!(fr["id"], "t1");
    assert_eq!(fr["scheduling"], "WHEN_IDLE");
    assert_eq!(fr["response"]["status"], "completed");
    assert!(
        fr["response"]["screen"]
            .as_str()
            .unwrap()
            .contains("New Note")
    );
    let part = &fr["parts"][0]["inlineData"];
    assert_eq!(part["mimeType"], "image/jpeg");
    assert_eq!(fr["response"]["image"]["$ref"], part["displayName"]);
    let jpeg = base64::engine::general_purpose::STANDARD
        .decode(part["data"].as_str().unwrap())
        .unwrap();
    assert_eq!(&jpeg[..2], &[0xFF, 0xD8], "a JPEG");

    // A long call, then the user speaks: it stops, and its result goes in
    // silently.
    conn.send(json!({ "toolCall": { "functionCalls": [{
        "id": "t2", "name": "act", "args": waits(30_000),
    }] } }))
    .await;
    loop {
        let e = tokio::time::timeout(WAIT, voice.events.recv())
            .await
            .unwrap()
            .unwrap();
        if matches!(e, VoiceEvent::Acting { .. }) {
            break;
        }
    }
    let mic = [
        speech(&["no", "wait"], -24.0, None, &mut rng).0,
        room(8000, -62.0, &mut rng),
    ]
    .concat();
    for chunk in mic.chunks(PERIOD) {
        rig.sim.audio_period(chunk);
        tokio::task::yield_now().await;
    }
    let v = conn.recv_with("toolResponse").await;
    let fr = &v["toolResponse"]["functionResponses"][0];
    assert_eq!(fr["id"], "t2");
    assert_eq!(fr["scheduling"], "SILENT");
    assert_eq!(fr["response"]["cause"], "barge_in");
    let st = voice.stats();
    assert_eq!((st.barge_ins, st.model_calls), (1, 2));
    voice.close().await;
}

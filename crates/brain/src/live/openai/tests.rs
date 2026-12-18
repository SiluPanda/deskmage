//! The OpenAI Realtime client against a local mock of the service.

use super::*;
use crate::live::mock::{MockConn, MockServer, WAIT};
use crate::live::{ToolSpec, pcm_bytes};

fn cfg(server: &MockServer) -> OpenAiConfig {
    let mut c = OpenAiConfig::new(Secret::new("sk-test-456").unwrap());
    c.url = server.url("/v1/realtime");
    c.connect_timeout = Duration::from_secs(5);
    c
}

fn setup() -> LiveSetup {
    LiveSetup {
        instructions: "You drive the desktop.".into(),
        tools: vec![ToolSpec {
            name: "act".into(),
            description: "Run a micro-batch of actions on the screen.".into(),
            parameters: json!({ "type": "object", "properties": { "actions": { "type": "array" } } }),
            non_blocking: true,
        }],
        voice: Some("marin".into()),
    }
}

async fn start(server: &mut MockServer, cfg: OpenAiConfig) -> (LiveSession, MockConn, Value) {
    let backend = OpenAiRealtime::new(cfg).unwrap();
    let connecting = tokio::spawn(async move { backend.connect(&setup()).await });
    let mut conn = server.accept().await;
    conn.send(json!({ "type": "session.created", "session": { "id": "sess_1" } }))
        .await;
    let update = conn.recv().await;
    conn.send(json!({ "type": "session.updated", "session": update["session"].clone() }))
        .await;
    let mut session = connecting.await.unwrap().unwrap();
    assert_eq!(next(&mut session).await, LiveEvent::Ready);
    (session, conn, update)
}

async fn next(s: &mut LiveSession) -> LiveEvent {
    tokio::time::timeout(WAIT, s.events.recv())
        .await
        .expect("an event in time")
        .expect("the session is open")
}

fn delta(response: &str, item: &str, pcm: &[i16]) -> Value {
    json!({ "type": "response.output_audio.delta", "response_id": response, "item_id": item,
            "output_index": 0, "content_index": 0, "delta": b64(&pcm_bytes(pcm)) })
}

fn result(id: &str, scheduling: Scheduling) -> ToolResult {
    ToolResult {
        id: id.into(),
        name: "act".into(),
        response: json!({ "status": "completed" }),
        attachments: Vec::new(),
        will_continue: false,
        scheduling,
    }
}

/// A function call the model made in `response`.
async fn call(conn: &mut MockConn, session: &mut LiveSession, response: &str, id: &str) {
    conn.send(
        json!({ "type": "response.function_call_arguments.done", "response_id": response,
                      "item_id": "fc_1", "call_id": id, "name": "act",
                      "arguments": "{\"actions\":[{\"op\":\"press\"}]}" }),
    )
    .await;
    let LiveEvent::ToolCall(c) = next(session).await else {
        panic!("a tool call")
    };
    assert_eq!(c.id, id);
    assert_eq!(c.args["actions"][0]["op"], "press");
}

#[tokio::test]
async fn the_session_is_configured_for_voice_and_tools() {
    let mut server = MockServer::start().await;
    let c = cfg(&server);
    let (session, conn, update) = start(&mut server, c).await;
    assert_eq!(conn.header("authorization"), Some("Bearer sk-test-456"));
    assert_eq!(
        conn.path, "/v1/realtime?model=gpt-realtime-2.1",
        "no key in the URL"
    );
    assert_eq!(update["type"], "session.update");
    let s = &update["session"];
    assert_eq!(s["type"], "realtime");
    assert_eq!(s["instructions"], "You drive the desktop.");
    assert_eq!(s["output_modalities"], json!(["audio"]));
    let input = &s["audio"]["input"];
    assert_eq!(
        input["format"],
        json!({ "type": "audio/pcm", "rate": 24000 })
    );
    assert_eq!(
        input["transcription"],
        json!({ "model": "gpt-4o-transcribe" })
    );
    assert_eq!(
        input["noise_reduction"],
        Value::Null,
        "the device already denoises"
    );
    assert_eq!(
        input["turn_detection"],
        json!({ "type": "server_vad", "create_response": true, "interrupt_response": true })
    );
    assert_eq!(s["audio"]["output"]["voice"], "marin");
    assert_eq!(s["tools"][0]["type"], "function");
    assert_eq!(s["tools"][0]["name"], "act");
    assert_eq!(s["tool_choice"], "auto");
    session.close().await;
}

#[test]
fn client_turns_and_semantic_detection_are_configured_as_asked() {
    let mut c = OpenAiConfig::new(Secret::new("k").unwrap());
    c.turn_detection = TurnDetection::Client;
    c.transcription_model = None;
    let s = &session_update(&c, &LiveSetup::default())["session"];
    assert_eq!(s["audio"]["input"]["turn_detection"], Value::Null);
    assert!(s["audio"]["input"].get("transcription").is_none());
    assert!(s.get("tools").is_none());
    c.turn_detection = TurnDetection::SemanticVad {
        eagerness: Some(Eagerness::High),
    };
    let s = &session_update(&c, &LiveSetup::default())["session"];
    assert_eq!(
        s["audio"]["input"]["turn_detection"]["type"],
        "semantic_vad"
    );
    assert_eq!(s["audio"]["input"]["turn_detection"]["eagerness"], "high");
    c.noise_reduction = Some("studio");
    assert!(OpenAiRealtime::new(c).is_err());
}

#[tokio::test]
async fn microphone_audio_is_resampled_to_24_khz_without_seams() {
    let mut server = MockServer::start().await;
    let c = cfg(&server);
    let (session, mut conn, _) = start(&mut server, c).await;
    // 200 ms of a 440 Hz tone at 16 kHz, in uneven chunks.
    let tone: Vec<i16> = (0..3200)
        .map(|i| (8000.0 * (std::f32::consts::TAU * 440.0 * i as f32 / 16_000.0).sin()) as i16)
        .collect();
    for chunk in [&tone[..700], &tone[700..1500], &tone[1500..]] {
        session
            .tx
            .send(ClientMsg::Audio(chunk.to_vec()))
            .await
            .unwrap();
    }
    let mut got = Vec::new();
    while got.len() < 4700 {
        let m = conn.recv().await;
        assert_eq!(m["type"], "input_audio_buffer.append");
        got.extend(pcm_samples(&unb64(m["audio"].as_str().unwrap()).unwrap()));
    }
    // 1.5x the samples, less the filter's delay.
    assert!((4700..=4800).contains(&got.len()), "{}", got.len());
    // Still the tone: its level in the settled middle.
    let mid = &got[600..4200];
    let rms = (mid.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / mid.len() as f64).sqrt();
    assert!((rms - 8000.0 / 2f64.sqrt()).abs() < 150.0, "rms {rms}");
}

#[tokio::test]
async fn replies_stream_with_transcripts_usage_and_cache_hits() {
    let mut server = MockServer::start().await;
    let c = cfg(&server);
    let (mut session, mut conn, _) = start(&mut server, c).await;
    conn.send(json!({ "type": "input_audio_buffer.speech_started", "audio_start_ms": 100, "item_id": "u1" }))
        .await;
    conn.send(json!({ "type": "input_audio_buffer.speech_stopped", "audio_end_ms": 900, "item_id": "u1" }))
        .await;
    conn.send(json!({ "type": "conversation.item.input_audio_transcription.delta", "item_id": "u1", "delta": "open" }))
        .await;
    conn.send(json!({ "type": "conversation.item.input_audio_transcription.delta", "item_id": "u1", "delta": " my" }))
        .await;
    conn.send(json!({ "type": "conversation.item.input_audio_transcription.completed", "item_id": "u1", "transcript": "open my inbox" }))
        .await;
    conn.send(json!({ "type": "response.created", "response": { "id": "r1" } }))
        .await;
    conn.send(delta("r1", "it1", &[4, 5])).await;
    conn.send(json!({ "type": "response.output_audio_transcript.delta", "response_id": "r1", "delta": "Opening" }))
        .await;
    conn.send(
        json!({ "type": "response.done", "response": { "id": "r1", "status": "completed",
        "usage": { "input_tokens": 1200, "output_tokens": 60, "total_tokens": 1260,
                   "input_token_details": { "cached_tokens": 1024 } } } }),
    )
    .await;
    let want = [
        LiveEvent::SpeechStarted,
        LiveEvent::SpeechStopped,
        // The pieces add up: each report is the whole guess so far, a new
        // word after whatever was heard before.
        LiveEvent::InputTranscript {
            text: " open".into(),
            interim: true,
            words: vec![],
        },
        LiveEvent::InputTranscript {
            text: " open my".into(),
            interim: true,
            words: vec![],
        },
        LiveEvent::InputTranscript {
            text: " open my inbox".into(),
            interim: false,
            words: vec![],
        },
        LiveEvent::Audio {
            turn: 1,
            pcm: vec![4, 5],
        },
        LiveEvent::OutputTranscript {
            turn: 1,
            text: "Opening".into(),
        },
        LiveEvent::TurnComplete,
        LiveEvent::Usage(Usage {
            input_tokens: 1200,
            output_tokens: 60,
            cached_tokens: 1024,
            total_tokens: 1260,
        }),
    ];
    for w in want {
        assert_eq!(next(&mut session).await, w);
    }
}

#[tokio::test]
async fn two_stretches_of_speech_are_two_words() {
    let mut server = MockServer::start().await;
    let c = cfg(&server);
    let (mut session, mut conn, _) = start(&mut server, c).await;
    // The voice detection split "scroll down" in two.
    for (item, said) in [("u1", "scroll"), ("u2", "down")] {
        conn.send(json!({ "type": "conversation.item.input_audio_transcription.completed", "item_id": item, "transcript": said }))
            .await;
    }
    let mut joined = String::new();
    for _ in 0..2 {
        match next(&mut session).await {
            LiveEvent::InputTranscript {
                text,
                interim: false,
                ..
            } => joined.push_str(&text),
            other => panic!("{other:?}"),
        }
    }
    // Joined as given, as the voice session joins them.
    assert_eq!(joined, " scroll down");
}

#[tokio::test]
async fn barge_in_cancels_and_cuts_the_reply_where_the_user_stopped_hearing_it() {
    let mut server = MockServer::start().await;
    let c = cfg(&server);
    let (mut session, mut conn, _) = start(&mut server, c).await;
    conn.send(json!({ "type": "response.created", "response": { "id": "r1" } }))
        .await;
    conn.send(delta("r1", "it1", &[1, 2, 3])).await;
    assert_eq!(
        next(&mut session).await,
        LiveEvent::Audio {
            turn: 1,
            pcm: vec![1, 2, 3]
        }
    );
    session
        .tx
        .send(ClientMsg::Interrupt {
            played_ms: Some(420),
        })
        .await
        .unwrap();
    assert_eq!(
        conn.recv().await,
        json!({ "type": "response.cancel", "response_id": "r1" })
    );
    assert_eq!(
        conn.recv().await,
        json!({ "type": "conversation.item.truncate", "item_id": "it1", "content_index": 0, "audio_end_ms": 420 })
    );
    // What was already on the way is dropped.
    conn.send(delta("r1", "it1", &[9, 9])).await;
    conn.send(
        json!({ "type": "response.done", "response": { "id": "r1", "status": "cancelled" } }),
    )
    .await;
    assert_eq!(next(&mut session).await, LiveEvent::TurnComplete);
    // A benign race: cancelling just after the reply ended.
    conn.send(
        json!({ "type": "error", "error": { "type": "invalid_request_error",
        "code": "response_cancel_not_active", "message": "no active response" } }),
    )
    .await;
    conn.send(json!({ "type": "response.created", "response": { "id": "r2" } }))
        .await;
    conn.send(delta("r2", "it2", &[7])).await;
    assert_eq!(
        next(&mut session).await,
        LiveEvent::Audio {
            turn: 2,
            pcm: vec![7]
        }
    );
    // With nothing playing, an interrupt sends nothing.
    conn.send(
        json!({ "type": "response.done", "response": { "id": "r2", "status": "completed" } }),
    )
    .await;
    assert_eq!(next(&mut session).await, LiveEvent::TurnComplete);
    session
        .tx
        .send(ClientMsg::Interrupt { played_ms: None })
        .await
        .unwrap();
    session
        .tx
        .send(ClientMsg::Text("sync".into()))
        .await
        .unwrap();
    assert_eq!(conn.recv().await["item"]["content"][0]["text"], "sync");
}

#[tokio::test]
async fn the_screen_goes_in_when_the_user_starts_speaking() {
    let mut server = MockServer::start().await;
    let c = cfg(&server);
    let (mut session, mut conn, _) = start(&mut server, c).await;
    session
        .tx
        .send(ClientMsg::Video(vec![0xFF, 0xD8, 1]))
        .await
        .unwrap();
    session
        .tx
        .send(ClientMsg::Video(vec![0xFF, 0xD8, 2]))
        .await
        .unwrap();
    assert!(
        conn.silent_for(Duration::from_millis(100)).await,
        "frames are kept, not streamed"
    );
    conn.send(json!({ "type": "input_audio_buffer.speech_started", "item_id": "u1" }))
        .await;
    assert_eq!(next(&mut session).await, LiveEvent::SpeechStarted);
    let m = conn.recv().await;
    assert_eq!(m["type"], "conversation.item.create");
    assert_eq!(m["item"]["role"], "user");
    assert_eq!(
        m["item"]["content"][0]["image_url"],
        format!("data:image/jpeg;base64,{}", b64(&[0xFF, 0xD8, 2]))
    );
    // The same frame is not sent twice.
    conn.send(json!({ "type": "input_audio_buffer.speech_started", "item_id": "u2" }))
        .await;
    assert_eq!(next(&mut session).await, LiveEvent::SpeechStarted);
    assert!(conn.silent_for(Duration::from_millis(100)).await);
    // Typed text takes a new frame along, then asks for a reply.
    session
        .tx
        .send(ClientMsg::Video(vec![0xFF, 0xD8, 3]))
        .await
        .unwrap();
    session
        .tx
        .send(ClientMsg::Text("what is this?".into()))
        .await
        .unwrap();
    assert!(conn.recv().await["item"]["content"][0]["image_url"].is_string());
    assert_eq!(
        conn.recv().await["item"]["content"][0]["text"],
        "what is this?"
    );
    assert_eq!(conn.recv().await, json!({ "type": "response.create" }));
}

#[tokio::test]
async fn tool_results_and_screenshots_go_in_before_the_next_reply() {
    let mut server = MockServer::start().await;
    let c = cfg(&server);
    let (mut session, mut conn, _) = start(&mut server, c).await;
    conn.send(json!({ "type": "response.created", "response": { "id": "r1" } }))
        .await;
    call(&mut conn, &mut session, "r1", "call_1").await;
    let mut r = result("call_1", Scheduling::WhenIdle);
    r.attachments = vec![Attachment::jpeg("after.jpg", vec![0xFF, 0xD8, 7])];
    session.tx.send(ClientMsg::ToolResult(r)).await.unwrap();
    let out = conn.recv().await;
    assert_eq!(out["item"]["type"], "function_call_output");
    assert_eq!(out["item"]["call_id"], "call_1");
    assert_eq!(
        serde_json::from_str::<Value>(out["item"]["output"].as_str().unwrap()).unwrap(),
        json!({ "status": "completed" })
    );
    let shot = conn.recv().await;
    assert_eq!(
        shot["item"]["content"][0]["text"],
        "Screen after act (call_1):"
    );
    assert_eq!(shot["item"]["content"][1]["type"], "input_image");
    // The reply is still running: the next one waits for it.
    assert!(conn.silent_for(Duration::from_millis(100)).await);
    conn.send(
        json!({ "type": "response.done", "response": { "id": "r1", "status": "completed" } }),
    )
    .await;
    assert_eq!(next(&mut session).await, LiveEvent::TurnComplete);
    assert_eq!(conn.recv().await, json!({ "type": "response.create" }));
    // A second output for the same call is not sent.
    session
        .tx
        .send(ClientMsg::ToolResult(result(
            "call_1",
            Scheduling::WhenIdle,
        )))
        .await
        .unwrap();
    assert!(conn.silent_for(Duration::from_millis(100)).await);
}

#[tokio::test]
async fn scheduling_decides_when_the_model_answers_a_result() {
    let mut server = MockServer::start().await;
    let c = cfg(&server);
    let (mut session, mut conn, _) = start(&mut server, c).await;
    // Interrupt: the running reply makes way at once.
    conn.send(json!({ "type": "response.created", "response": { "id": "r1" } }))
        .await;
    call(&mut conn, &mut session, "r1", "call_1").await;
    session
        .tx
        .send(ClientMsg::ToolResult(result(
            "call_1",
            Scheduling::Interrupt,
        )))
        .await
        .unwrap();
    assert_eq!(conn.recv().await["item"]["type"], "function_call_output");
    assert_eq!(
        conn.recv().await,
        json!({ "type": "response.cancel", "response_id": "r1" })
    );
    assert_eq!(conn.recv().await, json!({ "type": "response.create" }));
    conn.send(
        json!({ "type": "response.done", "response": { "id": "r1", "status": "cancelled" } }),
    )
    .await;
    assert_eq!(next(&mut session).await, LiveEvent::TurnComplete);

    // Silent: into the context, no reply. Partial: nothing until final.
    conn.send(json!({ "type": "response.created", "response": { "id": "r2" } }))
        .await;
    call(&mut conn, &mut session, "r2", "call_2").await;
    conn.send(
        json!({ "type": "response.done", "response": { "id": "r2", "status": "completed" } }),
    )
    .await;
    assert_eq!(next(&mut session).await, LiveEvent::TurnComplete);
    let mut partial = result("call_2", Scheduling::WhenIdle);
    partial.will_continue = true;
    session
        .tx
        .send(ClientMsg::ToolResult(partial))
        .await
        .unwrap();
    session
        .tx
        .send(ClientMsg::ToolResult(result("call_2", Scheduling::Silent)))
        .await
        .unwrap();
    assert_eq!(conn.recv().await["item"]["call_id"], "call_2");
    assert!(
        conn.silent_for(Duration::from_millis(100)).await,
        "no reply asked for"
    );
}

#[tokio::test]
async fn client_turns_commit_on_activity_end_and_errors_are_survived() {
    let mut server = MockServer::start().await;
    let mut c = cfg(&server);
    c.turn_detection = TurnDetection::Client;
    let (mut session, mut conn, _) = start(&mut server, c).await;
    session
        .tx
        .send(ClientMsg::Video(vec![0xFF, 0xD8, 5]))
        .await
        .unwrap();
    session.tx.send(ClientMsg::ActivityStart).await.unwrap();
    assert_eq!(
        conn.recv().await,
        json!({ "type": "input_audio_buffer.clear" })
    );
    assert!(conn.recv().await["item"]["content"][0]["image_url"].is_string());
    session.tx.send(ClientMsg::ActivityEnd).await.unwrap();
    assert_eq!(
        conn.recv().await,
        json!({ "type": "input_audio_buffer.commit" })
    );
    assert_eq!(conn.recv().await, json!({ "type": "response.create" }));
    conn.send(
        json!({ "type": "error", "error": { "type": "invalid_request_error",
        "code": "input_audio_buffer_commit_empty", "message": "buffer too small" } }),
    )
    .await;
    assert_eq!(
        next(&mut session).await,
        LiveEvent::Error {
            message: "input_audio_buffer_commit_empty: buffer too small".into()
        }
    );
    conn.send(
        json!({ "type": "response.function_call_arguments.done", "call_id": "c9",
                      "name": "act", "arguments": "{not json" }),
    )
    .await;
    assert!(matches!(next(&mut session).await, LiveEvent::Error { .. }));
    conn.close(1000, "session expired").await;
    assert_eq!(
        next(&mut session).await,
        LiveEvent::Closed {
            code: Some(1000),
            reason: "session expired".into()
        }
    );
}

#[tokio::test]
async fn the_key_is_taken_out_of_errors_the_service_sends() {
    // During the setup.
    let mut server = MockServer::start().await;
    let backend = OpenAiRealtime::new(cfg(&server)).unwrap();
    let connecting = tokio::spawn(async move { backend.connect(&setup()).await });
    let mut conn = server.accept().await;
    conn.send(json!({ "type": "error", "error": { "code": "invalid_api_key", "message": "Incorrect API key provided: sk-test-456." } }))
        .await;
    let err = match connecting.await.unwrap() {
        Err(e) => e,
        Ok(_) => panic!("refused"),
    };
    assert_eq!(
        err.to_string(),
        "the live session setup failed: invalid_api_key: Incorrect API key provided: [key]."
    );
    // In a session.
    let c = cfg(&server);
    let (mut session, mut conn, _) = start(&mut server, c).await;
    conn.send(
        json!({ "type": "error", "error": { "message": "the key sk-test-456 is over its quota" } }),
    )
    .await;
    assert_eq!(
        next(&mut session).await,
        LiveEvent::Error {
            message: "the key [key] is over its quota".into()
        }
    );
    conn.close(1008, "revoked: sk-test-456").await;
    assert_eq!(
        next(&mut session).await,
        LiveEvent::Closed {
            code: Some(1008),
            reason: "revoked: [key]".into()
        }
    );
}

#[tokio::test]
async fn a_configured_url_with_a_query_is_refused() {
    let mut c = OpenAiConfig::new(Secret::new("sk-test-456").unwrap());
    c.url = "wss://api.openai.com/v1/realtime?api_key=sk-test-456".into();
    match OpenAiRealtime::new(c) {
        Err(LiveError::Config(m)) => assert!(!m.contains("sk-test"), "{m}"),
        Err(e) => panic!("{e:?}"),
        Ok(_) => panic!("a key in the URL"),
    }
}

#[tokio::test]
async fn a_refused_setup_is_an_error_that_never_shows_the_key() {
    let mut server = MockServer::start().await;
    let backend = OpenAiRealtime::new(cfg(&server)).unwrap();
    let connecting = tokio::spawn(async move { backend.connect(&setup()).await });
    let mut conn = server.accept().await;
    conn.send(json!({ "type": "session.created", "session": {} }))
        .await;
    let _ = conn.recv().await;
    conn.send(json!({ "type": "error", "error": { "code": "invalid_value", "message": "unknown voice" } }))
        .await;
    let err = match connecting.await.unwrap() {
        Err(e) => e,
        Ok(_) => panic!("refused"),
    };
    let shown = format!("{err} {err:?}");
    assert!(shown.contains("unknown voice"), "{shown}");
    assert!(!shown.contains("sk-test"), "{shown}");
}

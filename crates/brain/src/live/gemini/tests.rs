//! The Gemini client against a local mock of the Live API.

use super::*;
use crate::live::mock::{MockConn, MockServer, WAIT};
use crate::live::{Attachment, ToolSpec};

const PATH: &str = "/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";

fn cfg(server: &MockServer) -> GeminiConfig {
    let mut c = GeminiConfig::new(Secret::new("test-key-123").unwrap());
    c.url = server.url(PATH);
    c.connect_timeout = Duration::from_secs(5);
    c
}

fn tools() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "act".into(),
            description: "Run a micro-batch of actions on the screen.".into(),
            parameters: json!({ "type": "object", "properties": { "actions": { "type": "array" } } }),
            non_blocking: true,
        },
        ToolSpec {
            name: "observe".into(),
            description: "Read the screen's accessibility snapshot.".into(),
            parameters: json!({ "type": "object", "properties": {} }),
            non_blocking: false,
        },
    ]
}

/// A session set up against the mock; the mock's side, and the setup the
/// client sent.
async fn start(server: &mut MockServer, cfg: GeminiConfig) -> (LiveSession, MockConn, Value) {
    let backend = GeminiLive::new(cfg).unwrap();
    let connecting = tokio::spawn(async move {
        let setup = LiveSetup {
            instructions: "You drive the desktop.".into(),
            tools: tools(),
            voice: Some("Puck".into()),
        };
        backend.connect(&setup).await
    });
    let mut conn = server.accept().await;
    let setup = conn.recv().await;
    conn.send(json!({ "setupComplete": {} })).await;
    let mut session = connecting.await.unwrap().unwrap();
    assert_eq!(next(&mut session).await, LiveEvent::Ready);
    (session, conn, setup)
}

async fn next(s: &mut LiveSession) -> LiveEvent {
    tokio::time::timeout(WAIT, s.events.recv())
        .await
        .expect("an event in time")
        .expect("the session is open")
}

fn audio_part(pcm: &[i16]) -> Value {
    json!({ "serverContent": { "modelTurn": { "parts": [{ "inlineData": {
        "mimeType": "audio/pcm;rate=24000", "data": b64(&pcm_bytes(pcm)),
    } }] } } })
}

fn result(id: &str, name: &str) -> ToolResult {
    ToolResult {
        id: id.into(),
        name: name.into(),
        response: json!({ "status": "completed" }),
        attachments: Vec::new(),
        will_continue: false,
        scheduling: Scheduling::WhenIdle,
    }
}

#[tokio::test]
async fn the_setup_asks_for_voice_tools_compression_and_resumption() {
    let mut server = MockServer::start().await;
    let c = cfg(&server);
    let (session, conn, setup) = start(&mut server, c).await;
    // The key is a header, never part of the URL.
    assert_eq!(conn.header("x-goog-api-key"), Some("test-key-123"));
    assert_eq!(conn.path, PATH);
    let s = &setup["setup"];
    assert_eq!(s["model"], "models/gemini-4-live");
    let g = &s["generationConfig"];
    assert_eq!(g["responseModalities"], json!(["AUDIO"]));
    assert_eq!(g["thinkingConfig"], json!({ "thinkingLevel": "MINIMAL" }));
    assert_eq!(
        g["speechConfig"]["voiceConfig"]["prebuiltVoiceConfig"]["voiceName"],
        "Puck"
    );
    assert_eq!(
        s["systemInstruction"]["parts"][0]["text"],
        "You drive the desktop."
    );
    let decls = &s["tools"][0]["functionDeclarations"];
    assert_eq!(decls[0]["name"], "act");
    assert_eq!(decls[0]["behavior"], "NON_BLOCKING");
    assert!(decls[1].get("behavior").is_none(), "observe blocks");
    assert_eq!(
        s["contextWindowCompression"],
        json!({ "triggerTokens": "25000", "slidingWindow": { "targetTokens": "12500" } })
    );
    assert_eq!(s["proactivity"], json!({ "proactiveVideo": true }));
    let rt = &s["realtimeInputConfig"];
    assert_eq!(
        rt["turnCoverage"],
        "TURN_INCLUDES_AUDIO_ACTIVITY_AND_ALL_VIDEO"
    );
    assert_eq!(rt["activityHandling"], "START_OF_ACTIVITY_INTERRUPTS");
    assert_eq!(
        rt["automaticActivityDetection"],
        json!({ "disabled": false })
    );
    assert_eq!(s["inputAudioTranscription"], json!({}));
    assert_eq!(s["outputAudioTranscription"], json!({}));
    assert_eq!(s["sessionResumption"], json!({}));
    session.close().await;
}

#[test]
fn background_reasoning_and_client_detection_are_set_up_as_asked() {
    let mut c = GeminiConfig::new(Secret::new("k").unwrap());
    c.thinking = ThinkingLevel::Low;
    c.activity = ActivityDetection::Client;
    c.compression = None;
    c.proactive_video = false;
    let s = &setup_message(&c, &LiveSetup::default(), Some("h-7"))["setup"];
    assert_eq!(
        s["generationConfig"]["thinkingConfig"]["thinkingLevel"],
        "LOW"
    );
    assert_eq!(
        s["realtimeInputConfig"]["automaticActivityDetection"],
        json!({ "disabled": true })
    );
    assert_eq!(s["sessionResumption"], json!({ "handle": "h-7" }));
    for absent in ["contextWindowCompression", "proactivity", "tools"] {
        assert!(s.get(absent).is_none(), "{absent}");
    }
    assert!(s["generationConfig"].get("speechConfig").is_none());
}

#[test]
fn impossible_configurations_are_refused() {
    let base = || GeminiConfig::new(Secret::new("k").unwrap());
    let mut c = base();
    c.turn_coverage = TurnCoverage::OnlyActivity;
    assert!(
        matches!(GeminiLive::new(c), Err(LiveError::Config(_))),
        "proactive video"
    );
    let mut c = base();
    c.compression = Some(Compression {
        trigger_tokens: 10_000,
        target_tokens: 20_000,
    });
    assert!(GeminiLive::new(c).is_err());
    let mut c = base();
    c.idle_close = Duration::from_secs(130);
    assert!(GeminiLive::new(c).is_err());
    assert!(GeminiLive::new(base()).is_ok());
}

#[tokio::test]
async fn speech_streams_both_ways_with_transcripts_and_usage() {
    let mut server = MockServer::start().await;
    let c = cfg(&server);
    let (mut session, mut conn, _) = start(&mut server, c).await;
    session
        .tx
        .send(ClientMsg::Audio(vec![1, -2, 300]))
        .await
        .unwrap();
    let m = conn.recv().await;
    let audio = &m["realtimeInput"]["audio"];
    assert_eq!(audio["mimeType"], "audio/pcm;rate=16000");
    assert_eq!(
        unb64(audio["data"].as_str().unwrap()).unwrap(),
        pcm_bytes(&[1, -2, 300])
    );
    // One frame a second: the second of two back-to-back frames is dropped.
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
    session.tx.send(ClientMsg::AudioEnd).await.unwrap();
    let m = conn.recv().await;
    assert_eq!(m["realtimeInput"]["video"]["mimeType"], "image/jpeg");
    assert_eq!(
        unb64(m["realtimeInput"]["video"]["data"].as_str().unwrap()).unwrap(),
        [0xFF, 0xD8, 1]
    );
    assert_eq!(
        conn.recv().await,
        json!({ "realtimeInput": { "audioStreamEnd": true } })
    );

    // The reply, partly in binary frames as the service sends them.
    conn.send_binary(
        json!({ "serverContent": { "inputTranscription": { "text": "open my inbox" } } }),
    )
    .await;
    let mut part = audio_part(&[5, 6, 7]);
    part["serverContent"]["outputTranscription"] = json!({ "text": "Opening" });
    part["serverContent"]["interactionStatus"] = json!("IN_PROGRESS");
    conn.send_binary(part).await;
    conn.send(json!({ "serverContent": { "generationComplete": true } }))
        .await;
    conn.send(json!({
        "serverContent": { "turnComplete": true, "interactionStatus": "IDLE" },
        "usageMetadata": { "promptTokenCount": 900, "responseTokenCount": 40,
                           "totalTokenCount": 940, "cachedContentTokenCount": 512 },
    }))
    .await;
    let want = [
        LiveEvent::InputTranscript {
            text: "open my inbox".into(),
            interim: false,
            words: vec![],
        },
        LiveEvent::Audio {
            turn: 1,
            pcm: vec![5, 6, 7],
        },
        LiveEvent::OutputTranscript {
            turn: 1,
            text: "Opening".into(),
        },
        LiveEvent::Status(InteractionStatus::InProgress),
        LiveEvent::GenerationComplete,
        LiveEvent::Status(InteractionStatus::Idle),
        LiveEvent::TurnComplete,
        LiveEvent::Usage(Usage {
            input_tokens: 900,
            output_tokens: 40,
            cached_tokens: 512,
            total_tokens: 940,
        }),
    ];
    for w in want {
        assert_eq!(next(&mut session).await, w);
    }
    // The next reply is the next turn.
    conn.send(audio_part(&[9])).await;
    assert_eq!(
        next(&mut session).await,
        LiveEvent::Audio {
            turn: 2,
            pcm: vec![9]
        }
    );
}

#[tokio::test]
async fn tool_results_carry_the_masked_screenshot_in_parts() {
    let mut server = MockServer::start().await;
    let c = cfg(&server);
    let (mut session, mut conn, _) = start(&mut server, c).await;
    conn.send(json!({ "toolCall": { "functionCalls": [
        { "id": "c1", "name": "act", "args": { "actions": [{ "op": "press", "target": { "label": "Send" } }] } },
        { "id": "c2", "name": "observe" },
    ] } }))
    .await;
    let LiveEvent::ToolCall(call) = next(&mut session).await else {
        panic!("a tool call")
    };
    assert_eq!((call.id.as_str(), call.name.as_str()), ("c1", "act"));
    assert_eq!(call.args["actions"][0]["op"], "press");
    let LiveEvent::ToolCall(observe) = next(&mut session).await else {
        panic!("a tool call")
    };
    assert_eq!(observe.args, json!({}), "no args is an empty object");

    let mut r = result("c1", "act");
    r.response = json!({ "status": "completed", "ax": "s7:3 [button] \"Sent\"" });
    r.attachments = vec![Attachment::jpeg(
        "after-c1.jpg",
        vec![0xFF, 0xD8, 0xFF, 0xE0],
    )];
    session.tx.send(ClientMsg::ToolResult(r)).await.unwrap();
    let m = conn.recv().await;
    let fr = &m["toolResponse"]["functionResponses"][0];
    assert_eq!(
        (fr["id"].as_str(), fr["name"].as_str()),
        (Some("c1"), Some("act"))
    );
    assert_eq!(fr["response"]["status"], "completed");
    assert_eq!(fr["response"]["ax"], "s7:3 [button] \"Sent\"");
    assert_eq!(fr["response"]["image"], json!({ "$ref": "after-c1.jpg" }));
    let part = &fr["parts"][0]["inlineData"];
    assert_eq!(part["mimeType"], "image/jpeg");
    assert_eq!(part["displayName"], "after-c1.jpg");
    assert_eq!(
        unb64(part["data"].as_str().unwrap()).unwrap(),
        [0xFF, 0xD8, 0xFF, 0xE0]
    );
    assert_eq!(fr["scheduling"], "WHEN_IDLE", "non-blocking at MINIMAL");
    assert!(fr.get("willContinue").is_none());

    // A blocking call's result is not scheduled; a non-object result is
    // wrapped.
    let mut r = result("c2", "observe");
    r.response = json!("s8: 12 elements");
    session.tx.send(ClientMsg::ToolResult(r)).await.unwrap();
    let fr = conn.recv().await["toolResponse"]["functionResponses"][0].clone();
    assert_eq!(fr["response"], json!({ "result": "s8: 12 elements" }));
    assert!(fr.get("scheduling").is_none());
    assert!(fr.get("parts").is_none());

    // c1 is answered: a second result for it is not sent.
    session
        .tx
        .send(ClientMsg::ToolResult(result("c1", "act")))
        .await
        .unwrap();
    session
        .tx
        .send(ClientMsg::Text("sync".into()))
        .await
        .unwrap();
    assert_eq!(
        conn.recv().await,
        json!({ "realtimeInput": { "text": "sync" } })
    );
}

#[test]
fn above_minimal_thinking_results_are_not_scheduled() {
    let mut r = result("c", "act");
    r.will_continue = true;
    r.attachments = vec![
        Attachment::jpeg("a.jpg", vec![1]),
        Attachment::jpeg("b.jpg", vec![2]),
    ];
    let fr = &tool_response(&r, false)["toolResponse"]["functionResponses"][0];
    assert!(fr.get("scheduling").is_none());
    assert_eq!(fr["willContinue"], true);
    assert_eq!(
        fr["response"]["images"],
        json!([{ "$ref": "a.jpg" }, { "$ref": "b.jpg" }])
    );
    assert_eq!(fr["parts"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn a_cancelled_non_blocking_call_gets_no_result() {
    let mut server = MockServer::start().await;
    let c = cfg(&server);
    let (mut session, mut conn, _) = start(&mut server, c).await;
    conn.send(json!({ "toolCall": { "functionCalls": [
        { "id": "a", "name": "act", "args": {} },
        { "id": "b", "name": "act", "args": {} },
    ] } }))
    .await;
    for id in ["a", "b"] {
        let LiveEvent::ToolCall(c) = next(&mut session).await else {
            panic!("a tool call")
        };
        assert_eq!(c.id, id);
    }
    // The user spoke over it: the service cancels "a".
    conn.send(json!({ "toolCallCancellation": { "ids": ["a"] } }))
        .await;
    assert_eq!(
        next(&mut session).await,
        LiveEvent::ToolCancelled {
            ids: vec!["a".into()]
        }
    );
    session
        .tx
        .send(ClientMsg::ToolResult(result("a", "act")))
        .await
        .unwrap();
    session
        .tx
        .send(ClientMsg::ToolResult(result("b", "act")))
        .await
        .unwrap();
    let m = conn.recv().await;
    assert_eq!(
        m["toolResponse"]["functionResponses"][0]["id"], "b",
        "a's result was dropped"
    );
}

#[tokio::test]
async fn go_away_moves_to_a_new_connection_with_the_latest_handle() {
    let mut server = MockServer::start().await;
    let c = cfg(&server);
    let (mut session, mut conn1, _) = start(&mut server, c).await;
    for (h, resumable) in [("h-1", true), ("h-2", true), ("h-x", false)] {
        conn1
            .send(json!({ "sessionResumptionUpdate": { "newHandle": h, "resumable": resumable } }))
            .await;
    }
    // The model is idle, so the move happens now rather than in 50 s.
    conn1.send(json!({ "goAway": { "timeLeft": "50s" } })).await;
    let mut conn2 = server.accept().await;
    let setup = conn2.recv().await;
    assert_eq!(
        setup["setup"]["sessionResumption"],
        json!({ "handle": "h-2" })
    );
    assert_eq!(conn2.header("x-goog-api-key"), Some("test-key-123"));
    assert_eq!(conn1.closed_by_client().await.map(|c| c.0), Some(1000));
    conn2.send(json!({ "setupComplete": {} })).await;
    assert_eq!(
        next(&mut session).await,
        LiveEvent::Reconnected { resumed: true }
    );
    session
        .tx
        .send(ClientMsg::Text("still there?".into()))
        .await
        .unwrap();
    assert_eq!(
        conn2.recv().await,
        json!({ "realtimeInput": { "text": "still there?" } })
    );
}

#[tokio::test]
async fn mid_reply_the_move_waits_for_the_turn_to_end() {
    let mut server = MockServer::start().await;
    let c = cfg(&server);
    let (mut session, mut conn1, _) = start(&mut server, c).await;
    conn1
        .send(json!({ "sessionResumptionUpdate": { "newHandle": "h-1", "resumable": true } }))
        .await;
    conn1.send(audio_part(&[1])).await;
    conn1.send(json!({ "goAway": { "timeLeft": "30s" } })).await;
    conn1.send(audio_part(&[2])).await;
    assert_eq!(
        next(&mut session).await,
        LiveEvent::Audio {
            turn: 1,
            pcm: vec![1]
        }
    );
    assert_eq!(
        next(&mut session).await,
        LiveEvent::Audio {
            turn: 1,
            pcm: vec![2]
        }
    );
    assert!(
        !server.connects_within(Duration::from_millis(200)).await,
        "the reply is not cut off"
    );
    conn1
        .send(json!({ "serverContent": { "turnComplete": true } }))
        .await;
    assert_eq!(next(&mut session).await, LiveEvent::TurnComplete);
    let mut conn2 = server.accept().await;
    assert_eq!(
        conn2.recv().await["setup"]["sessionResumption"]["handle"],
        "h-1"
    );
}

#[tokio::test]
async fn a_dropped_connection_resumes_the_conversation() {
    let mut server = MockServer::start().await;
    let c = cfg(&server);
    let (mut session, mut conn1, _) = start(&mut server, c).await;
    conn1
        .send(json!({ "sessionResumptionUpdate": { "newHandle": "h-9", "resumable": true } }))
        .await;
    conn1.close(1011, "internal error").await;
    let mut conn2 = server.accept().await;
    assert_eq!(
        conn2.recv().await["setup"]["sessionResumption"]["handle"],
        "h-9"
    );
    conn2.send(json!({ "setupComplete": {} })).await;
    assert_eq!(
        next(&mut session).await,
        LiveEvent::Reconnected { resumed: true }
    );
}

#[tokio::test]
async fn a_refused_key_ends_the_session_without_retrying() {
    let mut server = MockServer::start().await;
    let c = cfg(&server);
    let (mut session, mut conn, _) = start(&mut server, c).await;
    conn.close(1008, "API key not valid. Please pass a valid API key.")
        .await;
    assert_eq!(
        next(&mut session).await,
        LiveEvent::Closed {
            code: Some(1008),
            reason: "API key not valid. Please pass a valid API key.".into()
        }
    );
    assert!(!server.connects_within(Duration::from_millis(300)).await);
}

#[tokio::test]
async fn a_refused_handshake_reports_the_status_but_never_the_key() {
    let server = MockServer::refusing(403, "permission denied").await;
    let err = match GeminiLive::new(cfg(&server))
        .unwrap()
        .connect(&LiveSetup::default())
        .await
    {
        Err(e) => e,
        Ok(_) => panic!("refused"),
    };
    assert!(
        matches!(err, LiveError::Rejected { status: 403, .. }),
        "{err:?}"
    );
    let shown = format!("{err} {err:?}");
    assert!(shown.contains("permission denied"));
    assert!(!shown.contains("test-key"), "{shown}");
}

#[tokio::test]
async fn the_key_is_taken_out_of_whatever_the_service_says() {
    async fn refusal(body: &str) -> String {
        let server = MockServer::refusing(400, body).await;
        match GeminiLive::new(cfg(&server))
            .unwrap()
            .connect(&LiveSetup::default())
            .await
        {
            Err(LiveError::Rejected { status: 400, body }) => body,
            Err(e) => panic!("{e:?}"),
            Ok(_) => panic!("refused"),
        }
    }
    assert_eq!(
        refusal("API key test-key-123 is not valid").await,
        "API key [key] is not valid"
    );
    // A key across the cut is taken out before the body is cut.
    let body = refusal(&format!("{}test-key-123 is not valid", "x".repeat(396))).await;
    assert_eq!(body.chars().count(), 400);
    assert!(!body.contains("test"), "{body}");

    // A session that is closed with a reason quoting it.
    let mut server = MockServer::start().await;
    let c = cfg(&server);
    let (mut session, mut conn, _) = start(&mut server, c).await;
    conn.close(1008, "API key test-key-123 is not valid").await;
    assert_eq!(
        next(&mut session).await,
        LiveEvent::Closed {
            code: Some(1008),
            reason: "API key [key] is not valid".into()
        }
    );
}

#[tokio::test]
async fn what_comes_before_the_setup_is_bounded_and_the_setups_message_is_read() {
    let mut server = MockServer::start().await;
    let c = cfg(&server);
    let backend = GeminiLive::new(c.clone()).unwrap();
    let connecting = tokio::spawn(async move {
        let setup = LiveSetup {
            instructions: "You drive the desktop.".into(),
            tools: tools(),
            voice: None,
        };
        backend.connect(&setup).await
    });
    let mut conn = server.accept().await;
    conn.recv().await;
    // A service that talks on and on, and never says it is set up.
    for i in 0..=MAX_EARLY {
        conn.send(
            json!({ "serverContent": { "outputTranscription": { "text": format!("{i} ") } } }),
        )
        .await;
    }
    let refused = connecting.await.unwrap().err().expect("refused");
    assert!(
        matches!(refused, LiveError::Protocol(ref m) if m.contains("before the setup completed")),
        "{refused}"
    );

    // What `setupComplete`'s own message carries is read.
    let backend = GeminiLive::new(c).unwrap();
    let connecting = tokio::spawn(async move {
        let setup = LiveSetup {
            instructions: "You drive the desktop.".into(),
            tools: tools(),
            voice: None,
        };
        backend.connect(&setup).await
    });
    let mut conn = server.accept().await;
    conn.recv().await;
    conn.send(json!({
        "setupComplete": {},
        "usageMetadata": { "promptTokenCount": 300, "totalTokenCount": 300 },
    }))
    .await;
    let mut session = connecting.await.unwrap().unwrap();
    assert_eq!(next(&mut session).await, LiveEvent::Ready);
    assert!(
        matches!(next(&mut session).await, LiveEvent::Usage(u) if u.input_tokens == 300),
        "the usage that came with the setup"
    );
}

#[tokio::test]
async fn a_quiet_session_closes_itself_and_resumes_on_input() {
    let mut server = MockServer::start().await;
    let mut c = cfg(&server);
    c.idle_close = Duration::from_millis(200);
    let (mut session, mut conn1, _) = start(&mut server, c).await;
    conn1
        .send(json!({ "sessionResumptionUpdate": { "newHandle": "h-idle", "resumable": true } }))
        .await;
    assert_eq!(conn1.closed_by_client().await, Some((1000, "idle".into())));
    assert_eq!(next(&mut session).await, LiveEvent::Dormant);
    session.tx.send(ClientMsg::Audio(vec![1, 2])).await.unwrap();
    let mut conn2 = server.accept().await;
    assert_eq!(
        conn2.recv().await["setup"]["sessionResumption"]["handle"],
        "h-idle"
    );
    conn2.send(json!({ "setupComplete": {} })).await;
    assert_eq!(
        next(&mut session).await,
        LiveEvent::Reconnected { resumed: true }
    );
    assert!(
        conn2.recv().await["realtimeInput"]["audio"].is_object(),
        "the input that woke it is delivered"
    );
}

/// An actor that has not connected, for what it would send.
fn actor(activity: ActivityDetection) -> Actor {
    let mut c = GeminiConfig::new(Secret::new("test-key-123").unwrap());
    c.activity = activity;
    let (tx, _) = mpsc::channel(1);
    let setup = LiveSetup {
        instructions: String::new(),
        tools: tools(),
        voice: None,
    };
    Actor::new(
        Arc::new(c),
        Arc::new(setup),
        EventTx {
            tx,
            redact: Redact::new(None),
        },
    )
}

#[test]
fn only_what_goes_on_the_wire_is_input() {
    let now = Instant::now();
    let mut a = actor(ActivityDetection::default());
    assert!(a.sends(&ClientMsg::Audio(vec![1]), now));
    assert!(a.sends(&ClientMsg::Text("hi".into()), now));
    // The service detects speech itself: an interrupt only hushes.
    let interrupt = ClientMsg::Interrupt { played_ms: None };
    assert!(!a.sends(&interrupt, now));
    assert_eq!(a.encode(interrupt, now), None);
    // A result for a call the model never made, or no longer waits for.
    assert!(!a.sends(&ClientMsg::ToolResult(result("c1", "act")), now));
    a.pending.insert("c1".into());
    assert!(a.sends(&ClientMsg::ToolResult(result("c1", "act")), now));
    assert!(
        a.encode(ClientMsg::ToolResult(result("c1", "act")), now)
            .is_some()
    );
    assert!(
        !a.sends(&ClientMsg::ToolResult(result("c1", "act")), now),
        "answered"
    );
    // At most a frame a second.
    assert!(a.encode(ClientMsg::Video(vec![1]), now).is_some());
    let soon = now + Duration::from_millis(500);
    assert!(!a.sends(&ClientMsg::Video(vec![2]), soon));
    assert_eq!(a.encode(ClientMsg::Video(vec![2]), soon), None);
    assert!(a.sends(&ClientMsg::Video(vec![3]), now + Duration::from_secs(1)));
    // With the client's own detection, an interrupt starts the user's turn.
    let a = actor(ActivityDetection::Client);
    assert!(a.sends(&ClientMsg::Interrupt { played_ms: None }, now));
}

#[tokio::test]
async fn what_never_goes_on_the_wire_keeps_no_connection_open_and_wakes_none() {
    let mut server = MockServer::start().await;
    let mut c = cfg(&server);
    c.idle_close = Duration::from_millis(200);
    let (mut session, mut conn, _) = start(&mut server, c).await;
    conn.send(json!({ "sessionResumptionUpdate": { "newHandle": "h1", "resumable": true } }))
        .await;
    // Interrupts the service never hears of, and results for a call it
    // never made, keep coming, faster than the idle close: they are no
    // input.
    let tx = session.tx.clone();
    let (stop, mut stopped) = tokio::sync::oneshot::channel::<()>();
    let noise = tokio::spawn(async move {
        let mut every = tokio::time::interval(Duration::from_millis(20));
        loop {
            tokio::select! {
                _ = &mut stopped => break,
                _ = every.tick() => {
                    let _ = tx.send(ClientMsg::Interrupt { played_ms: None }).await;
                    let _ = tx.send(ClientMsg::ToolResult(result("never-made", "act"))).await;
                }
            }
        }
    });
    assert_eq!(conn.closed_by_client().await, Some((1000, "idle".into())));
    assert_eq!(next(&mut session).await, LiveEvent::Dormant);
    let _ = stop.send(());
    noise.await.unwrap();
    // Nor do they wake it: the client handles its messages in order, and
    // a reconnect for either would hold up its close.
    let tx = &session.tx;
    tx.send(ClientMsg::Interrupt { played_ms: None })
        .await
        .unwrap();
    tx.send(ClientMsg::ToolResult(result("never-made", "act")))
        .await
        .unwrap();
    session.tx.send(ClientMsg::Close).await.unwrap();
    assert_eq!(
        next(&mut session).await,
        LiveEvent::Closed {
            code: Some(1000),
            reason: "closed by the client".into()
        }
    );
}

#[tokio::test]
async fn a_local_interrupt_drops_the_rest_of_the_reply() {
    let mut server = MockServer::start().await;
    let c = cfg(&server);
    let (mut session, mut conn, _) = start(&mut server, c).await;
    conn.send(audio_part(&[1])).await;
    assert_eq!(
        next(&mut session).await,
        LiveEvent::Audio {
            turn: 1,
            pcm: vec![1]
        }
    );
    session
        .tx
        .send(ClientMsg::Interrupt {
            played_ms: Some(40),
        })
        .await
        .unwrap();
    // Commands go in order: once "sync" arrives, the interrupt is in.
    session
        .tx
        .send(ClientMsg::Text("sync".into()))
        .await
        .unwrap();
    assert_eq!(
        conn.recv().await,
        json!({ "realtimeInput": { "text": "sync" } })
    );
    let mut rest = audio_part(&[2]);
    rest["serverContent"]["outputTranscription"] = json!({ "text": "and then" });
    conn.send(rest).await;
    conn.send(json!({ "serverContent": { "turnComplete": true } }))
        .await;
    assert_eq!(
        next(&mut session).await,
        LiveEvent::TurnComplete,
        "the rest was dropped"
    );
    conn.send(audio_part(&[3])).await;
    assert_eq!(
        next(&mut session).await,
        LiveEvent::Audio {
            turn: 2,
            pcm: vec![3]
        }
    );
    // The service's own interruption is passed on.
    conn.send(json!({ "serverContent": { "interrupted": true } }))
        .await;
    assert_eq!(next(&mut session).await, LiveEvent::Interrupted);
}

#[tokio::test]
async fn with_client_detection_an_interrupt_starts_activity() {
    let mut server = MockServer::start().await;
    let mut c = cfg(&server);
    c.activity = ActivityDetection::Client;
    let (session, mut conn, _) = start(&mut server, c).await;
    session
        .tx
        .send(ClientMsg::Interrupt { played_ms: None })
        .await
        .unwrap();
    assert_eq!(
        conn.recv().await,
        json!({ "realtimeInput": { "activityStart": {} } })
    );
    session.tx.send(ClientMsg::ActivityEnd).await.unwrap();
    assert_eq!(
        conn.recv().await,
        json!({ "realtimeInput": { "activityEnd": {} } })
    );
}

#[test]
fn server_messages_parse_in_order_and_strictly() {
    assert_eq!(duration("50s"), Some(Duration::from_secs(50)));
    assert_eq!(duration("1.5s"), Some(Duration::from_millis(1500)));
    assert_eq!(duration("-1s"), None);
    assert_eq!(duration("50"), None);
    assert!(matches!(
        parse(&json!({ "toolCall": { "functionCalls": [{ "name": "act" }] } })),
        Err(LiveError::Protocol(_))
    ));
    assert!(matches!(
        parse(
            &json!({ "serverContent": { "modelTurn": { "parts": [{ "inlineData": {
            "mimeType": "audio/pcm;rate=24000", "data": "%%%" } }] } } })
        ),
        Err(LiveError::Protocol(_))
    ));
    assert_eq!(
        parse(&json!({ "goAway": { "timeLeft": "10s" }, "sessionResumptionUpdate": { "newHandle": "" } }))
            .unwrap(),
        [
            Inbound::GoAway(Duration::from_secs(10)),
            Inbound::Resumption {
                handle: None,
                resumable: false
            }
        ]
    );
    assert!(parse(&json!({ "somethingNew": {} })).unwrap().is_empty());
}

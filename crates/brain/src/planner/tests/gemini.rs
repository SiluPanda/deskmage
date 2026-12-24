//! Gemini `streamGenerateContent`, against the mock.

use deskmage_core::secret::Secret;

use super::super::gemini::{GeminiPlanner, GeminiPlannerConfig};
use super::*;

const KEY: &str = "AIza-test-gemini";

fn gemini(server: &MockHttp, model: &str) -> GeminiPlanner {
    let mut c = GeminiPlannerConfig::new(model, Secret::new(KEY).unwrap());
    c.url = server.url("/v1beta");
    c.thinking_level = Some("LOW".into());
    GeminiPlanner::new(c).unwrap()
}

fn parts(parts: Value, finish: Option<&str>) -> String {
    let mut cand = json!({ "content": { "role": "model", "parts": parts }, "index": 0 });
    if let Some(f) = finish {
        cand["finishReason"] = json!(f);
    }
    sse(&json!({ "candidates": [cand], "modelVersion": "gemini-test-001" }))
}

#[tokio::test]
async fn gemini_streams_a_plan_and_keeps_its_thought_signature() {
    let mut server = MockHttp::start().await;
    let planner = gemini(&server, "models/gemini-test");
    let mut req = request();
    let (reply, (seen, mut s)) = exchange(&mut server, planner.plan(&req), async |r| {
        streamed(r, "text/event-stream").await
    })
    .await;
    assert_eq!(
        seen.path,
        "/v1beta/models/gemini-test:streamGenerateContent?alt=sse"
    );
    assert_eq!(seen.header("x-goog-api-key"), Some(KEY));
    assert!(!seen.path.contains(KEY));
    let b = &seen.body;
    assert_eq!(
        b["systemInstruction"],
        json!({ "parts": [{ "text": "You plan." }] })
    );
    assert_eq!(
        b["generationConfig"],
        json!({ "maxOutputTokens": 1024, "thinkingConfig": { "thinkingLevel": "LOW" } })
    );
    let c = &b["contents"];
    assert_eq!(c[0]["parts"][1]["inlineData"]["mimeType"], "image/jpeg");
    assert_eq!(
        c[1],
        json!({ "role": "model", "parts": [{ "text": "{\"op\": \"observe\"}" }] })
    );

    s.send(&parts(json!([{ "text": "{\"op\": \"open_app\", " }]), None))
        .await;
    s.send(&parts(
        json!([{ "text": "thinking aloud", "thought": true }]),
        None,
    ))
    .await;
    s.send(&parts(
        json!([{ "text": "\"name\": \"Mail\"}\n", "thoughtSignature": "sig-g" }]),
        None,
    ))
    .await;
    s.send(&sse(&json!({
        "candidates": [{ "content": { "role": "model", "parts": [{ "text": "" }] }, "finishReason": "STOP", "index": 0 }],
        "usageMetadata": { "promptTokenCount": 700, "candidatesTokenCount": 20, "thoughtsTokenCount": 30,
                           "cachedContentTokenCount": 600, "totalTokenCount": 750 } })))
        .await;
    s.end().await;
    let (all, out) = read_all(reply.unwrap()).await;
    assert_eq!(
        all, "{\"op\": \"open_app\", \"name\": \"Mail\"}\n",
        "thought summaries are not plan text"
    );
    let out = out.unwrap();
    assert_eq!(out.stop, StopReason::Done);
    assert_eq!(
        out.usage,
        Usage {
            input_tokens: 700,
            output_tokens: 50,
            cached_tokens: 600,
            total_tokens: 750,
        }
    );
    let native = out.reply.native.clone().unwrap();
    assert_eq!(
        native.content,
        json!([{ "text": "{\"op\": \"open_app\", \"name\": \"Mail\"}\n", "thoughtSignature": "sig-g" }])
    );

    // The same model gets its signature back; another gets plain text.
    req.turns.push(Turn::Assistant(out.reply));
    req.turns.push(Turn::user("next"));
    assert_eq!(
        planner.body(&req).unwrap()["contents"][3]["parts"][0]["thoughtSignature"],
        "sig-g"
    );
    let other = gemini(&server, "gemini-other");
    assert!(
        other.body(&req).unwrap()["contents"][3]["parts"][0]
            .get("thoughtSignature")
            .is_none()
    );
}

#[tokio::test]
async fn blocked_and_failed_requests_say_why() {
    let mut server = MockHttp::start().await;
    let planner = gemini(&server, "gemini-test");
    let req = request();
    for (events, want) in [
        (
            vec![parts(json!([{ "text": "" }]), Some("SAFETY"))],
            Some("safety"),
        ),
        (
            vec![sse(
                &json!({ "promptFeedback": { "blockReason": "PROHIBITED_CONTENT" } }),
            )],
            Some("prohibited_content"),
        ),
        (
            vec![parts(json!([{ "text": "{" }]), Some("MAX_TOKENS"))],
            None,
        ),
    ] {
        let (reply, mut s) = exchange(&mut server, planner.plan(&req), async |r| {
            r.stream(200, "text/event-stream").await
        })
        .await;
        for e in &events {
            s.send(e).await;
        }
        s.end().await;
        let out = read_all(reply.unwrap()).await.1.unwrap();
        match want {
            Some(cat) => assert_eq!(
                out.stop,
                StopReason::Refused {
                    category: Some(cat.into())
                }
            ),
            None => assert_eq!(out.stop, StopReason::MaxTokens),
        }
        assert_eq!(out.reply.native, None, "only finished replies are replayed");
    }
    let (reply, ()) = exchange(&mut server, planner.plan(&req), async |r| {
        let body = json!({ "error": { "code": 400, "message": "API key not valid. Please pass a valid API key.",
                                      "status": "INVALID_ARGUMENT" } });
        r.respond(400, &[], "application/json", &body.to_string()).await
    })
    .await;
    match reply {
        Err(PlannerError::Status {
            status: 400,
            message,
            ..
        }) => {
            assert!(message.starts_with("API key not valid"));
            assert!(!message.contains(KEY));
        }
        Err(e) => panic!("{e:?}"),
        Ok(_) => panic!("refused"),
    }
}

#[test]
fn model_names_cannot_reach_into_the_path() {
    let key = || Secret::new(KEY).unwrap();
    for bad in ["", "../files", "gemini?alt=json", "a/b"] {
        assert!(
            GeminiPlanner::new(GeminiPlannerConfig::new(bad, key())).is_err(),
            "{bad}"
        );
    }
}

//! Claude through the official SDK, against the mock.

use deskmage_core::secret::Secret;

use super::super::anthropic::{AnthropicConfig, AnthropicPlanner, redact_for};
use super::*;

const KEY: &str = "sk-ant-test-789";

fn claude(server: &MockHttp) -> AnthropicPlanner {
    AnthropicPlanner::new(AnthropicConfig {
        key: Some(Secret::new(KEY).unwrap()),
        base_url: Some(server.url("")),
        max_retries: 0,
        ..AnthropicConfig::default()
    })
    .unwrap()
}

fn start(model: &str) -> String {
    named(
        "message_start",
        &json!({ "type": "message_start", "message": {
            "id": "msg_1", "type": "message", "role": "assistant", "content": [], "model": model,
            "stop_reason": null, "stop_sequence": null,
            "usage": { "input_tokens": 20, "cache_read_input_tokens": 1000,
                       "cache_creation_input_tokens": 30, "output_tokens": 1 } } }),
    )
}

fn block(index: u32, block: Value) -> String {
    named(
        "content_block_start",
        &json!({ "type": "content_block_start", "index": index, "content_block": block }),
    )
}

fn delta(index: u32, delta: Value) -> String {
    named(
        "content_block_delta",
        &json!({ "type": "content_block_delta", "index": index, "delta": delta }),
    )
}

fn stop(index: u32) -> String {
    named(
        "content_block_stop",
        &json!({ "type": "content_block_stop", "index": index }),
    )
}

fn text(index: u32, t: &str) -> String {
    delta(index, json!({ "type": "text_delta", "text": t }))
}

fn thinking(index: u32, signature: &str) -> String {
    [
        block(
            index,
            json!({ "type": "thinking", "thinking": "", "signature": "" }),
        ),
        delta(index, json!({ "type": "thinking_delta", "thinking": "" })),
        delta(
            index,
            json!({ "type": "signature_delta", "signature": signature }),
        ),
        stop(index),
    ]
    .concat()
}

fn end(reason: &str, details: Value) -> String {
    [
        named(
            "message_delta",
            &json!({ "type": "message_delta",
                     "delta": { "stop_reason": reason, "stop_sequence": null, "stop_details": details },
                     "usage": { "output_tokens": 15 } }),
        ),
        named("message_stop", &json!({ "type": "message_stop" })),
    ]
    .concat()
}

#[tokio::test]
async fn claude_streams_a_plan_with_caching_thinking_and_fallbacks() {
    let mut server = MockHttp::start().await;
    let planner = claude(&server);
    let req = request();
    let (reply, (seen, mut s)) = exchange(&mut server, planner.plan(&req), async |r| {
        streamed(r, "text/event-stream").await
    })
    .await;
    assert!(seen.path.starts_with("/v1/messages"), "{}", seen.path);
    let auth = [seen.header("x-api-key"), seen.header("authorization")];
    assert!(
        auth.contains(&Some(KEY)) || auth.contains(&Some(&format!("Bearer {KEY}"))),
        "{:?}",
        seen.headers
    );
    assert!(!seen.path.contains(KEY));
    assert!(
        seen.header("anthropic-beta")
            .is_some_and(|b| b.contains("server-side-fallback-2026-07-01")),
        "{:?}",
        seen.headers
    );
    let b = &seen.body;
    assert_eq!(b["model"], "claude-opus-5-5");
    assert_eq!(b["max_tokens"], 1024);
    assert_eq!(b["stream"], true);
    assert_eq!(b["system"], "You plan.");
    assert_eq!(b["cache_control"], json!({ "type": "ephemeral" }));
    assert_eq!(b["thinking"], json!({ "type": "adaptive" }));
    assert_eq!(b["output_config"], json!({ "effort": "medium" }));
    assert_eq!(b["fallbacks"], "default");
    let m = &b["messages"];
    assert_eq!(m.as_array().unwrap().len(), 3);
    assert_eq!(
        m[0]["content"][0],
        json!({ "type": "text", "text": "open the Q4 deck" })
    );
    assert_eq!(m[0]["content"][1]["source"]["media_type"], "image/jpeg");
    assert_eq!(m[0]["content"][1]["source"]["data"], b64(&jpeg().data));
    assert_eq!(m[1]["role"], "assistant");

    let mut reply = reply.unwrap();
    s.send(&start("claude-opus-5-5")).await;
    s.send(&thinking(0, "sig-1")).await;
    s.send(&block(1, json!({ "type": "text", "text": "" })))
        .await;
    s.send(&named("ping", &json!({ "type": "ping" }))).await;
    s.send(&text(1, "{\"op\": \"open_app\", ")).await;
    // The first piece of text is out before the reply is.
    assert_eq!(
        tokio::time::timeout(WAIT, reply.text.recv())
            .await
            .unwrap()
            .as_deref(),
        Some("{\"op\": \"open_app\", ")
    );
    s.send(&text(1, "\"name\": \"Keynote\"}\n")).await;
    s.send(&stop(1)).await;
    s.send(&end("end_turn", Value::Null)).await;
    s.end().await;
    let (rest, out) = read_all(reply).await;
    assert_eq!(rest, "\"name\": \"Keynote\"}\n");
    let out = out.unwrap();
    assert_eq!(out.stop, StopReason::Done);
    assert_eq!(out.model, "claude-opus-5-5");
    assert_eq!(
        out.reply.text,
        "{\"op\": \"open_app\", \"name\": \"Keynote\"}\n"
    );
    assert_eq!(
        out.usage,
        Usage {
            input_tokens: 1050,
            output_tokens: 15,
            cached_tokens: 1000,
            total_tokens: 1065,
        }
    );
    // The reasoning is kept, signature and all, to go back next turn.
    let native = out.reply.native.unwrap();
    assert_eq!(native.provider, "anthropic");
    assert_eq!(native.content[0]["type"], "thinking");
    assert_eq!(native.content[0]["signature"], "sig-1");
    assert_eq!(native.content[1]["type"], "text");
}

#[tokio::test]
async fn after_a_fallback_the_plan_continues_and_goes_back_as_the_api_requires() {
    let mut server = MockHttp::start().await;
    let planner = claude(&server);
    let mut req = request();
    let (reply, mut s) = exchange(&mut server, planner.plan(&req), async |r| {
        r.stream(200, "text/event-stream").await
    })
    .await;
    s.send(&start("claude-opus-5-5")).await;
    s.send(&thinking(0, "sig-a")).await;
    s.send(&block(1, json!({ "type": "text", "text": "" })))
        .await;
    s.send(&text(1, "{\"op\": \"obs")).await;
    s.send(&stop(1)).await;
    s.send(&block(
        2,
        json!({ "type": "fallback", "from": { "model": "claude-opus-5-5" },
                "to": { "model": "claude-opus-4-8" }, "trigger": { "type": "refusal", "category": "cyber" } }),
    ))
    .await;
    s.send(&stop(2)).await;
    s.send(&thinking(3, "sig-b")).await;
    s.send(&block(4, json!({ "type": "text", "text": "" })))
        .await;
    s.send(&text(4, "erve\"}\n")).await;
    s.send(&stop(4)).await;
    s.send(&end("end_turn", Value::Null)).await;
    s.end().await;
    let (all, out) = read_all(reply.unwrap()).await;
    assert_eq!(
        all, "{\"op\": \"observe\"}\n",
        "the fallback model continued the text"
    );
    let out = out.unwrap();
    assert_eq!(out.stop, StopReason::Done);

    // Next turn: the reply goes back without the reasoning from before
    // the fallback, and with the marker where it was.
    req.turns.push(Turn::Assistant(out.reply));
    req.turns.push(Turn::user("next"));
    let (_reply, seen) = exchange(&mut server, planner.plan(&req), async |r| {
        let body = r.body.clone();
        r.respond(500, &[], "application/json", "{}").await;
        body
    })
    .await;
    let back = &seen["messages"][3]["content"];
    let types: Vec<&str> = back
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["type"].as_str().unwrap())
        .collect();
    assert_eq!(types, ["text", "fallback", "thinking", "text"], "{back}");
    assert_eq!(back[2]["signature"], "sig-b");
}

#[tokio::test]
async fn a_declined_reply_is_reported_and_never_replayed() {
    let mut server = MockHttp::start().await;
    let planner = claude(&server);
    let req = request();
    let (reply, mut s) = exchange(&mut server, planner.plan(&req), async |r| {
        r.stream(200, "text/event-stream").await
    })
    .await;
    s.send(&start("claude-opus-5-5")).await;
    s.send(&end(
        "refusal",
        json!({ "type": "refusal", "category": "cyber", "explanation": null }),
    ))
    .await;
    s.end().await;
    let (all, out) = read_all(reply.unwrap()).await;
    assert_eq!(all, "");
    let out = out.unwrap();
    assert_eq!(
        out.stop,
        StopReason::Refused {
            category: Some("cyber".into())
        }
    );
    assert_eq!(out.reply.native, None);
}

#[tokio::test]
async fn a_refused_key_is_an_error_that_never_shows_the_key() {
    let mut server = MockHttp::start().await;
    let planner = claude(&server);
    let req = request();
    let (reply, ()) = exchange(&mut server, planner.plan(&req), async |r| {
        let body = json!({ "type": "error", "error": { "type": "authentication_error", "message": "invalid x-api-key" } });
        r.respond(401, &[], "application/json", &body.to_string()).await
    })
    .await;
    let err = match reply {
        Err(e) => e,
        Ok(_) => panic!("refused"),
    };
    assert!(
        matches!(err, PlannerError::Status { status: 401, .. }),
        "{err:?}"
    );
    let shown = format!("{err} {err:?}");
    assert!(shown.contains("invalid x-api-key"), "{shown}");
    assert!(!shown.contains(KEY), "{shown}");
}

#[tokio::test]
async fn a_rate_limit_reports_when_to_retry() {
    let mut server = MockHttp::start().await;
    let planner = claude(&server);
    let req = request();
    let (reply, ()) = exchange(&mut server, planner.plan(&req), async |r| {
        let body = json!({ "type": "error", "error": { "type": "rate_limit_error", "message": "Rate limited" } });
        r.respond(429, &[("retry-after", "3")], "application/json", &body.to_string())
            .await
    })
    .await;
    match reply {
        Err(PlannerError::Status {
            status: 429,
            retry_after,
            ..
        }) => assert_eq!(retry_after, Some(Duration::from_secs(3))),
        Err(e) => panic!("{e:?}"),
        Ok(_) => panic!("rate limited"),
    }
}

#[tokio::test]
async fn an_overload_in_the_stream_ends_the_reply_with_an_error() {
    let mut server = MockHttp::start().await;
    let planner = claude(&server);
    let req = request();
    let (reply, mut s) = exchange(&mut server, planner.plan(&req), async |r| {
        r.stream(200, "text/event-stream").await
    })
    .await;
    s.send(&start("claude-opus-5-5")).await;
    s.send(&named(
        "error",
        &json!({ "type": "error", "error": { "type": "overloaded_error", "message": "Overloaded" } }),
    ))
    .await;
    s.end().await;
    let (_, out) = read_all(reply.unwrap()).await;
    assert!(matches!(out, Err(PlannerError::Stream(_))), "{out:?}");
}

#[test]
fn without_a_key_the_credentials_the_sdk_signs_in_with_are_taken_out() {
    let env = |var: &str| match var {
        "ANTHROPIC_API_KEY" => Some("sk-ant-env".to_string()),
        "ANTHROPIC_AUTH_TOKEN" => Some(" tok-env\n".to_string()),
        _ => None,
    };
    assert_eq!(
        redact_for(None, env).text("bad key sk-ant-env, bad token tok-env".into()),
        "bad key [key], bad token [key]"
    );
    // With a key, the SDK signs in with that alone.
    let own = Secret::new("sk-ant-own").unwrap();
    assert_eq!(
        redact_for(Some(&own), env).text("sk-ant-own".into()),
        "[key]"
    );
    assert_eq!(
        redact_for(None, |_| Some("  ".to_string())).text("a  b".into()),
        "a  b",
        "a blank variable is no key"
    );
}

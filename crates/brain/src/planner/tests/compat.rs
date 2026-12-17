//! OpenAI-compatible Chat Completions servers, against the mock.

use opendive_core::secret::Secret;

use super::super::compat::{CompatConfig, CompatPlanner};
use super::super::http::Timeouts;
use super::*;

fn chunk(delta: Value, finish: Value) -> String {
    sse(&json!({ "id": "c1", "model": "deepseek-test",
                 "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }] }))
}

#[tokio::test]
async fn a_compatible_server_streams_a_plan_and_skips_reasoning() {
    let mut server = MockHttp::start().await;
    let cfg = CompatConfig::new(
        server.url("/v1"),
        "deepseek-test",
        Some(Secret::new("sk-ds-1").unwrap()),
    );
    assert_eq!(
        cfg.timeouts,
        Timeouts::LOCAL,
        "a server on this machine may be loading"
    );
    let planner = CompatPlanner::new(cfg).unwrap();
    let req = request();
    let (reply, (seen, mut s)) = exchange(&mut server, planner.plan(&req), async |r| {
        streamed(r, "text/event-stream").await
    })
    .await;
    assert_eq!(seen.path, "/v1/chat/completions");
    assert_eq!(seen.header("authorization"), Some("Bearer sk-ds-1"));
    let b = &seen.body;
    assert_eq!(b["stream"], true);
    assert_eq!(b["stream_options"], json!({ "include_usage": true }));
    assert_eq!(b["max_tokens"], 1024);
    let m = &b["messages"];
    assert_eq!(m[0], json!({ "role": "system", "content": "You plan." }));
    assert_eq!(
        m[1]["content"][0],
        json!({ "type": "text", "text": "open the Q4 deck" })
    );
    assert_eq!(
        m[1]["content"][1]["image_url"]["url"],
        format!("data:image/jpeg;base64,{}", b64(&jpeg().data))
    );
    assert_eq!(
        m[3],
        json!({ "role": "user", "content": "it is in Downloads" }),
        "text-only turns are strings"
    );

    s.send(&chunk(
        json!({ "role": "assistant", "reasoning_content": "The user wants…" }),
        Value::Null,
    ))
    .await;
    s.send(&chunk(
        json!({ "content": "{\"op\": \"observe\"}" }),
        Value::Null,
    ))
    .await;
    s.send(&chunk(json!({ "content": "\n" }), json!("stop")))
        .await;
    s.send(&sse(&json!({ "id": "c1", "choices": [], "usage": {
        "prompt_tokens": 300, "completion_tokens": 9, "total_tokens": 309,
        "prompt_cache_hit_tokens": 256 } })))
        .await;
    s.send("data: [DONE]\n\n").await;
    s.end().await;
    let (all, out) = read_all(reply.unwrap()).await;
    assert_eq!(all, "{\"op\": \"observe\"}\n");
    let out = out.unwrap();
    assert_eq!(out.stop, StopReason::Done);
    assert_eq!(out.model, "deepseek-test");
    assert_eq!(out.usage.cached_tokens, 256);
    assert_eq!(out.usage.total_tokens, 309);
}

#[tokio::test]
async fn endings_with_and_without_done_and_errors_mid_stream() {
    let mut server = MockHttp::start().await;
    let planner = CompatPlanner::new(CompatConfig::new(server.url("/v1"), "m", None)).unwrap();
    let req = request();
    let cases: [(Vec<String>, Result<StopReason, &str>); 4] = [
        (
            vec![chunk(json!({ "content": "x" }), json!("length"))],
            Ok(StopReason::MaxTokens),
        ),
        (
            vec![chunk(json!({ "content": "x" }), Value::Null)],
            Err("ended early"),
        ),
        (
            vec![sse(
                &json!({ "error": { "message": "upstream timed out", "code": 502 } }),
            )],
            Err("upstream timed out"),
        ),
        (vec!["data: not json\n\n".into()], Err("not JSON")),
    ];
    for (events, want) in cases {
        let (reply, (seen, mut s)) = exchange(&mut server, planner.plan(&req), async |r| {
            streamed(r, "text/event-stream").await
        })
        .await;
        assert_eq!(seen.header("authorization"), None, "no key, no header");
        for e in &events {
            s.send(e).await;
        }
        s.end().await;
        let (_, out) = read_all(reply.unwrap()).await;
        match (out, want) {
            (Ok(o), Ok(stop)) => assert_eq!(o.stop, stop),
            (Err(e), Err(msg)) => assert!(e.to_string().contains(msg), "{e}"),
            (got, want) => panic!("{got:?} vs {want:?}"),
        }
    }
}

#[tokio::test]
async fn a_server_that_quotes_the_key_never_gets_it_into_an_error() {
    const KEY: &str = "sk-quoted-by-the-server-42";
    let mut server = MockHttp::start().await;
    let cfg = CompatConfig::new(server.url("/v1"), "m", Some(Secret::new(KEY).unwrap()));
    let planner = CompatPlanner::new(cfg).unwrap();
    let req = request();
    let (reply, ()) = exchange(&mut server, planner.plan(&req), async |r| {
        let body = json!({ "error": { "message": format!("Invalid key {KEY} for this org") } });
        r.respond(401, &[], "application/json", &body.to_string())
            .await
    })
    .await;
    let shown = format!("{:?}", reply.err().unwrap());
    assert!(shown.contains("Invalid key [key] for this org"), "{shown}");
    assert!(!shown.contains(KEY), "{shown}");

    let (reply, mut s) = exchange(&mut server, planner.plan(&req), async |r| {
        r.stream(200, "text/event-stream").await
    })
    .await;
    s.send(&sse(
        &json!({ "error": { "message": format!("quota exceeded for {KEY}") } }),
    ))
    .await;
    s.end().await;
    let (_, out) = read_all(reply.unwrap()).await;
    assert_eq!(
        out,
        Err(PlannerError::Stream("quota exceeded for [key]".into()))
    );
}

#[tokio::test]
async fn a_server_that_drops_the_connection_mid_reply_is_an_error() {
    let mut server = MockHttp::start().await;
    let planner = CompatPlanner::new(CompatConfig::new(server.url("/v1"), "m", None)).unwrap();
    let req = request();
    let (reply, mut s) = exchange(&mut server, planner.plan(&req), async |r| {
        r.stream(200, "text/event-stream").await
    })
    .await;
    s.send(&chunk(json!({ "content": "{\"op\"" }), Value::Null))
        .await;
    s.cut().await;
    let (all, out) = read_all(reply.unwrap()).await;
    assert_eq!(all, "{\"op\"");
    assert!(matches!(out, Err(PlannerError::Stream(_))), "{out:?}");
}

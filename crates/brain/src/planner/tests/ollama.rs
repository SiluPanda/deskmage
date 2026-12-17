//! A local Ollama server, against the mock.

use super::super::ollama::{OllamaConfig, OllamaPlanner};
use super::*;

fn line(v: Value) -> String {
    format!("{v}\n")
}

#[tokio::test]
async fn ollama_streams_a_plan_as_json_lines() {
    let mut server = MockHttp::start().await;
    let mut cfg = OllamaConfig::new("qwen3-vl:8b");
    cfg.url = server.url("");
    cfg.think = Some(false);
    cfg.keep_alive = Some("30m".into());
    cfg.num_ctx = Some(16384);
    let planner = OllamaPlanner::new(cfg).unwrap();
    let req = request();
    let (reply, (seen, mut s)) = exchange(&mut server, planner.plan(&req), async |r| {
        streamed(r, "application/x-ndjson").await
    })
    .await;
    assert_eq!(seen.path, "/api/chat");
    let b = &seen.body;
    assert_eq!(b["model"], "qwen3-vl:8b");
    assert_eq!(b["stream"], true);
    assert_eq!(b["think"], false);
    assert_eq!(b["keep_alive"], "30m");
    assert_eq!(
        b["options"],
        json!({ "num_predict": 1024, "num_ctx": 16384 })
    );
    let m = &b["messages"];
    assert_eq!(m[0], json!({ "role": "system", "content": "You plan." }));
    assert_eq!(
        m[1],
        json!({ "role": "user", "content": "open the Q4 deck", "images": [b64(&jpeg().data)] })
    );
    assert_eq!(
        m[2],
        json!({ "role": "assistant", "content": "{\"op\": \"observe\"}" })
    );

    let piece = |t: &str| {
        line(
            json!({ "model": "qwen3-vl:8b", "message": { "role": "assistant", "content": t }, "done": false }),
        )
    };
    // A line split across chunks.
    let first = piece("{\"op\": \"observe\"}");
    s.send(&first[..10]).await;
    s.send(&first[10..]).await;
    s.send(&piece("\n{\"op\": \"key\", \"combo\":")).await;
    s.send(&line(json!({ "model": "qwen3-vl:8b", "message": { "role": "assistant", "content": "" },
                         "done": true, "done_reason": "length", "prompt_eval_count": 410, "eval_count": 64 })))
        .await;
    s.end().await;
    let (all, out) = read_all(reply.unwrap()).await;
    assert_eq!(all, "{\"op\": \"observe\"}\n{\"op\": \"key\", \"combo\":");
    let out = out.unwrap();
    assert_eq!(out.stop, StopReason::MaxTokens);
    assert_eq!(out.usage.input_tokens, 410);
    assert_eq!(out.usage.output_tokens, 64);
}

#[tokio::test]
async fn ollama_errors_come_through_as_they_are() {
    let mut server = MockHttp::start().await;
    let mut cfg = OllamaConfig::new("missing");
    cfg.url = server.url("");
    let planner = OllamaPlanner::new(cfg).unwrap();
    let req = request();
    let (reply, ()) = exchange(&mut server, planner.plan(&req), async |r| {
        r.respond(
            404,
            &[],
            "application/json",
            r#"{"error":"model 'missing' not found"}"#,
        )
        .await
    })
    .await;
    assert!(
        matches!(&reply, Err(PlannerError::Status { status: 404, message, .. }) if message == "model 'missing' not found"),
        "{:?}",
        reply.err()
    );
    let (reply, mut s) = exchange(&mut server, planner.plan(&req), async |r| {
        r.stream(200, "application/x-ndjson").await
    })
    .await;
    s.send(&line(json!({ "error": "out of memory" }))).await;
    s.end().await;
    let (_, out) = read_all(reply.unwrap()).await;
    assert_eq!(out, Err(PlannerError::Stream("out of memory".into())));
}

#[test]
fn a_remote_ollama_needs_https() {
    let mut cfg = OllamaConfig::new("m");
    cfg.url = "http://192.168.1.50:11434".into();
    assert!(matches!(
        OllamaPlanner::new(cfg),
        Err(PlannerError::Config(_))
    ));
}

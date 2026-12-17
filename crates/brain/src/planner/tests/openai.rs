//! The OpenAI Responses API, against the mock.

use opendive_core::secret::Secret;

use super::super::openai::{OpenAiPlanner, OpenAiPlannerConfig};
use super::*;

const KEY: &str = "sk-test-openai-1";

fn gpt(server: &MockHttp, effort: Option<&str>) -> OpenAiPlanner {
    let mut c = OpenAiPlannerConfig::new("gpt-test", Secret::new(KEY).unwrap());
    c.url = server.url("/v1");
    c.reasoning_effort = effort.map(str::to_string);
    OpenAiPlanner::new(c).unwrap()
}

fn ev(v: Value) -> String {
    named(v["type"].as_str().unwrap(), &v)
}

fn text(t: &str) -> String {
    ev(
        json!({ "type": "response.output_text.delta", "item_id": "msg_1", "output_index": 0,
               "content_index": 0, "delta": t }),
    )
}

fn usage() -> Value {
    json!({ "input_tokens": 900, "input_tokens_details": { "cached_tokens": 512 },
            "output_tokens": 40, "output_tokens_details": { "reasoning_tokens": 10 },
            "total_tokens": 940 })
}

#[tokio::test]
async fn gpt_streams_a_plan_from_the_responses_api() {
    let mut server = MockHttp::start().await;
    let planner = gpt(&server, Some("low"));
    let req = request();
    let (reply, (seen, mut s)) = exchange(&mut server, planner.plan(&req), async |r| {
        streamed(r, "text/event-stream").await
    })
    .await;
    assert_eq!(seen.path, "/v1/responses");
    assert_eq!(
        seen.header("authorization"),
        Some(&*format!("Bearer {KEY}"))
    );
    let b = &seen.body;
    assert_eq!(b["model"], "gpt-test");
    assert_eq!(b["instructions"], "You plan.");
    assert_eq!(b["stream"], true);
    assert_eq!(b["store"], false);
    assert_eq!(b["max_output_tokens"], 1024);
    assert_eq!(b["reasoning"], json!({ "effort": "low" }));
    let input = &b["input"];
    assert_eq!(
        input[0]["content"][0],
        json!({ "type": "input_text", "text": "open the Q4 deck" })
    );
    assert_eq!(
        input[0]["content"][1]["image_url"],
        format!("data:image/jpeg;base64,{}", b64(&jpeg().data))
    );
    assert_eq!(
        input[1],
        json!({ "role": "assistant", "content": "{\"op\": \"observe\"}" })
    );
    assert_eq!(
        input[2],
        json!({ "role": "user", "content": "it is in Downloads" })
    );

    s.send(&ev(json!({ "type": "response.created", "response": { "id": "resp_1", "status": "in_progress" } })))
        .await;
    s.send(&text("{\"op\": \"open_app\",")).await;
    s.send(&text(" \"name\": \"Finder\"}\n")).await;
    s.send(&ev(json!({ "type": "response.completed", "response": {
        "id": "resp_1", "model": "gpt-test-2026", "status": "completed", "usage": usage() } })))
        .await;
    s.end().await;
    let (all, out) = read_all(reply.unwrap()).await;
    assert_eq!(all, "{\"op\": \"open_app\", \"name\": \"Finder\"}\n");
    let out = out.unwrap();
    assert_eq!(out.stop, StopReason::Done);
    assert_eq!(out.model, "gpt-test-2026");
    assert_eq!(
        out.usage,
        Usage {
            input_tokens: 900,
            output_tokens: 40,
            cached_tokens: 512,
            total_tokens: 940,
        }
    );
}

#[tokio::test]
async fn cut_short_declined_and_failed_replies_say_so() {
    let mut server = MockHttp::start().await;
    let planner = gpt(&server, None);
    let req = request();
    let cases = [
        (
            vec![
                text("{\"op\": "),
                ev(json!({ "type": "response.incomplete", "response": {
                    "status": "incomplete", "incomplete_details": { "reason": "max_output_tokens" }, "usage": usage() } })),
            ],
            Ok(StopReason::MaxTokens),
        ),
        (
            vec![
                ev(json!({ "type": "response.refusal.delta", "delta": "I can't help with that." })),
                ev(
                    json!({ "type": "response.completed", "response": { "status": "completed", "usage": usage() } }),
                ),
            ],
            Ok(StopReason::Refused { category: None }),
        ),
        (
            vec![ev(json!({ "type": "response.failed", "response": {
                "status": "failed", "error": { "code": "server_error", "message": "boom" } } }))],
            Err("boom"),
        ),
        (
            vec![ev(
                json!({ "type": "error", "code": "rate_limit_exceeded", "message": "slow down" }),
            )],
            Err("slow down"),
        ),
        (vec![text("{\"op\"")], Err("ended early")),
    ];
    for (events, want) in cases {
        let (reply, mut s) = exchange(&mut server, planner.plan(&req), async |r| {
            r.stream(200, "text/event-stream").await
        })
        .await;
        assert!(seen_no_reasoning(&planner, &req));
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

fn seen_no_reasoning(planner: &OpenAiPlanner, req: &PlanRequest) -> bool {
    planner.body(req).unwrap().get("reasoning").is_none()
}

#[tokio::test]
async fn a_rate_limit_reports_when_to_retry() {
    let mut server = MockHttp::start().await;
    let planner = gpt(&server, None);
    let req = request();
    let (reply, ()) = exchange(&mut server, planner.plan(&req), async |r| {
        let body = json!({ "error": { "message": "Rate limit reached", "type": "requests" } });
        r.respond(
            429,
            &[("retry-after", "2")],
            "application/json",
            &body.to_string(),
        )
        .await
    })
    .await;
    match reply {
        Err(PlannerError::Status {
            status,
            message,
            retry_after,
        }) => {
            assert_eq!(status, 429);
            assert_eq!(message, "Rate limit reached");
            assert_eq!(retry_after, Some(Duration::from_secs(2)));
        }
        Err(e) => panic!("{e:?}"),
        Ok(_) => panic!("rate limited"),
    }
}

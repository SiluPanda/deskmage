//! Planner tests against local mock providers: no keys, no network.

use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::compat::{CompatConfig, CompatPlanner};
use super::mock::{MockHttp, MockRequest, MockStream, WAIT};
use super::*;
pub(super) use crate::live::b64;

mod anthropic;
mod compat;
mod gemini;
mod ollama;
mod openai;

pub(super) fn jpeg() -> Attachment {
    Attachment::jpeg("screen.jpg", vec![0xFF, 0xD8, 0xFF, 1, 2, 3])
}

/// A user turn with a screenshot, an earlier reply, and a follow-up.
pub(super) fn request() -> PlanRequest {
    PlanRequest {
        system: "You plan.".into(),
        turns: vec![
            Turn::User(vec![
                Part::Text("open the Q4 deck".into()),
                Part::Image(jpeg()),
            ]),
            Turn::Assistant(Reply {
                text: "{\"op\": \"observe\"}".into(),
                native: None,
            }),
            Turn::user("it is in Downloads"),
        ],
        max_tokens: 1024,
        task: None,
        grammar: None,
    }
}

pub(super) fn sse(data: &Value) -> String {
    format!("data: {data}\n\n")
}

pub(super) fn named(event: &str, data: &Value) -> String {
    format!("event: {event}\ndata: {data}\n\n")
}

/// All the text, and the outcome.
pub(super) async fn read_all(reply: PlanReply) -> (String, Result<PlanOutcome, PlannerError>) {
    let PlanReply {
        mut text,
        outcome,
        guard,
    } = reply;
    let mut all = String::new();
    while let Some(t) = tokio::time::timeout(WAIT, text.recv())
        .await
        .expect("text in time")
    {
        all.push_str(&t);
    }
    let out = tokio::time::timeout(WAIT, outcome)
        .await
        .expect("an outcome in time")
        .expect("the task reports");
    drop(guard);
    (all, out)
}

/// Run a plan request against the server, which answers with `answer`.
pub(super) async fn exchange<T>(
    server: &mut MockHttp,
    plan: PlanFuture<'_>,
    answer: impl AsyncFnOnce(MockRequest) -> T,
) -> (Result<PlanReply, PlannerError>, T) {
    let serve = async {
        let r = server.request().await;
        answer(r).await
    };
    tokio::join!(plan, serve)
}

/// The request's path, headers and body, and a stream answering it.
pub(super) async fn streamed(r: MockRequest, content_type: &str) -> (Seen, MockStream) {
    let seen = Seen {
        path: r.path.clone(),
        headers: r.headers.clone(),
        body: r.body.clone(),
    };
    (seen, r.stream(200, content_type).await)
}

pub(super) struct Seen {
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Value,
}

impl Seen {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

fn compat(server: &MockHttp) -> CompatPlanner {
    CompatPlanner::new(CompatConfig::new(server.url("/v1"), "local-model", None)).unwrap()
}

#[test]
fn the_conversation_is_tidied_and_checked() {
    let mut req = request();
    req.turns
        .insert(1, Turn::User(vec![Part::Text("  ".into())]));
    req.turns.insert(2, Turn::user("quickly"));
    req.turns.push(Turn::Assistant(Reply::default()));
    req.turns.push(Turn::Assistant(Reply {
        text: " ".into(),
        native: Some(Native {
            provider: "anthropic",
            model: "m".into(),
            content: json!([{ "type": "thinking", "thinking": "", "signature": "s" }]),
        }),
    }));
    req.turns.push(Turn::user("thanks"));
    let c = conversation(&req).unwrap();
    assert_eq!(c.len(), 3, "{c:?}");
    let Turn::User(first) = &c[0] else { panic!() };
    assert_eq!(first.len(), 3, "the follow-up joins the first turn");
    let Turn::User(last) = &c[2] else { panic!() };
    assert_eq!(joined_text(last), "it is in Downloads\n\nthanks");

    let only_reply = PlanRequest {
        turns: vec![Turn::Assistant(Reply {
            text: "x".into(),
            native: None,
        })],
        ..request()
    };
    assert!(matches!(
        conversation(&only_reply),
        Err(PlannerError::Config(_))
    ));
    let ends_with_reply = PlanRequest {
        turns: vec![
            Turn::user("a"),
            Turn::Assistant(Reply {
                text: "b".into(),
                native: None,
            }),
        ],
        ..request()
    };
    assert!(matches!(
        conversation(&ends_with_reply),
        Err(PlannerError::Config(_))
    ));
    let empty = PlanRequest {
        turns: Vec::new(),
        ..request()
    };
    assert!(conversation(&empty).is_err());
}

fn delta(text: &str) -> Value {
    json!({ "choices": [{ "index": 0, "delta": { "content": text }, "finish_reason": null }] })
}

fn finish(reason: &str) -> Value {
    json!({ "choices": [{ "index": 0, "delta": {}, "finish_reason": reason }] })
}

#[tokio::test]
async fn a_reply_that_never_stops_is_cut_at_its_cap() {
    let piece = "y".repeat(64 * 1024);
    let reply = spawn_reply(
        std::time::Instant::now(),
        http::Redact::new(None),
        move |mut sink| async move {
            // A server that streams on and on (here: twice the cap); an
            // adapter stops when the sink refuses more, and says nobody
            // was reading.
            for _ in 0..2 * MAX_REPLY / piece.len() {
                if !sink.push(&piece).await {
                    return Ok(sink.outcome(
                        StopReason::Abandoned,
                        Usage::default(),
                        "m".into(),
                        None,
                    ));
                }
            }
            Ok(sink.outcome(StopReason::Done, Usage::default(), "m".into(), None))
        },
    );
    let out = reply.finish().await.unwrap();
    assert_eq!(out.stop, StopReason::MaxTokens, "cut short, not abandoned");
    assert!(out.reply.text.len() <= MAX_REPLY);
    assert!(out.reply.text.len() > MAX_REPLY - 64 * 1024);
}

#[tokio::test]
async fn actions_run_while_the_plan_is_still_streaming() {
    let mut server = MockHttp::start().await;
    let planner = compat(&server);
    let req = request();
    let (tx, mut actions) = mpsc::channel(8);
    let mut notes = Vec::new();
    let turn = stream_plan(&planner, &req, tx, |n| notes.push(n));
    let script = async {
        let r = server.request().await;
        let mut s = r.stream(200, "text/event-stream").await;
        s.send(&sse(&delta(
            "Opening the deck.\n{\"op\": \"open_app\", \"name\": \"Keynote\"}\n",
        )))
        .await;
        // The first action is with the runner before the plan is finished.
        let first = tokio::time::timeout(WAIT, actions.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.op_name(), "open_app");
        s.send(&sse(&delta("{\"op\": \"key\", \"com"))).await;
        s.send(&sse(&delta("bo\": \"cmd+o\"}\n"))).await;
        s.send(&sse(&finish("stop"))).await;
        s.send("data: [DONE]\n\n").await;
        s.end().await;
        let second = tokio::time::timeout(WAIT, actions.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second.op_name(), "key");
    };
    let (turn, ()) = tokio::join!(turn, script);
    let turn = turn.unwrap();
    assert_eq!(turn.accepted, 2);
    assert_eq!(turn.outcome.stop, StopReason::Done);
    assert!(turn.outcome.first_text.is_some());
    assert_eq!(notes, ["Opening the deck."]);
}

#[tokio::test]
async fn an_invalid_plan_stops_the_model_too() {
    let mut server = MockHttp::start().await;
    let planner = compat(&server);
    let req = request();
    let (tx, _actions) = mpsc::channel(8);
    let turn = stream_plan(&planner, &req, tx, |_| {});
    let script = async {
        let r = server.request().await;
        let mut s = r.stream(200, "text/event-stream").await;
        s.send(&sse(&delta("{\"op\": \"fly\"}\n"))).await;
        s.closed_by_client(WAIT).await
    };
    let (turn, closed) = tokio::join!(turn, script);
    assert!(matches!(turn, Err(TurnError::Plan(_))), "{turn:?}");
    assert!(closed, "the request was cancelled");
}

#[tokio::test]
async fn a_declined_plan_is_not_taken_for_a_finished_one() {
    let mut server = MockHttp::start().await;
    let planner = compat(&server);
    let req = request();
    let (tx, _actions) = mpsc::channel(8);
    let turn = stream_plan(&planner, &req, tx, |_| {});
    let script = async {
        let r = server.request().await;
        let mut s = r.stream(200, "text/event-stream").await;
        s.send(&sse(&delta("{\"op\": \"observe\"}\n"))).await;
        s.send(&sse(&finish("content_filter"))).await;
        s.send("data: [DONE]\n\n").await;
        s.end().await;
    };
    let (turn, ()) = tokio::join!(turn, script);
    match turn {
        Err(TurnError::Refused { accepted, outcome }) => {
            assert_eq!(accepted, 1);
            assert_eq!(
                outcome.stop,
                StopReason::Refused {
                    category: Some("content_filter".into())
                }
            );
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn dropping_a_reply_cancels_its_request() {
    let mut server = MockHttp::start().await;
    let planner = compat(&server);
    let req = request();
    let (reply, mut s) = exchange(&mut server, planner.plan(&req), async |r| {
        r.stream(200, "text/event-stream").await
    })
    .await;
    let mut reply = reply.unwrap();
    s.send(&sse(&delta("{\"op\":"))).await;
    assert_eq!(
        tokio::time::timeout(WAIT, reply.text.recv())
            .await
            .unwrap()
            .as_deref(),
        Some("{\"op\":")
    );
    // Barge-in: the user spoke, the plan is dropped.
    drop(reply);
    assert!(
        s.closed_by_client(WAIT).await,
        "the provider stops generating"
    );
}

/// Only llama.cpp's server knows what to do with a grammar, and it answers
/// such a question without the add-on, if it has one.
#[test]
fn a_grammar_goes_only_to_our_own_server() {
    let req = PlanRequest {
        grammar: Some(Grammar::Answer("root ::= \"yes\"".into())),
        ..request()
    };
    let body = |grammars: bool, add_on: bool, req: &PlanRequest| {
        let mut cfg = CompatConfig::new("http://127.0.0.1:9/v1", "m", None);
        (cfg.grammars, cfg.add_on) = (grammars, add_on);
        let body = CompatPlanner::new(cfg).unwrap().body(req).unwrap();
        (body["grammar"].clone(), body["lora"].clone())
    };
    let without = json!([{ "id": 0, "scale": 0.0 }]);
    assert_eq!(body(false, false, &req), (Value::Null, Value::Null));
    assert_eq!(
        body(true, false, &req),
        (json!("root ::= \"yes\""), Value::Null)
    );
    assert_eq!(body(true, true, &req), (json!("root ::= \"yes\""), without));
    // It has learned to write steps, and every other question is one for it.
    let steps = PlanRequest {
        grammar: Some(Grammar::Steps("root ::= \"wait\"".into())),
        ..request()
    };
    assert_eq!(
        body(true, true, &steps),
        (json!("root ::= \"wait\""), Value::Null)
    );
    assert_eq!(body(false, false, &steps), (Value::Null, Value::Null));
    assert_eq!(body(true, true, &request()), (Value::Null, Value::Null));
}

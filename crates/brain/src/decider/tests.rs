use std::sync::Arc;

use deskmage_core::decide::{Choice, DecideError, Decider, Question, QuestionKind};
use deskmage_core::geometry::Rect;
use deskmage_core::privacy::{MaskedFrame, PixelFormat, RawFrame, SecureFieldMask};
use deskmage_core::secret::Secret;
use serde_json::{Value, json};

use super::*;
use crate::live::unb64;
use crate::planner::mock::{MockHttp, MockRequest};

fn question() -> Question {
    Question {
        kind: QuestionKind::Done,
        context: "Goal: save the note.\nThe last step pressed Save.".into(),
        instructions: "Was the note saved?".into(),
        choices: vec![
            Choice::new("yes", "Yes, it was saved"),
            Choice::new("no", "No"),
            Choice::new("unsure", ""),
        ],
    }
}

/// A white 40×20 frame with its left half a secure field.
fn frame() -> MaskedFrame {
    let raw = RawFrame::new(
        40,
        20,
        40,
        PixelFormat::Luma8,
        vec![255; 800],
        Rect::new(0.0, 0.0, 40.0, 20.0),
    )
    .unwrap();
    let mut mask = SecureFieldMask::new();
    mask.add(Rect::new(0.0, 0.0, 20.0, 20.0));
    mask.apply(raw)
}

/// The JPEG in a data URL, decoded: is its left half black and its right
/// half white?
fn masked_left_half(data_url: &str) -> bool {
    let jpeg = unb64(data_url.strip_prefix("data:image/jpeg;base64,").unwrap()).unwrap();
    let mut d = jpeg_decoder::Decoder::new(&jpeg[..]);
    let px = d.decode().unwrap();
    let ch = px.len() / 800;
    let at = |x: usize, y: usize| px[(y * 40 + x) * ch];
    at(5, 10) < 30 && at(35, 10) > 220
}

fn logprobs(top: &[(&str, f64)]) -> String {
    let top: Vec<Value> = top
        .iter()
        .map(|(t, l)| json!({ "token": t, "logprob": l, "bytes": t.as_bytes() }))
        .collect();
    json!({
        "model": "qwen3.5-2b-q8",
        "choices": [{
            "message": { "role": "assistant", "content": top[0]["token"] },
            "logprobs": { "content": [{
                "token": top[0]["token"], "logprob": top[0]["logprob"], "top_logprobs": top
            }] }
        }]
    })
    .to_string()
}

async fn ok(req: MockRequest, body: &str) {
    req.respond(200, &[], "application/json", body).await;
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

#[test]
fn the_prompt_letters_the_answers() {
    assert_eq!(
        prompt(&question()),
        "Goal: save the note.\nThe last step pressed Save.\n\nWas the note saved?\n\
         A. Yes, it was saved\nB. No\nC. unsure\n\nAnswer with the letter only."
    );
    for (t, want) in [
        ("A", Some(0)),
        (" B", Some(1)),
        ("(C)", Some(2)),
        ("D.", Some(3)),
        ("**E**", Some(4)),
        ("a", None),
        ("AB", None),
        ("The", None),
        ("", None),
    ] {
        assert_eq!(letter_of(t), want, "{t:?}");
    }
}

#[tokio::test]
async fn a_logprob_decider_reads_every_answer_off_one_token() {
    let mut server = MockHttp::start().await;
    let mut cfg = LogprobConfig::new(server.url("/v1"), "qwen3.5-2b");
    cfg.vision = true;
    let d = Arc::new(LogprobDecider::new(cfg).unwrap());
    assert!(d.sees());
    let d2 = d.clone();
    let ask = tokio::spawn(async move { d2.decide(&question(), Some(&frame())).await });
    let req = server.request().await;
    assert_eq!(req.path, "/v1/chat/completions");
    let b = req.body.clone();
    assert_eq!(b["max_tokens"], 1, "one token: one forward pass");
    assert_eq!(b["temperature"], 0.0);
    assert_eq!(b["logprobs"], true);
    assert_eq!(b["top_logprobs"], 20);
    assert_eq!(b["chat_template_kwargs"]["enable_thinking"], false);
    assert_eq!(b["messages"][0]["role"], "system");
    let content = b["messages"][1]["content"].as_array().unwrap();
    assert_eq!(content[0]["type"], "image_url");
    assert!(masked_left_half(
        content[0]["image_url"]["url"].as_str().unwrap()
    ));
    assert_eq!(content[1]["text"], prompt(&question()));
    // " A" and "A" are both answer A; "The" is not an answer.
    ok(
        req,
        &logprobs(&[(" A", -0.5), ("A", -2.5), ("B", -1.9), ("The", -4.0)]),
    )
    .await;
    let got = ask.await.unwrap().unwrap();
    let a = (-0.5f64).exp() + (-2.5f64).exp();
    let b = (-1.9f64).exp();
    // C was not listed: it gets the most it could have had, as much as the
    // lowest listed (e^-4), which is less than the list leaves.
    let c = (-4.0f64).exp();
    assert!(1.0 - a - b - c > c);
    let total = a + b + c;
    assert!(close(got.probs[0], a / total), "{:?}", got.probs);
    assert!(close(got.probs[1], b / total) && close(got.probs[2], c / total));
    assert!(close(got.coverage.unwrap(), a + b));
    assert_eq!(got.model, "qwen3.5-2b-q8", "the server names the model");
    assert!(!got.calibrated);
}

#[tokio::test]
async fn a_text_model_gets_text_and_an_answer_that_is_no_letter_is_refused() {
    let mut server = MockHttp::start().await;
    let d = Arc::new(LogprobDecider::new(LogprobConfig::new(server.url("/v1"), "m")).unwrap());
    let ask = |d: Arc<LogprobDecider>| {
        tokio::spawn(async move { d.decide(&question(), Some(&frame())).await })
    };
    let pending = ask(d.clone());
    let req = server.request().await;
    assert!(
        req.body["messages"][1]["content"].is_string(),
        "no image for a text model"
    );
    ok(req, &logprobs(&[("The", -0.1), ("I", -2.5)])).await;
    let e = pending.await.unwrap().unwrap_err();
    assert!(
        matches!(&e, DecideError::BadAnswer(m) if m.contains("did not answer with a letter") && m.contains("\"The\"")),
        "{e}"
    );
    // Letters with little of the probability: the model wanted to talk.
    let pending = ask(d.clone());
    ok(
        server.request().await,
        &logprobs(&[("Sure", -0.2), ("A", -2.0)]),
    )
    .await;
    let e = pending.await.unwrap().unwrap_err();
    assert!(
        matches!(&e, DecideError::BadAnswer(m) if m.contains("14%")),
        "{e}"
    );
    // A server without log-probabilities.
    let pending = ask(d.clone());
    ok(
        server.request().await,
        &json!({ "choices": [{ "message": { "content": "A" } }] }).to_string(),
    )
    .await;
    let e = pending.await.unwrap().unwrap_err();
    assert!(
        matches!(&e, DecideError::Unavailable(m) if m.contains("logprobs")),
        "{e}"
    );
    // A server error.
    let pending = ask(d);
    server
        .request()
        .await
        .respond(
            503,
            &[],
            "application/json",
            r#"{"error":{"message":"Loading model"}}"#,
        )
        .await;
    let e = pending.await.unwrap().unwrap_err();
    assert_eq!(
        e,
        DecideError::Unavailable("the server answered 503: Loading model".into())
    );
}

#[tokio::test]
async fn a_key_is_sent_as_a_bearer_and_never_echoed() {
    let mut server = MockHttp::start().await;
    let mut cfg = LogprobConfig::new(server.url("/v1"), "m");
    cfg.key = Secret::new("sk-test-123");
    let d = LogprobDecider::new(cfg).unwrap();
    let ask = tokio::spawn(async move { d.decide(&question(), None).await });
    let req = server.request().await;
    assert_eq!(req.header("authorization"), Some("Bearer sk-test-123"));
    req.respond(
        401,
        &[],
        "application/json",
        r#"{"error":{"message":"bad key sk-test-123"}}"#,
    )
    .await;
    let e = ask.await.unwrap().unwrap_err().to_string();
    assert!(e.contains("bad key [key]") && !e.contains("sk-test"), "{e}");
}

#[test]
fn another_machine_is_used_only_when_allowed() {
    let e = LogprobDecider::new(LogprobConfig::new("https://example.com/v1", "m"))
        .err()
        .unwrap();
    assert!(
        matches!(&e, DecideError::Unavailable(m) if m.contains("another machine")),
        "{e}"
    );
    let mut cfg = LogprobConfig::new("https://example.com/v1", "m");
    cfg.allow_remote = true;
    assert!(LogprobDecider::new(cfg).is_ok());
    let e = OpenAiDecisions::new(DecisionsConfig::new("gpt-6-luna"))
        .err()
        .unwrap();
    assert!(e.to_string().contains("another machine"), "{e}");
    let mut cfg = DecisionsConfig::new("gpt-6-luna");
    cfg.url = "http://example.com/v1".into();
    cfg.allow_remote = true;
    let e = OpenAiDecisions::new(cfg).err().unwrap();
    assert!(
        e.to_string().contains("https"),
        "plain http never leaves: {e}"
    );
}

#[tokio::test]
async fn typesafe_gets_the_screen_as_an_asset_its_state_names() {
    let mut server = MockHttp::start().await;
    let mut cfg = SystemOneConfig::new(server.url("/v1"), "jev-1.16.0", SystemOneFlavor::TypeSafe);
    cfg.vision = true;
    let d = SystemOneDecider::new(cfg).unwrap();
    let ask = tokio::spawn(async move { d.decide(&question(), Some(&frame())).await });
    let req = server.request().await;
    assert_eq!(req.path, "/v1/systemone");
    assert_eq!(req.header("typesafe-danger-zone-images"), Some("true"));
    let b = req.body.clone();
    assert_eq!(b["model"], "jev-1.16.0");
    let q = &b["questions"]["q"];
    assert_eq!(q["type"], "choice");
    assert_eq!(q["instructions"], "Was the note saved?");
    assert_eq!(
        q["criteria"],
        json!({ "yes": "Yes, it was saved", "no": "No", "unsure": null })
    );
    let assets = b["assets"].as_object().unwrap();
    let (ph, asset) = assets.iter().next().unwrap();
    assert!(ph.starts_with("screen-") && ph.len() == 31, "{ph}");
    assert_eq!(
        b["state"].as_str().unwrap(),
        format!("{ph}\n\n{}", question().context)
    );
    assert_eq!(
        (&asset["type"], &asset["format"]),
        (&json!("image"), &json!("jpeg"))
    );
    let url = format!(
        "data:image/jpeg;base64,{}",
        asset["data_base64"].as_str().unwrap()
    );
    assert!(masked_left_half(&url));
    ok(
        req,
        &json!({
            "model": "jev-1.16.0",
            "answers": { "q": {
                "type": "choice", "choice": "yes", "confidence": 0.7,
                "probabilities": { "yes": 0.8, "no": 0.15, "unsure": 0.05 }
            } },
            "usage": { "input_tokens": 120, "output_tokens": 12 }
        })
        .to_string(),
    )
    .await;
    let got = ask.await.unwrap().unwrap();
    assert!(close(got.probs[0], 0.8) && close(got.probs[2], 0.05));
    assert_eq!(got.model, "jev-1.16.0");
}

#[tokio::test]
async fn llama_cpp_gets_the_screen_as_a_file_and_every_answer_must_be_scored() {
    let mut server = MockHttp::start().await;
    let mut cfg = SystemOneConfig::new(server.url("/v1"), "lfm3-d1", SystemOneFlavor::LlamaCpp);
    cfg.vision = true;
    let d = Arc::new(SystemOneDecider::new(cfg).unwrap());
    let d2 = d.clone();
    let ask = tokio::spawn(async move { d2.decide(&question(), Some(&frame())).await });
    let req = server.request().await;
    assert_eq!(req.header("typesafe-danger-zone-images"), None);
    assert!(req.body.get("assets").is_none());
    assert_eq!(req.body["state"], question().context);
    assert!(masked_left_half(req.body["files"][0].as_str().unwrap()));
    ok(
        req,
        &json!({ "answers": { "q": {
            "type": "choice", "choice": "yes", "probabilities": { "yes": 0.9, "no": 0.1 }
        } } })
        .to_string(),
    )
    .await;
    let e = ask.await.unwrap().unwrap_err();
    assert!(
        matches!(&e, DecideError::BadAnswer(m) if m.contains("\"unsure\"")),
        "{e}"
    );
    // Probabilities that sum to about 1 are made to sum to 1.
    let ask = tokio::spawn(async move { d.decide(&question(), None).await });
    let req = server.request().await;
    assert!(req.body.get("files").is_none(), "no frame, no file");
    ok(
        req,
        &json!({ "answers": { "q": {
            "type": "choice", "choice": "yes",
            "probabilities": { "yes": 0.5, "no": 0.3, "unsure": 0.21 }
        } } })
        .to_string(),
    )
    .await;
    let got = ask.await.unwrap().unwrap();
    assert!(close(got.probs.iter().sum::<f64>(), 1.0));
    assert!(close(got.probs[0], 0.5 / 1.01));
    assert_eq!(got.model, "lfm3-d1");
}

#[tokio::test]
async fn openai_decisions_asks_a_choice_question_and_handles_refusals() {
    let mut server = MockHttp::start().await;
    let mut cfg = DecisionsConfig::new("gpt-6-luna");
    cfg.url = server.url("/v1");
    cfg.vision = true;
    cfg.key = Secret::new("sk-o");
    let d = Arc::new(OpenAiDecisions::new(cfg).unwrap());
    let d2 = d.clone();
    let ask = tokio::spawn(async move { d2.decide(&question(), Some(&frame())).await });
    let req = server.request().await;
    assert_eq!(req.path, "/v1/decisions");
    assert_eq!(req.header("authorization"), Some("Bearer sk-o"));
    let b = req.body.clone();
    let msg = &b["input"][0];
    assert_eq!(
        (&msg["type"], &msg["role"]),
        (&json!("message"), &json!("user"))
    );
    assert_eq!(msg["content"][0]["type"], "input_text");
    assert_eq!(msg["content"][0]["text"], question().context);
    assert_eq!(msg["content"][1]["type"], "input_image");
    assert!(masked_left_half(
        msg["content"][1]["image_url"].as_str().unwrap()
    ));
    let qs = &b["questions"][0];
    assert_eq!(qs["type"], "choice");
    assert_eq!(qs["instructions"], "Was the note saved?");
    assert_eq!(
        qs["choices"],
        json!([
            { "value": "yes", "description": "Yes, it was saved" },
            { "value": "no", "description": "No" },
            { "value": "unsure", "description": "unsure" }
        ])
    );
    ok(
        req,
        &json!({
            "model": "gpt-6-luna-2026-12-01",
            "answers": [{
                "type": "choice", "name": "q", "choice": "no", "confidence": 0.6,
                "probabilities": [
                    { "value": "no", "probability": 0.7 },
                    { "value": "yes", "probability": 0.2 }
                ]
            }]
        })
        .to_string(),
    )
    .await;
    let got = ask.await.unwrap().unwrap();
    // "unsure" was not listed: it gets what the others leave.
    assert!(
        close(got.probs[1], 0.7) && close(got.probs[2], 0.1),
        "{:?}",
        got.probs
    );
    assert_eq!(got.model, "gpt-6-luna-2026-12-01");
    let d2 = d.clone();
    let ask = tokio::spawn(async move { d2.decide(&question(), None).await });
    ok(
        server.request().await,
        &json!({ "answers": [{ "type": "refusal", "name": "q" }] }).to_string(),
    )
    .await;
    assert_eq!(ask.await.unwrap().unwrap_err(), DecideError::Refused);
    // A choice with only its confidence.
    let ask = tokio::spawn(async move { d.decide(&question(), None).await });
    let req = server.request().await;
    assert_eq!(req.body["input"][0]["content"].as_array().unwrap().len(), 1);
    ok(
        req,
        &json!({ "answers": [{ "type": "choice", "choice": "yes", "confidence": 0.9 }] })
            .to_string(),
    )
    .await;
    let got = ask.await.unwrap().unwrap();
    assert!(close(got.probs[0], 0.9) && close(got.probs[1], 0.05));
}

/// An answer that names none of the question's choices, or one whose
/// probabilities are no distribution, is no answer: never an even split
/// that a threshold of one half would read as a yes.
#[test]
fn an_answer_that_names_none_of_the_choices_is_no_answer() {
    let q = question();
    for strict in [false, true] {
        let e = by_name(&q.choices, |_| None, strict).unwrap_err();
        assert!(matches!(e, DecideError::BadAnswer(_)), "{e}");
    }
    let e = by_name(&q.choices, |_| Some(0.9), false).unwrap_err();
    assert!(
        matches!(&e, DecideError::BadAnswer(m) if m.contains("2.700")),
        "{e}"
    );
    // Rounding is not malformed, and a partial answer still shares the rest.
    let rounded = by_name(
        &q.choices,
        |id| Some(if id == "yes" { 0.5 } else { 0.26 }),
        true,
    );
    assert!(close(rounded.unwrap().iter().sum::<f64>(), 1.0));
    let partial = by_name(&q.choices, |id| (id == "no").then_some(0.6), false).unwrap();
    assert!(
        close(partial[0], 0.2) && close(partial[1], 0.6),
        "{partial:?}"
    );
}

#[tokio::test]
async fn openai_decisions_without_a_probability_for_any_choice_is_a_bad_answer() {
    let mut server = MockHttp::start().await;
    let mut cfg = DecisionsConfig::new("gpt-6-luna");
    cfg.url = server.url("/v1");
    let d = Arc::new(OpenAiDecisions::new(cfg).unwrap());
    for answer in [
        json!({ "type": "choice" }),
        json!({ "type": "choice", "choice": "maybe", "confidence": 0.9 }),
        json!({ "type": "choice", "choice": "yes" }),
        json!({ "type": "choice", "probabilities": [{ "value": "other", "probability": 0.9 }] }),
    ] {
        let d2 = d.clone();
        let ask = tokio::spawn(async move { d2.decide(&question(), None).await });
        ok(
            server.request().await,
            &json!({ "answers": [answer.clone()] }).to_string(),
        )
        .await;
        let e = ask.await.unwrap().unwrap_err();
        assert!(matches!(e, DecideError::BadAnswer(_)), "{answer}: {e}");
    }
}

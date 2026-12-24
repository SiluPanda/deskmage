use std::sync::Arc;

use deskmage_core::geometry::{NormPoint, Rect};
use deskmage_core::ground::{GroundError, Grounder};
use deskmage_core::privacy::{MaskedFrame, PixelFormat, RawFrame, SecureFieldMask};
use deskmage_core::secret::Secret;
use serde_json::json;

use super::*;
use crate::live::unb64;
use crate::planner::mock::MockHttp;

/// `build_prompt("the Save button")` in H Company's and Deixis's reference
/// code (printed by Python, from the code itself).
const HOLO_PROMPT: &str = "Localize an element on the GUI image according to the provided \
target and output a click position.\n * You must output a valid JSON following the format: \
{'properties': {'x': {'description': 'X coordinate as integer in [0, 1000]', 'maximum': 1000, \
'minimum': 0, 'title': 'X', 'type': 'integer'}, 'y': {'description': 'Y coordinate as integer \
in [0, 1000]', 'maximum': 1000, 'minimum': 0, 'title': 'Y', 'type': 'integer'}}, 'required': \
['x', 'y'], 'title': 'VisualLocalizerOutput', 'type': 'object'}\n Your target is:\nthe Save \
button";

const DEIXIS_PROMPT: &str = "Localize an element on the GUI image according to the provided \
target and output a click position.\n * You must output a valid JSON following the format: \
{'anyOf': [{'properties': {'x': {'description': 'X coordinate as integer in [0, 1000]', \
'maximum': 1000, 'minimum': 0, 'title': 'X', 'type': 'integer'}, 'y': {'description': 'Y \
coordinate as integer in [0, 1000]', 'maximum': 1000, 'minimum': 0, 'title': 'Y', 'type': \
'integer'}}, 'required': ['x', 'y'], 'title': 'VisualLocalizerOutput', 'type': 'object'}, \
{'properties': {'not_found': {'const': True, 'title': 'Not Found', 'type': 'boolean'}}, \
'required': ['not_found'], 'title': 'NotFound', 'type': 'object'}]}\n * If the target is not \
visible on the screen, output {\"not_found\": true} instead.\n Your target is:\nthe Save button";

#[test]
fn the_prompts_are_the_reference_codes_character_for_character() {
    assert_eq!(PromptStyle::Holo.prompt("the Save button"), HOLO_PROMPT);
    assert_eq!(PromptStyle::Deixis.prompt("the Save button"), DEIXIS_PROMPT);
    assert!(PromptStyle::Deixis.says_not_found());
    assert!(!PromptStyle::Holo.says_not_found());
    assert_eq!("Deixis".parse::<PromptStyle>(), Ok(PromptStyle::Deixis));
    assert_eq!(" holo ".parse::<PromptStyle>(), Ok(PromptStyle::Holo));
    assert!("qwen".parse::<PromptStyle>().is_err());
}

#[test]
fn answers_are_read_as_the_models_own_harness_reads_them() {
    let at = |x, y| Some(Answer::At(NormPoint::new(x, y).unwrap()));
    assert_eq!(parse_answer(r#"{"x": 120, "y": 150}"#), at(120, 150));
    assert_eq!(
        parse_answer("<think>\n\n</think>\n\n```json\n{\"x\": 0, \"y\": 1000}\n```"),
        at(0, 1000)
    );
    assert_eq!(
        parse_answer(r#"{"not_found": true}"#),
        Some(Answer::NotFound)
    );
    assert_eq!(parse_answer(r#"{"box": [6, 238, 28, 272]}"#), at(17, 255));
    // A drag answer: its start.
    assert_eq!(
        parse_answer(r#"{"start": {"x": 120, "y": 410}, "end": {"x": 120, "y": 508}}"#),
        at(120, 410)
    );
    // The first answer counts.
    assert_eq!(
        parse_answer(r#"{"note": "x"} {"x": 5, "y": 6} {"x": 7, "y": 8}"#),
        at(5, 6)
    );
    for bad in [
        r#"{"x": 0.5, "y": 0.25}"#,
        r#"{"x": 1001, "y": 5}"#,
        r#"{"x": -3, "y": 5}"#,
        r#"{"x": "12", "y": "40"}"#,
        r#"{"box": [30, 40, 10, 20]}"#,
        r#"{"box": [1, 2, 3]}"#,
        r#"{"not_found": false}"#,
        "click at (120, 150)",
        "{",
        "",
    ] {
        assert_eq!(parse_answer(bad), None, "{bad}");
    }
}

/// A white 200×100 frame of the 400×200 pt region at (100, 50), with a
/// secure field at (300, 100) masked.
fn frame() -> MaskedFrame {
    let region = Rect::new(100.0, 50.0, 400.0, 200.0);
    let raw = RawFrame::new(
        200,
        100,
        200,
        PixelFormat::Luma8,
        vec![255; 200 * 100],
        region,
    )
    .unwrap();
    let mut mask = SecureFieldMask::new();
    mask.add(Rect::new(300.0, 100.0, 100.0, 50.0));
    mask.apply(raw)
}

fn reply(content: &str) -> String {
    json!({ "choices": [{ "message": { "role": "assistant", "content": content } }] }).to_string()
}

#[tokio::test]
async fn the_grounder_sends_the_masked_image_first_and_reads_the_point() {
    let mut server = MockHttp::start().await;
    let g = HttpGrounder::new(HttpGrounderConfig::new(
        server.url("/v1/"),
        "deixis-0.8b",
        PromptStyle::Deixis,
    ))
    .unwrap();
    assert_eq!(g.model(), "deixis-0.8b");
    assert!(g.says_not_found());
    let ask = tokio::spawn(async move { g.ground(&frame(), "the Save button").await });
    let req = server.request().await;
    assert_eq!(
        (req.method.as_str(), req.path.as_str()),
        ("POST", "/v1/chat/completions")
    );
    assert_eq!(req.header("authorization"), None, "no key, no header");
    let body = req.body.clone();
    assert_eq!(body["model"], "deixis-0.8b");
    assert_eq!(body["temperature"], 0.0);
    assert_eq!(body["stream"], false);
    assert_eq!(body["chat_template_kwargs"]["enable_thinking"], false);
    let content = body["messages"][0]["content"].as_array().unwrap();
    assert_eq!(content.len(), 2);
    assert_eq!(content[0]["type"], "image_url", "the image comes first");
    assert_eq!(content[1]["type"], "text");
    assert_eq!(content[1]["text"], DEIXIS_PROMPT);
    // The secure field is black in what the server got; the rest is not.
    let url = content[0]["image_url"]["url"].as_str().unwrap();
    let jpeg = unb64(url.strip_prefix("data:image/jpeg;base64,").unwrap()).unwrap();
    let mut d = jpeg_decoder::Decoder::new(&jpeg[..]);
    let px = d.decode().unwrap();
    let info = d.info().unwrap();
    assert_eq!((info.width, info.height), (200, 100));
    let channels = px.len() / (200 * 100);
    let at = |x: usize, y: usize| px[(y * 200 + x) * channels];
    assert!(at(125, 37) < 30, "masked: {}", at(125, 37));
    assert!(at(20, 20) > 220 && at(180, 90) > 220);
    req.respond(
        200,
        &[],
        "application/json",
        &reply(r#"{"x": 250, "y": 750}"#),
    )
    .await;
    let got = ask.await.unwrap().unwrap();
    assert_eq!(got.at, NormPoint::new(250, 750).unwrap());
    assert_eq!(got.confidence, None);
}

#[tokio::test]
async fn what_a_server_says_becomes_not_found_unavailable_or_a_bad_answer() {
    let mut server = MockHttp::start().await;
    let mut cfg = HttpGrounderConfig::new(server.url("/v1"), "holo", PromptStyle::Holo);
    cfg.key = Secret::new("sk-local-0123456789");
    let g = Arc::new(HttpGrounder::new(cfg).unwrap());
    type Check = fn(&GroundError) -> bool;
    let cases: [(u16, String, Check); 5] = [
        (200, reply(r#"{"not_found": true}"#), |e| {
            matches!(e, GroundError::NotFound)
        }),
        (
            503,
            r#"{"error":{"code":503,"message":"Loading model","type":"unavailable_error"}}"#.into(),
            |e| matches!(e, GroundError::Unavailable(m) if m.contains("503: Loading model")),
        ),
        (
            400,
            r#"{"error":{"message":"image input is not supported"}}"#.into(),
            |e| matches!(e, GroundError::Unavailable(m) if m.contains("image input")),
        ),
        (
            200,
            reply("I think it is the blue one"),
            |e| matches!(e, GroundError::BadAnswer(m) if m.contains("blue one")),
        ),
        (200, "not json".into(), |e| {
            matches!(e, GroundError::BadAnswer(_))
        }),
    ];
    for (status, body, want) in cases {
        let g2 = g.clone();
        let ask = tokio::spawn(async move { g2.ground(&frame(), "Save").await });
        let req = server.request().await;
        assert_eq!(
            req.header("authorization"),
            Some("Bearer sk-local-0123456789")
        );
        req.respond(status, &[], "application/json", &body).await;
        let e = ask.await.unwrap().unwrap_err();
        assert!(want(&e), "{status} {body}: {e:?}");
    }
    // Nothing listening there.
    let closed = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let g = HttpGrounder::new(HttpGrounderConfig::new(
        format!("http://127.0.0.1:{closed}/v1"),
        "holo",
        PromptStyle::Holo,
    ))
    .unwrap();
    assert!(matches!(
        g.ground(&frame(), "Save").await,
        Err(GroundError::Unavailable(_))
    ));
}

#[test]
fn a_grounding_server_on_another_machine_must_be_allowed() {
    let remote = HttpGrounderConfig::new(
        "https://grounding.example.com/v1",
        "holo",
        PromptStyle::Holo,
    );
    assert!(matches!(
        HttpGrounder::new(remote.clone()),
        Err(GroundError::Unavailable(m)) if m.contains("another machine")
    ));
    assert!(
        HttpGrounder::new(HttpGrounderConfig {
            allow_remote: true,
            ..remote
        })
        .is_ok()
    );
    // Plain http to another machine: never, allowed or not.
    let lan = HttpGrounderConfig {
        allow_remote: true,
        ..HttpGrounderConfig::new("http://192.168.1.20:8080/v1", "holo", PromptStyle::Holo)
    };
    assert!(HttpGrounder::new(lan).is_err());
}

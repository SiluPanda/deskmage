use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use opendive_core::geometry::{NormPoint, Rect};
use opendive_core::ground::{GroundError, Grounder};
use opendive_core::privacy::{MaskedFrame, PixelFormat, RawFrame, SecureFieldMask};
use opendive_core::secret::Secret;
use serde_json::json;
use sha2::{Digest, Sha256};

use super::catalog::{self, CatalogFile, CatalogModel, FileRole, Runtime};
use super::store::{FileState, ModelStore, StoreError};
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

#[test]
fn every_catalog_model_is_pinned_to_a_commit_a_size_and_a_hash() {
    let hex = |s: &str, n: usize| {
        s.len() == n
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    let mut ids = HashSet::new();
    for m in catalog::CATALOG {
        assert!(ids.insert(m.id), "{} twice", m.id);
        assert!(hex(m.revision, 40), "{}", m.id);
        assert_eq!(m.license, "Apache-2.0");
        assert!(!m.files.is_empty());
        for f in m.files {
            assert!(hex(f.sha256, 64), "{}", f.path);
            assert!(f.size > 100_000_000, "{}", f.path);
        }
        match m.runtime {
            Runtime::LlamaServer => {
                assert!(m.file(FileRole::Model).is_some());
                assert!(m.file(FileRole::Projector).is_some());
                assert!(m.style.is_some());
            }
            Runtime::DexterServer => assert!(m.style.is_none()),
        }
    }
    assert_eq!(catalog::CATALOG[0].id, "deixis-0.8b", "the default first");
    assert_eq!(
        catalog::find("Deixis-0.8B").map(|m| m.id),
        Some("deixis-0.8b")
    );
    assert!(catalog::find("gpt-5").is_none());
    assert_eq!(catalog::CATALOG[0].total_size(), 739_690_592);
}

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

fn sha(data: &[u8]) -> &'static str {
    leak(
        Sha256::digest(data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    )
}

const REV: &str = "0123456789abcdef0123456789abcdef01234567";

fn test_model(files: &[(&str, &[u8])]) -> CatalogModel {
    let files: Vec<CatalogFile> = files
        .iter()
        .map(|(name, data)| CatalogFile {
            path: leak(format!("sub/{name}")),
            size: data.len() as u64,
            sha256: sha(data),
            role: FileRole::Model,
        })
        .collect();
    CatalogModel {
        id: "test-model",
        repo: "acme/test-GGUF",
        revision: REV,
        license: "MIT",
        params: "tiny",
        runtime: Runtime::LlamaServer,
        style: Some(PromptStyle::Holo),
        files: Box::leak(files.into_boxed_slice()),
        summary: "",
    }
}

fn parts_left(dir: &std::path::Path) -> Vec<String> {
    walk(dir)
        .into_iter()
        .filter(|p| p.ends_with(".part"))
        .collect()
}

fn walk(dir: &std::path::Path) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(walk(&p));
            } else {
                out.push(p.display().to_string());
            }
        }
    }
    out
}

#[tokio::test]
async fn a_pull_streams_each_file_through_its_pinned_hash() {
    let dir = tempfile::tempdir().unwrap();
    let a = vec![7u8; 300_000];
    let b = b"the projector".to_vec();
    let m = test_model(&[("model.gguf", &a), ("mmproj.gguf", &b)]);
    let mut server = MockHttp::start().await;
    let store = Arc::new(
        ModelStore::with_source(dir.path(), &server.url(""))
            .unwrap()
            .with_headroom(0),
    );
    assert!(!store.installed(&m));
    assert!(matches!(
        store.ready(&m),
        Err(StoreError::NotInstalled { why, .. }) if why.contains("model.gguf is missing")
    ));
    let st = store.clone();
    let pull = tokio::spawn(async move {
        let mut calls = 0u32;
        let mut last = 0u64;
        let r = st
            .pull(&m, &mut |p| {
                calls += 1;
                assert!(p.done <= p.total);
                last = p.done;
            })
            .await;
        (r, calls, last)
    });
    for (name, data) in [("model.gguf", &a), ("mmproj.gguf", &b)] {
        let req = server.request().await;
        assert_eq!(req.method, "GET");
        assert_eq!(
            req.path,
            format!("/acme/test-GGUF/resolve/{REV}/sub/{name}")
        );
        assert!(req.header("authorization").is_none());
        req.respond_bytes(200, "application/octet-stream", data)
            .await;
    }
    let (r, calls, last) = pull.await.unwrap();
    let r = r.unwrap();
    assert_eq!(r.downloaded, ["model.gguf", "mmproj.gguf"]);
    assert!(r.kept.is_empty());
    assert!(calls >= 2 && last == b.len() as u64);
    assert!(store.installed(&m));
    let paths = store.ready(&m).unwrap();
    assert_eq!(
        paths,
        [store.path(&m, &m.files[0]), store.path(&m, &m.files[1])]
    );
    assert_eq!(std::fs::read(&paths[0]).unwrap(), a);
    assert!(paths[0].starts_with(dir.path().join("test-model")));
    assert!(parts_left(dir.path()).is_empty());
    // Again: nothing to download.
    let again = store.pull(&m, &mut |_| {}).await.unwrap();
    assert!(again.downloaded.is_empty());
    assert_eq!(again.kept, ["model.gguf", "mmproj.gguf"]);
    assert!(server.quiet_for(Duration::from_millis(50)).await);
    // Removed: gone.
    assert!(store.remove(&m).unwrap());
    assert!(!store.remove(&m).unwrap());
    assert!(!store.installed(&m));
}

#[tokio::test]
async fn a_download_that_is_not_the_pinned_file_is_never_kept() {
    let dir = tempfile::tempdir().unwrap();
    let real = vec![1u8; 4096];
    let m = test_model(&[("model.gguf", &real)]);
    let mut server = MockHttp::start().await;
    let store = Arc::new(
        ModelStore::with_source(dir.path(), &server.url(""))
            .unwrap()
            .with_headroom(0),
    );
    let mut tampered = real.clone();
    tampered[100] = 2;
    let mut longer = real.clone();
    longer.extend_from_slice(b"and then some");
    for (status, body, want) in [
        (200, tampered, "SHA-256"),
        (200, longer, "more bytes"),
        (200, real[..1000].to_vec(), "got 1000 bytes"),
        (404, b"Entry not found".to_vec(), "404"),
    ] {
        let st = store.clone();
        let pull = tokio::spawn(async move { st.pull(&m, &mut |_| {}).await });
        server
            .request()
            .await
            .respond_bytes(status, "application/octet-stream", &body)
            .await;
        let e = pull.await.unwrap().unwrap_err();
        assert!(e.to_string().contains(want), "{want}: {e}");
        assert_eq!(store.state(&m, &m.files[0]), FileState::Missing);
        assert!(parts_left(dir.path()).is_empty(), "no partial file is left");
    }
}

#[tokio::test]
async fn a_file_changed_on_disk_is_read_again_and_refused() {
    let dir = tempfile::tempdir().unwrap();
    let real = vec![3u8; 8192];
    let m = test_model(&[("model.gguf", &real)]);
    let mut server = MockHttp::start().await;
    let store = Arc::new(
        ModelStore::with_source(dir.path(), &server.url(""))
            .unwrap()
            .with_headroom(0),
    );
    let st = store.clone();
    let pull = tokio::spawn(async move { st.pull(&m, &mut |_| {}).await });
    server
        .request()
        .await
        .respond_bytes(200, "application/octet-stream", &real)
        .await;
    pull.await.unwrap().unwrap();
    // Same size, other bytes, another modification time.
    let path = store.path(&m, &m.files[0]);
    let mut other = real.clone();
    other[0] = 9;
    std::fs::write(&path, &other).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000))
        .unwrap();
    assert!(store.installed(&m), "the size is right");
    assert!(matches!(store.ready(&m), Err(StoreError::Mismatch { .. })));
    let checks = store.verify(&m);
    assert!(matches!(checks[0].1, Err(StoreError::Mismatch { .. })));
    // A pull replaces it.
    let st = store.clone();
    let pull = tokio::spawn(async move { st.pull(&m, &mut |_| {}).await });
    server
        .request()
        .await
        .respond_bytes(200, "application/octet-stream", &real)
        .await;
    assert_eq!(pull.await.unwrap().unwrap().downloaded, ["model.gguf"]);
    assert!(store.ready(&m).is_ok());
    assert!(store.verify(&m).iter().all(|(_, r)| r.is_ok()));
}

#[tokio::test]
async fn a_pull_needs_the_disk_space_first_and_a_safe_source() {
    let dir = tempfile::tempdir().unwrap();
    let m = test_model(&[("model.gguf", &[0u8; 64])]);
    let mut server = MockHttp::start().await;
    let store = ModelStore::with_source(dir.path(), &server.url(""))
        .unwrap()
        .with_headroom(u64::MAX / 2);
    let e = store.pull(&m, &mut |_| {}).await.unwrap_err();
    assert!(matches!(e, StoreError::Space { .. }), "{e}");
    assert!(
        server.quiet_for(Duration::from_millis(50)).await,
        "nothing was asked for"
    );
    assert!(store.free_space().unwrap() > 0);
    for bad in ["http://example.com", "ftp://127.0.0.1", "not a url"] {
        assert!(
            matches!(
                ModelStore::with_source(dir.path(), bad),
                Err(StoreError::Config(_))
            ),
            "{bad}"
        );
    }
    assert!(ModelStore::with_source(dir.path(), "https://huggingface.co").is_ok());
}

#[test]
fn the_model_folder_is_the_users_application_support() {
    let d = ModelStore::default_dir().expect("HOME is set");
    if std::env::var_os("OPENDIVE_MODELS").is_none() && cfg!(target_os = "macos") {
        assert!(
            d.ends_with("Library/Application Support/OpenDive/models"),
            "{d:?}"
        );
    }
}

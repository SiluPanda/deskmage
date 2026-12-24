use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use sha2::{Digest, Sha256};

use super::catalog::{self, CatalogFile, CatalogModel, FileRole, Job, Runtime};
use super::store::{FileState, ModelStore, StoreError};
use crate::grounder::PromptStyle;
use crate::planner::mock::MockHttp;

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
        assert!(m.file(FileRole::Model).is_some());
        match (m.job, m.runtime) {
            // It sees the screen, and is asked in its own words.
            (Job::Point, Runtime::LlamaServer) => {
                assert!(m.file(FileRole::Projector).is_some());
                assert!(m.style.is_some());
            }
            (Job::Point, Runtime::DexterServer) => assert!(m.style.is_none()),
            // It reads the screen's outline.
            (Job::Plan, runtime) => {
                assert_eq!(runtime, Runtime::LlamaServer);
                assert!(m.file(FileRole::Projector).is_none());
                assert!(m.style.is_none());
            }
        }
    }
    let first = |job| catalog::for_job(job).next().unwrap().id;
    assert_eq!(first(Job::Point), "deixis-0.8b", "the default first");
    assert_eq!(first(Job::Plan), "gemma-4-e2b");
    assert_eq!(
        catalog::find("Deixis-0.8B").map(|m| m.id),
        Some("deixis-0.8b")
    );
    assert!(catalog::find("gpt-5").is_none());
    assert_eq!(
        catalog::find("deixis-0.8b").unwrap().total_size(),
        739_690_592
    );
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
        job: Job::Point,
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
    if std::env::var_os("DESKMAGE_MODELS").is_none() && cfg!(target_os = "macos") {
        assert!(
            d.ends_with("Library/Application Support/Deskmage/models"),
            "{d:?}"
        );
    }
}

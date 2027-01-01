use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use sha2::{Digest, Sha256};

use super::catalog::{self, CatalogFile, CatalogModel, Earlier, FileRole, Job, Release, Runtime};
use super::runtime::{self, Build};
use super::store::{FileState, ModelStore, StoreError};
use crate::grounder::PromptStyle;
use crate::planner::mock::MockHttp;

fn hex(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[test]
fn every_catalog_model_is_pinned_to_a_commit_a_size_and_a_hash() {
    let mut ids = HashSet::new();
    for m in catalog::CATALOG {
        assert!(ids.insert(m.id), "{} twice", m.id);
        assert!(hex(m.revision, 40), "{}", m.id);
        assert_eq!(m.license, "Apache-2.0");
        assert!(!m.files.is_empty());
        for f in m.files {
            assert!(hex(f.sha256, 64), "{}", f.path);
            assert!(f.size > 10_000_000, "{}", f.path);
            for e in f.earlier {
                assert!(hex(e.sha256, 64) && e.size > 10_000_000, "{}", f.path);
                assert_ne!(e.sha256, f.sha256, "{}", f.path);
            }
            // What was added to a model is published where that was done.
            assert_eq!(f.release.is_some(), f.role == FileRole::Adapter);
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
    assert_eq!(first(Job::Plan), "deskmage-e2b");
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
            release: None,
            earlier: &[],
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

/// Pull from `server`, which answers each request it gets with the next of
/// `answers`: the header lines (the first one is the status) and the body.
/// What came of it, and the `Range` of each request.
async fn pull_with(
    store: &Arc<ModelStore>,
    m: CatalogModel,
    server: &mut MockHttp,
    answers: &[(String, &[u8])],
) -> (Result<Vec<String>, String>, Vec<Option<String>>) {
    let st = store.clone();
    let pull = tokio::spawn(async move { st.pull(&m, &mut |_| {}).await });
    let mut ranges = Vec::new();
    for (head, body) in answers {
        let req = server.request().await;
        ranges.push(req.header("range").map(str::to_string));
        req.respond_raw(&format!("HTTP/1.1 {head}"), body).await;
    }
    let r = pull.await.unwrap();
    (r.map(|r| r.downloaded).map_err(|e| e.to_string()), ranges)
}

#[tokio::test]
async fn a_download_goes_on_where_the_connection_broke() {
    let dir = tempfile::tempdir().unwrap();
    let real: Vec<u8> = (0..200_000u32).flat_map(u32::to_le_bytes).collect();
    let all = real.len();
    let m = test_model(&[("model.gguf", &real)]);
    let mut server = MockHttp::start().await;
    let store = Arc::new(
        ModelStore::with_source(dir.path(), &server.url(""))
            .unwrap()
            .with_headroom(0),
    );
    let whole = || format!("200 OK\r\ncontent-length: {all}");
    let rest = |from: usize| {
        format!(
            "206 Partial Content\r\ncontent-length: {}\r\ncontent-range: bytes {from}-{}/{all}",
            all - from,
            all - 1
        )
    };
    let range = |from: usize| Some(format!("bytes={from}-"));

    // Broken twice, and each time taken up again; then nothing more comes.
    let (r, ranges) = pull_with(
        &store,
        m,
        &mut server,
        &[
            (whole(), &real[..300_000]),
            (rest(300_000), &real[300_000..500_000]),
            ("503 Service Unavailable\r\ncontent-length: 0".into(), b""),
        ],
    )
    .await;
    assert_eq!(ranges, [None, range(300_000), range(500_000)]);
    let e = r.unwrap_err();
    assert!(
        e.contains("503") && e.contains("500 KB of it is kept"),
        "{e}"
    );
    assert_eq!(parts_left(dir.path()).len(), 1);
    assert!(store.partly(&m) && !store.installed(&m));
    assert_eq!(store.left(&m), all as u64 - 500_000);

    // The next pull goes on from there. A server that sends something else
    // is not believed.
    let (r, ranges) = pull_with(&store, m, &mut server, &[(rest(0), &real)]).await;
    assert_eq!(ranges, [range(500_000)]);
    assert!(r.unwrap_err().contains("another part"));
    let (r, ranges) = pull_with(&store, m, &mut server, &[(rest(500_000), &real[500_000..])]).await;
    assert_eq!(ranges, [range(500_000)]);
    assert_eq!(r.unwrap(), ["model.gguf"]);
    assert_eq!(std::fs::read(store.path(&m, &m.files[0])).unwrap(), real);
    assert!(store.ready(&m).is_ok() && !store.partly(&m));
    assert_eq!(store.left(&m), 0);
    assert!(parts_left(dir.path()).is_empty());

    // A server that knows no ranges sends all of it: that is all there is
    // then, from the start.
    store.remove(&m).unwrap();
    let (r, _) = pull_with(
        &store,
        m,
        &mut server,
        &[(whole(), &real[..1000]), (whole(), &real)],
    )
    .await;
    assert_eq!(r.unwrap(), ["model.gguf"]);
    assert!(store.ready(&m).is_ok());

    // What was kept of another version of the file is of no use for this
    // one.
    let other = vec![5u8; 4096];
    let newer = test_model(&[("model.gguf", &other)]);
    store.remove(&m).unwrap();
    let broken = (whole(), &real[..1000]);
    let none = (
        "503 Service Unavailable\r\ncontent-length: 0".into(),
        &b""[..],
    );
    let (r, _) = pull_with(&store, m, &mut server, &[broken, none]).await;
    assert!(r.is_err());
    let head = format!("200 OK\r\ncontent-length: {}", other.len());
    let (r, ranges) = pull_with(&store, newer, &mut server, &[(head, &other)]).await;
    assert_eq!((r.unwrap().len(), ranges), (1, vec![None]));
    assert!(parts_left(dir.path()).is_empty());
}

#[test]
fn every_llama_server_build_is_pinned() {
    for b in runtime::BUILDS {
        assert!(hex(b.sha256, 64), "{}", b.archive);
        assert!(b.size > 10_000_000 && b.archive.contains(b.version));
        assert_eq!(b.folder.contains(b.version), b.os != "windows");
        assert_eq!(
            b.release().page(),
            format!(
                "https://github.com/ggml-org/llama.cpp/releases/tag/{}",
                b.version
            )
        );
    }
    assert_eq!(
        Build::here().is_some(),
        cfg!(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(
                any(target_os = "linux", windows),
                any(target_arch = "x86_64", target_arch = "aarch64")
            )
        ))
    );
}

#[test]
fn the_cpp_runtime_counts_beside_the_program_or_in_windows() {
    let (here, system) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let program = here.path().join("llama-server.exe");
    let lacks = || runtime::lacks_cpp_runtime(&program, system.path());
    assert!(lacks());
    for dll in ["msvcp140.dll", "vcruntime140.dll"] {
        std::fs::write(system.path().join(dll), "").unwrap();
    }
    assert!(lacks());
    std::fs::write(here.path().join("vcruntime140_1.dll"), "").unwrap();
    assert!(!lacks());
}

/// An archive as llama.cpp publishes them, with a program that says `says`.
#[cfg(unix)]
fn build(dir: &std::path::Path, version: &str, says: &str) -> (Build, Vec<u8>) {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let folder = format!("llama-{version}");
    let inside = dir.join(&folder);
    std::fs::create_dir_all(&inside).unwrap();
    let program = inside.join(runtime::PROGRAM);
    std::fs::write(&program, format!("#!/bin/sh\necho {says}\n")).unwrap();
    std::fs::set_permissions(&program, PermissionsExt::from_mode(0o755)).unwrap();
    std::fs::write(inside.join("libllama.1.dylib"), "code").unwrap();
    symlink("libllama.1.dylib", inside.join("libllama.dylib")).unwrap();
    let archive = dir.join(format!("{folder}.tar.gz"));
    let made = std::process::Command::new("tar")
        .arg("-czf")
        .arg(&archive)
        .arg("-C")
        .arg(dir)
        .arg(&folder)
        .status()
        .unwrap();
    assert!(made.success());
    let data = std::fs::read(&archive).unwrap();
    let b = Build {
        os: "",
        arch: "",
        version: leak(version.into()),
        archive: leak(format!("{folder}.tar.gz")),
        size: data.len() as u64,
        sha256: sha(&data),
        folder: leak(folder),
    };
    (b, data)
}

#[cfg(unix)]
#[tokio::test]
async fn llama_server_comes_with_the_models_and_is_unpacked_whole() {
    let (dir, made) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut server = MockHttp::start().await;
    let store = Arc::new(
        ModelStore::with_source(dir.path(), &server.url(""))
            .unwrap()
            .with_headroom(0),
    );
    assert_eq!(store.llama_server(None), None);
    let (old, old_data) = build(made.path(), "b9999", "old");
    let (new, new_data) = build(made.path(), "b10000", "new");
    let mut pull = async |b: Build, data: &[u8]| {
        let st = store.clone();
        let pull = tokio::spawn(async move { st.pull_runtime(&b, &mut |_| {}).await });
        let req = server.request().await;
        let from = "/ggml-org/llama.cpp/releases/download";
        assert_eq!(req.path, format!("{from}/{}/{}", b.version, b.archive));
        req.respond_bytes(200, "application/octet-stream", data)
            .await;
        pull.await.unwrap()
    };
    let says = |program: &std::path::Path| {
        let out = std::process::Command::new(program).output().unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    let program = pull(old, &old_data).await.unwrap();
    assert_eq!(program, dir.path().join("llama.cpp/b9999/llama-server"));
    assert_eq!(says(&program), "old\n");
    // The archive is gone, and its links came with it.
    let folder = program.parent().unwrap();
    assert_eq!(
        std::fs::read_to_string(folder.join("libllama.dylib")).unwrap(),
        "code"
    );
    assert_eq!(walk(&dir.path().join("llama.cpp")).len(), 3);
    // Here already: nothing is asked for.
    let again = store.pull_runtime(&old, &mut |_| {}).await.unwrap();
    assert_eq!(again, program);

    // A newer deskmage uses it until it gets its own, which is checked
    // like a model.
    assert_eq!(store.llama_server(Some(&new)), Some(program.clone()));
    let mut tampered = new_data.clone();
    tampered[40] ^= 1;
    let e = pull(new, &tampered).await.unwrap_err();
    assert!(matches!(e, StoreError::Mismatch { .. }), "{e}");
    assert_eq!(store.llama_server(Some(&new)), Some(program));
    let program = pull(new, &new_data).await.unwrap();
    assert_eq!(says(&program), "new\n");
    assert_eq!(store.llama_server(Some(&new)), Some(program.clone()));
    assert_eq!(store.llama_server(None), Some(program));
    assert_eq!(
        walk(&dir.path().join("llama.cpp")).len(),
        3,
        "the old one is gone"
    );
    assert!(store.remove_runtime().unwrap());
    assert_eq!(store.llama_server(Some(&new)), None);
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
async fn what_was_added_to_a_model_comes_from_where_it_was_published() {
    let dir = tempfile::tempdir().unwrap();
    let mut m = test_model(&[("model.gguf", b"weights"), ("added.gguf", b"more")]);
    let mut files = m.files.to_vec();
    files[1] = CatalogFile {
        path: "added.gguf",
        role: FileRole::Adapter,
        release: Some(Release {
            repo: "acme/desk",
            tag: "model-1",
        }),
        ..files[1]
    };
    m.files = Box::leak(files.into_boxed_slice());
    // The model from a mirror of Hugging Face, and the rest from GitHub.
    let (mut hub, mut github) = (MockHttp::start().await, MockHttp::start().await);
    let store = Arc::new(
        ModelStore::with_source(dir.path(), &github.url(""))
            .and_then(|s| s.with_mirror(&hub.url("/hf/")))
            .unwrap()
            .with_headroom(0),
    );
    let st = store.clone();
    let pull = tokio::spawn(async move { st.pull(&m, &mut |_| {}).await });
    for (server, path, data) in [
        (
            &mut hub,
            format!("/hf/acme/test-GGUF/resolve/{REV}/sub/model.gguf"),
            &b"weights"[..],
        ),
        (
            &mut github,
            "/acme/desk/releases/download/model-1/added.gguf".into(),
            b"more",
        ),
    ] {
        let req = server.request().await;
        assert_eq!(req.path, path);
        req.respond_bytes(200, "application/octet-stream", data)
            .await;
    }
    let r = pull.await.unwrap().unwrap();
    assert_eq!(r.downloaded, ["model.gguf", "added.gguf"]);
    // Side by side, however far apart they were.
    let paths = store.ready(&m).unwrap();
    assert_eq!(paths[0].parent(), paths[1].parent());
}

#[tokio::test]
async fn a_host_that_cannot_be_reached_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let m = test_model(&[("model.gguf", b"weights")]);
    // A port that nobody listens on any more.
    let gone = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://{}", gone.local_addr().unwrap());
    drop(gone);
    let store = ModelStore::with_source(dir.path(), &at)
        .unwrap()
        .with_headroom(0);
    let e = store.pull(&m, &mut |_| {}).await.unwrap_err();
    assert_eq!(
        e.to_string(),
        "downloading model.gguf: 127.0.0.1 cannot be reached"
    );
    assert!(parts_left(dir.path()).is_empty());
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

/// Who has the file of an earlier deskmage goes on with it, and gets the new
/// one when they ask for it: whether it is as large as the old one or not.
#[tokio::test]
async fn what_an_earlier_version_got_works_until_the_new_one_is_here() {
    for new in [&b"the new add-on"[..], b"another"] {
        let dir = tempfile::tempdir().unwrap();
        let (weights, old) = (b"weights".to_vec(), b"the old".to_vec());
        let mut m = test_model(&[("model.gguf", &weights), ("added.gguf", new)]);
        let mut files = m.files.to_vec();
        files[1].earlier = Box::leak(Box::new([Earlier {
            size: old.len() as u64,
            sha256: sha(&old),
        }]));
        m.files = Box::leak(files.into_boxed_slice());
        let mut server = MockHttp::start().await;
        let store = ModelStore::with_source(dir.path(), &server.url(""));
        let store = Arc::new(store.unwrap().with_headroom(0));
        std::fs::create_dir_all(store.model_dir(&m)).unwrap();
        let (base, added) = (store.path(&m, &m.files[0]), store.path(&m, &m.files[1]));
        std::fs::write(&base, &weights).unwrap();
        std::fs::write(&added, &old).unwrap();

        assert!(store.installed(&m) && !store.partly(&m));
        assert_eq!(store.ready(&m).unwrap(), [base, added.clone()]);
        let size = new.len() as u64;
        assert_eq!(store.state(&m, &m.files[1]), FileState::Earlier);
        assert_eq!((store.newer(&m), store.left(&m)), (Some(size), size));
        assert!(store.verify(&m).iter().all(|(_, r)| r.is_ok()));

        // The download breaks: the old one is still there.
        let head = format!("200 OK\r\ncontent-length: {size}");
        let none = "503 Service Unavailable\r\ncontent-length: 0".to_string();
        let answers = [(head.clone(), &new[..3]), (none, &b""[..])];
        let (r, _) = pull_with(&store, m, &mut server, &answers).await;
        assert!(r.is_err());
        assert_eq!(std::fs::read(&added).unwrap(), old);
        assert!(store.ready(&m).is_ok() && store.newer(&m).is_some());

        // Only the new one comes, and is there then.
        let (r, _) = pull_with(&store, m, &mut server, &[(head, new)]).await;
        assert_eq!(r.unwrap(), ["added.gguf"]);
        assert_eq!(std::fs::read(&added).unwrap(), new);
        assert!(store.ready(&m).is_ok());
        assert_eq!((store.newer(&m), store.left(&m)), (None, 0));
        assert_eq!(store.state(&m, &m.files[1]), FileState::Present);

        // Something else of the old size is neither.
        std::fs::write(&added, b"strange").unwrap();
        assert!(store.ready(&m).is_err());
    }
}

#[cfg(unix)]
#[test]
fn a_model_in_a_folder_that_is_only_read_is_ready() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let real = vec![7u8; 64];
    let m = test_model(&[("model.gguf", &real)]);
    let store = ModelStore::new(dir.path());
    let folder = store.path(&m, &m.files[0]);
    let folder = folder.parent().unwrap();
    std::fs::create_dir_all(folder).unwrap();
    std::fs::write(folder.join("model.gguf"), &real).unwrap();
    let may = |mode| {
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    may(0o555);
    let paths = store.ready(&m);
    may(0o755);
    assert_eq!(paths.unwrap(), [folder.join("model.gguf")]);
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
fn a_mirror_is_named_and_as_safe_as_the_real_one() {
    let mirror = |at: &str| {
        let store = ModelStore::new("models").with_mirror(at)?;
        Ok::<_, StoreError>(store.mirror().map(str::to_string))
    };
    assert_eq!(ModelStore::new("models").mirror(), None);
    assert_eq!(mirror("https://huggingface.co/").unwrap(), None);
    assert_eq!(
        mirror("https://hf-mirror.com").unwrap().as_deref(),
        Some("hf-mirror.com")
    );
    for bad in ["http://hf-mirror.com", "hf-mirror.com", ""] {
        assert!(matches!(mirror(bad), Err(StoreError::Config(_))), "{bad}");
    }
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

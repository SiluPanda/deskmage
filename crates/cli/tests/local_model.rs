//! A request in words, carried out on the simulated desktop by a planning
//! model that deskmage runs itself: from the model's files in the store,
//! through a llama-server (played by this test binary, which runs itself
//! again), to the control pressed.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use deskmage_bench::rig::Rig;
use deskmage_bench::sim::SimConfig;
use deskmage_brain::models::catalog::{CatalogFile, CatalogModel, FileRole, Job, Release, Runtime};
use deskmage_brain::models::store::{ModelStore, hash_file};
use deskmage_brain::planner::Planner;
use deskmage_brain::task::{Task, TaskConfig, TaskOutcome};
use deskmage_cli::models;
use serde_json::Value;

/// Not a test: llama-server, when this binary is run as it.
#[test]
fn llama_server() {
    if let Ok(port) = std::env::var("DESKMAGE_LLAMA_PORT") {
        let file = |name| std::fs::read(std::env::var(name).unwrap()).unwrap();
        assert_eq!(file("DESKMAGE_LLAMA_MODEL"), WEIGHTS);
        assert_eq!(file("DESKMAGE_LLAMA_LORA"), ADDED);
        let listener = TcpListener::bind(format!("127.0.0.1:{port}")).unwrap();
        println!("main: model loaded");
        for conn in listener.incoming().flatten() {
            answer(conn);
        }
    }
}

const WEIGHTS: &[u8] = b"all that a tiny model knows";
const ADDED: &[u8] = b"and what it learned about desktops";

/// What the tiny model does: it presses the note's row, and once it sees
/// that it did, says so.
fn next(asked: &str) -> String {
    if asked.contains("- press \"Trip ideas\"") {
        return "done The note is open.\n".into();
    }
    let row = asked
        .lines()
        .find(|l| l.contains(" row \"Trip ideas"))
        .unwrap_or_else(|| panic!("no such row:\n{asked}"));
    format!("press {} \"Trip ideas\"\n", row.split(' ').next().unwrap())
}

fn answer(mut conn: TcpStream) {
    let mut reader = BufReader::new(conn.try_clone().unwrap());
    let key = format!("Bearer {}", std::env::var("LLAMA_API_KEY").unwrap());
    let (mut len, mut known) = (0, false);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            len = v.trim().parse().unwrap();
        }
        known |= line.trim_end().ends_with(&key);
        if line == "\r\n" {
            break;
        }
    }
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).unwrap();
    assert!(known, "asked without the key it was started with");
    let v: Value = serde_json::from_slice(&body).unwrap();
    let e = serde_json::json!({ "choices": [{
        "delta": { "content": next(v["messages"][1]["content"].as_str().unwrap()) },
        "finish_reason": "stop",
    }] });
    let _ = write!(
        conn,
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n\
         data: {e}\n\ndata: [DONE]\n\n"
    );
}

/// A `llama-server` in `dir`: this binary, given the port and the files it
/// was told of.
fn program(dir: &Path) -> PathBuf {
    let me = std::env::current_exe().unwrap();
    let path = dir.join("llama-server");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\n\
             while [ $# -gt 0 ]; do\n\
             case \"$1\" in\n\
             --port) DESKMAGE_LLAMA_PORT=$2 ;;\n\
             --model) DESKMAGE_LLAMA_MODEL=$2 ;;\n\
             --lora) DESKMAGE_LLAMA_LORA=$2 ;;\n\
             esac\n\
             shift\n\
             done\n\
             export DESKMAGE_LLAMA_PORT DESKMAGE_LLAMA_MODEL DESKMAGE_LLAMA_LORA\n\
             exec '{}' llama_server --exact --nocapture\n",
            me.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, PermissionsExt::from_mode(0o755)).unwrap();
    path
}

/// The tiny model's catalog entry, its files already in `store`.
fn installed(store: &ModelStore) -> CatalogModel {
    let folder = store.dir().join("tiny");
    std::fs::create_dir_all(&folder).unwrap();
    let file = |name: &'static str, data: &[u8], role, release| {
        let path = folder.join(name);
        std::fs::write(&path, data).unwrap();
        CatalogFile {
            path: name,
            size: data.len() as u64,
            sha256: Box::leak(hash_file(&path).unwrap().into_boxed_str()),
            role,
            release,
            earlier: &[],
        }
    };
    let added = Release {
        repo: "acme/tiny-desktops",
        tag: "v1",
    };
    CatalogModel {
        id: "tiny",
        job: Job::Plan,
        repo: "acme/tiny-GGUF",
        revision: "0123456789abcdef0123456789abcdef01234567",
        license: "Apache-2.0",
        params: "tiny",
        runtime: Runtime::LlamaServer,
        style: None,
        files: Box::leak(Box::new([
            file("tiny.gguf", WEIGHTS, FileRole::Model, None),
            file("desktops.gguf", ADDED, FileRole::Adapter, Some(added)),
        ])),
        summary: "",
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_local_model_carries_out_a_request_in_words() {
    let dir = tempfile::tempdir().unwrap();
    let store = ModelStore::new(dir.path().join("models"));
    let m = installed(&store);
    let program = program(dir.path());
    let planner = models::local_planner(&store, &m, Some(&program)).unwrap();
    assert_eq!((planner.name(), planner.model()), ("local", "tiny"));

    let mut rig = Rig::basic(SimConfig::default());
    rig.start_frames();
    rig.wait_frames(2).await;
    assert_ne!(rig.sim.selected_title().as_deref(), Some("Trip ideas"));
    let (config, secrets) = (TaskConfig::default(), Default::default());
    let report = Task {
        planner: Some(&planner),
        ..Task::new(&rig.engine, &config, &secrets)
    }
    .run("open my trip ideas note")
    .await;
    assert_eq!(
        report.outcome,
        TaskOutcome::Done {
            summary: "The note is open.".into()
        },
        "{report:?}"
    );
    assert_eq!(report.turns.len(), 2);
    assert_eq!(rig.sim.selected_title().as_deref(), Some("Trip ideas"));

    // Changed on disk since: it does not run.
    std::fs::write(store.path(&m, &m.files[0]), b"not what was downloaded!!!!").unwrap();
    let e = models::local_planner(&store, &m, Some(&program))
        .err()
        .expect("refused");
    assert!(e.contains("is not the pinned file"), "{e}");
}

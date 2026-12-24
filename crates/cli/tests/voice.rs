//! `deskmage voice --sim`, end to end: the real binary, with its simulated
//! desktop and sound device, against a mock Gemini Live service on this
//! machine. The key is a stand-in from the environment (so the keychain is
//! never read); there is no network, microphone or speaker.

use std::process::Stdio;
use std::time::Duration;

use deskmage_bench::audio::{room, speech};
use deskmage_bench::rng::SplitMix64;
use deskmage_brain::live::mock::{MockServer, Received};
use deskmage_cli::voice::wav_bytes;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{ChildStdout, Command};

const KEY: &str = "test-key-c0ffee-not-a-real-one";
const WAIT: Duration = Duration::from_secs(10);

/// The next event named `name` on the session's stdout, skipping others;
/// every line is JSON and none shows the key.
async fn event(lines: &mut Lines<BufReader<ChildStdout>>, name: &str) -> Value {
    loop {
        let line = tokio::time::timeout(WAIT, lines.next_line())
            .await
            .unwrap_or_else(|_| panic!("no {name} event"))
            .expect("stdout")
            .expect("the session runs");
        assert!(!line.contains(KEY), "{line}");
        let v: Value = serde_json::from_str(&line).expect("a JSON line");
        if v["event"] == name {
            return v;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_voice_session_on_the_simulated_desktop_end_to_end() {
    let mut server = MockServer::start().await;
    let dir = std::env::temp_dir().join(format!("deskmage-voice-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let wav = dir.join("mic.wav");
    let mut rng = SplitMix64::new(11);
    let words = ["scroll", "down", "to", "the", "bottom"];
    let mic = [
        room(8000, -62.0, &mut rng),
        speech(&words, -24.0, None, &mut rng).0,
    ]
    .concat();
    std::fs::write(&wav, wav_bytes(&mic)).unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_deskmage"))
        .args(["voice", "--sim", "--backend", "gemini", "--url"])
        .arg(server.url("/live"))
        .arg("--mic")
        .arg(&wav)
        .env("GEMINI_API_KEY", KEY)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut stderr = child.stderr.take().unwrap();
    let stderr = tokio::spawn(async move {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s).await;
        s
    });

    // The key goes in the header, never in the URL.
    let mut conn = server.accept().await;
    assert_eq!(conn.header("x-goog-api-key"), Some(KEY));
    assert!(!conn.path.contains(KEY));
    let setup = conn.recv().await;
    let decls = &setup["setup"]["tools"][0]["functionDeclarations"];
    assert_eq!(decls[0]["name"], "act");
    assert_eq!(decls[0]["behavior"], "NON_BLOCKING");
    conn.send(json!({ "setupComplete": {} })).await;
    event(&mut lines, "ready").await;

    // The file plays into the microphone: its audio reaches the model,
    // and the endpointer hears the speech in it.
    let audio = conn.recv_with("realtimeInput").await;
    assert_eq!(
        audio["realtimeInput"]["audio"]["mimeType"],
        "audio/pcm;rate=16000"
    );
    event(&mut lines, "user_speaking").await;
    conn.send(json!({ "serverContent": { "inputTranscription": { "text": "scroll down" } } }))
        .await;
    event(&mut lines, "user_done").await;
    let instant = event(&mut lines, "instant").await;
    assert_eq!(instant["status"]["status"], "completed", "{instant}");

    // A call from the model runs on the simulated desktop.
    conn.send(json!({ "toolCall": { "functionCalls": [{
        "id": "t1", "name": "act",
        "args": { "actions": [{ "op": "press", "target": { "label": "New Note" } }] },
    }] } }))
    .await;
    let r = conn.recv_with("toolResponse").await;
    let fr = &r["toolResponse"]["functionResponses"][0];
    assert_eq!(fr["id"], "t1");
    assert_eq!(fr["response"]["status"], "completed", "{fr}");
    assert_eq!(event(&mut lines, "acted").await["call"], "t1");

    // A typed line goes to the model as text.
    stdin.write_all(b"what is on the screen?\n").await.unwrap();
    loop {
        let v = conn.recv_with("realtimeInput").await;
        if v["realtimeInput"]["text"] == "what is on the screen?" {
            break;
        }
    }

    // The end of input ends the session: the connection closes, and the
    // process exits cleanly with its numbers.
    drop(stdin);
    loop {
        if let Received::Close(_) = conn.next().await {
            break;
        }
    }
    let status = tokio::time::timeout(WAIT, child.wait())
        .await
        .expect("the process exits")
        .unwrap();
    while let Ok(Some(line)) = lines.next_line().await {
        assert!(!line.contains(KEY), "{line}");
    }
    let err = stderr.await.unwrap();
    assert!(status.success(), "{err}");
    assert!(!err.contains(KEY), "{err}");
    assert!(err.contains("Gemini key from GEMINI_API_KEY"), "{err}");
    let end: Value = err
        .lines()
        .find_map(|l| serde_json::from_str(l).ok())
        .expect("the session's numbers");
    assert_eq!(end["ended"], "end of input");
    let stats = &end["stats"];
    assert_eq!(stats["instant_runs"], 1, "{stats}");
    assert_eq!(stats["model_calls"], 1, "{stats}");
    // The endpoint, on the device's clock: the usual pause, since the
    // model's transcript carries no timing.
    let endpoint = stats["last_endpoint_ms"].as_f64().unwrap();
    assert!((290.0..=330.0).contains(&endpoint), "{stats}");
    let _ = std::fs::remove_dir_all(&dir);
}

//! The model server's life, with this test binary playing the server (it
//! runs itself again, as `fake_model_server`): ready when its output says
//! so, its failures explained, and, dropped or timed out, stopped with
//! everything it started. Then the local planner's use of one. Each fake
//! process checks in on a socket the test holds; the socket closing is how
//! the test knows the process is gone (no waiting by the clock).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use deskmage_brain::grounder::{HttpGrounder, HttpGrounderConfig, PromptStyle};
use deskmage_brain::models::{Keeper, ModelServer, PASSED_ENV, ServerError, ServerSpec, kept};
use deskmage_brain::planner::local::LocalPlanner;
use deskmage_brain::planner::{PlanOutcome, PlanRequest, Planner, PlannerError, TaskView};
use deskmage_core::geometry::{NormPoint, Rect};
use deskmage_core::ground::Grounder;
use deskmage_core::privacy::{MaskedFrame, PixelFormat, RawFrame, SecureFieldMask};
use regex::Regex;

/// Runs only the fake, and lets it print.
const FAKE_ARGS: [&str; 3] = ["fake_model_server", "--exact", "--nocapture"];

/// Not a test: the fake server, when this binary is run as one.
#[test]
fn fake_model_server() {
    if let Ok(mode) = std::env::var("DESKMAGE_FAKE_MODE") {
        fake_main(&mode);
    }
}

fn fake_main(mode: &str) {
    let watch = std::env::var("DESKMAGE_FAKE_WATCH").expect("a watch address");
    let checked_in = TcpStream::connect(&watch).expect("the test listens");
    match mode {
        "fail" => {
            eprintln!("error: failed to open model file 'missing.gguf'");
            std::process::exit(3);
        }
        "serve" => {
            // A helper, as a server might start: it must stop with it.
            let mut helper = std::process::Command::new(std::env::current_exe().unwrap())
                .args(FAKE_ARGS)
                .env("DESKMAGE_FAKE_MODE", "linger")
                .env("DESKMAGE_FAKE_WATCH", &watch)
                .spawn()
                .expect("the helper starts");
            std::thread::spawn(move || helper.wait());
            let port: u16 = std::env::var("DESKMAGE_FAKE_PORT")
                .unwrap()
                .parse()
                .unwrap();
            let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
            let mut names: Vec<String> = std::env::vars().map(|(k, _)| k).collect();
            names.sort();
            // On the same stream as "model loaded": two streams are read side by
            // side, and what is on the other one may come after it.
            eprintln!("env: {}", names.join(","));
            println!("loading the model");
            eprintln!("main: model loaded");
            for conn in listener.incoming().flatten() {
                std::thread::spawn(move || answer(conn));
            }
        }
        "plan" => {
            let port = std::env::var("DESKMAGE_FAKE_PORT").unwrap();
            let listener = TcpListener::bind(format!("127.0.0.1:{port}")).unwrap();
            println!("main: model loaded");
            for conn in listener.incoming().flatten() {
                let go = checked_in.try_clone().unwrap();
                std::thread::spawn(move || plan(conn, go));
            }
        }
        // "silent" (never ready) and "linger" (the helper).
        _ => loop {
            std::thread::park();
        },
    }
}

/// A request's first line and body. One without the key this server was
/// started with is refused, as llama-server does.
fn request(conn: &TcpStream) -> Option<(String, Vec<u8>)> {
    let key = std::env::var("DESKMAGE_FAKE_KEY").unwrap();
    assert!(key.len() >= 32, "{key}");
    let mut known = false;
    let mut reader = BufReader::new(conn.try_clone().unwrap());
    let mut len = 0usize;
    let mut first = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return None;
        }
        if first.is_empty() {
            first = line.clone();
        }
        if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            len = v.trim().parse().unwrap_or(0);
        }
        known |= line
            .trim_end()
            .eq_ignore_ascii_case(&format!("authorization: Bearer {key}"));
        if line == "\r\n" {
            break;
        }
    }
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).unwrap();
    if !known {
        let e = r#"{"error":{"message":"Invalid API Key"}}"#;
        let _ = write!(
            &mut &*conn,
            "HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{e}",
            e.len()
        );
        return None;
    }
    Some((first, body))
}

/// One request: a point, for any chat completion.
fn answer(mut conn: TcpStream) {
    let Some((first, _)) = request(&conn) else {
        return;
    };
    let reply = if first.starts_with("POST /v1/chat/completions") {
        r#"{"choices":[{"message":{"role":"assistant","content":"{\"x\": 250, \"y\": 750}"}}]}"#
    } else {
        r#"{"error":{"message":"no such route"}}"#
    };
    let _ = write!(
        conn,
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
        reply.len()
    );
}

/// One planner request, answered as llama-server streams it: a note, then
/// who answered. A task to do "slowly" gets the rest when the test says
/// `go`; one to "crash" ends the process instead.
fn plan(mut conn: TcpStream, mut go: TcpStream) {
    let Some((first, body)) = request(&conn) else {
        return;
    };
    assert!(first.starts_with("POST /v1/chat/completions"), "{first}");
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["stream"], true);
    assert_eq!(v["temperature"], 0.0);
    assert_eq!(v["chat_template_kwargs"]["enable_thinking"], false);
    let asked = v["messages"][1]["content"].as_str().unwrap().to_string();
    if asked.contains("crash") {
        std::process::exit(9);
    }
    let _ = write!(
        conn,
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n"
    );
    let mut say = |text: &str, end: Option<&str>| {
        let e = serde_json::json!({
            "choices": [{ "delta": { "content": text }, "finish_reason": end }],
        });
        let _ = write!(conn, "data: {e}\n\n");
        let _ = conn.flush();
    };
    say("note \"asked\"\n", None);
    if asked.contains("slowly") {
        let _ = go.read_exact(&mut [0u8; 1]);
    }
    say(&format!("done by {}", std::process::id()), Some("stop"));
    let _ = write!(conn, "data: [DONE]\n\n");
}

fn spec(mode: &str, watch: &Watch) -> ServerSpec {
    ServerSpec {
        program: std::env::current_exe().unwrap(),
        args: FAKE_ARGS.map(String::from).into(),
        env: vec![
            ("DESKMAGE_FAKE_MODE".into(), mode.into()),
            ("DESKMAGE_FAKE_PORT".into(), "{port}".into()),
            ("DESKMAGE_FAKE_KEY".into(), "{key}".into()),
            ("DESKMAGE_FAKE_WATCH".into(), watch.addr.clone()),
        ],
        ready: Regex::new("model loaded").unwrap(),
        start_timeout: Duration::from_secs(30),
        api_path: "/v1".into(),
    }
}

/// Where the fake processes check in.
struct Watch {
    addr: String,
    arrivals: mpsc::Receiver<TcpStream>,
    conns: Vec<TcpStream>,
}

impl Watch {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (tx, arrivals) = mpsc::channel();
        std::thread::spawn(move || {
            for c in listener.incoming().flatten() {
                if tx.send(c).is_err() {
                    break;
                }
            }
        });
        Watch {
            addr,
            arrivals,
            conns: Vec::new(),
        }
    }

    /// `n` more processes have checked in.
    fn arrived(&mut self, n: usize) {
        for _ in 0..n {
            let c = self
                .arrivals
                .recv_timeout(Duration::from_secs(30))
                .expect("the process checked in");
            self.conns.push(c);
        }
    }

    /// Every process that checked in has exited (its socket closed).
    fn all_gone(&mut self) -> bool {
        self.conns.iter_mut().all(|c| {
            c.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
            let mut b = [0u8; 1];
            match c.read(&mut b) {
                Ok(0) => true,
                Ok(_) => false,
                Err(e) => e.kind() == std::io::ErrorKind::ConnectionReset,
            }
        })
    }
}

fn frame() -> MaskedFrame {
    let raw = RawFrame::new(
        64,
        32,
        64,
        PixelFormat::Luma8,
        vec![200; 64 * 32],
        Rect::new(0.0, 0.0, 640.0, 320.0),
    )
    .unwrap();
    SecureFieldMask::new().apply(raw)
}

/// `ps` knows nothing of `pid` (it exited and was reaped: no zombie).
#[cfg(unix)]
fn reaped(pid: u32) -> bool {
    let out = std::process::Command::new("/bin/ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().is_empty()
}

#[test]
fn a_model_server_is_ready_when_it_says_so_and_stops_with_all_it_started() {
    let mut watch = Watch::new();
    let server = ModelServer::start(&spec("serve", &watch)).unwrap();
    watch.arrived(2);
    let url = server.url().to_string();
    assert_eq!(url, format!("http://127.0.0.1:{}/v1", server.port()));
    let output = server.recent_output();
    assert!(
        output.iter().any(|l| l.contains("model loaded")),
        "{output:?}"
    );
    // Only what it needs from this process's environment (macOS adds its
    // text encoding to every process it starts).
    let env = output.iter().find_map(|l| l.strip_prefix("env: ")).unwrap();
    for name in env.split(',') {
        assert!(
            PASSED_ENV.contains(&name)
                || ["PATH", "__CF_USER_TEXT_ENCODING"].contains(&name)
                || name.starts_with("DESKMAGE_FAKE_"),
            "{name} was passed on"
        );
    }
    // A grounder gets its answer through it.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut cfg = HttpGrounderConfig::new(&url, "fake", PromptStyle::Holo);
    // Nobody else does: the key is this run's own, and not in what the
    // server prints.
    let stranger = HttpGrounder::new(cfg.clone()).unwrap();
    let refused = rt.block_on(stranger.ground(&frame(), "the Save button"));
    assert!(
        matches!(&refused, Err(e) if e.to_string().contains("Invalid API Key")),
        "{refused:?}"
    );
    cfg.key = Some(server.key().clone());
    let g = HttpGrounder::new(cfg).unwrap();
    let got = rt.block_on(g.ground(&frame(), "the Save button")).unwrap();
    assert_eq!(got.at, NormPoint::new(250, 750).unwrap());
    let pid = server.pid();
    drop(server);
    assert!(watch.all_gone(), "the server and its helper stopped");
    #[cfg(unix)]
    assert!(reaped(pid));
    #[cfg(not(unix))]
    let _ = pid;
    assert!(TcpStream::connect(url.trim_start_matches("http://").trim_end_matches("/v1")).is_err());
}

#[test]
fn a_server_that_fails_to_load_says_why() {
    let mut watch = Watch::new();
    match ModelServer::start(&spec("fail", &watch)) {
        Err(ServerError::Exited { status, output }) => {
            assert!(status.contains('3'), "{status}");
            assert!(output.contains("failed to open model file"), "{output}");
        }
        Err(e) => panic!("{e}"),
        Ok(_) => panic!("it failed"),
    }
    watch.arrived(1);
    assert!(watch.all_gone());
}

#[test]
fn a_server_that_never_gets_ready_is_stopped_at_the_deadline() {
    let mut watch = Watch::new();
    let mut s = spec("silent", &watch);
    s.start_timeout = Duration::from_secs(2);
    let started = Instant::now();
    match ModelServer::start(&s) {
        Err(ServerError::Timeout { secs, .. }) => assert_eq!(secs, 2),
        Err(e) => panic!("{e}"),
        Ok(_) => panic!("it never said it was ready"),
    }
    assert!(started.elapsed() >= Duration::from_secs(2));
    watch.arrived(1);
    assert!(watch.all_gone(), "stopped at the deadline");
}

#[test]
fn a_program_that_is_not_there_is_named() {
    let watch = Watch::new();
    let mut s = spec("serve", &watch);
    s.program = "/nonexistent/llama-server".into();
    let e = ModelServer::start(&s).err().expect("no such program");
    assert!(
        matches!(&e, ServerError::Spawn { program, .. } if program == "/nonexistent/llama-server"),
        "{e}"
    );
}

#[test]
fn llama_servers_arguments_keep_it_on_this_machine() {
    let program = || "/opt/homebrew/bin/llama-server".into();
    let sees = ServerSpec::llama_vision(
        program(),
        std::path::Path::new("/m/Deixis-0.8B-Q4_K_M.gguf"),
        std::path::Path::new("/m/mmproj-Deixis-0.8B-F16.gguf"),
    );
    let reads = ServerSpec::llama_text(program(), std::path::Path::new("/m/plans.gguf"), 16_384);
    let trained = reads
        .clone()
        .named("desk")
        .with_adapter(std::path::Path::new("/m/desk.gguf"));
    let args = trained.args.join(" ");
    assert!(args.ends_with("--alias desk --lora /m/desk.gguf"), "{args}");
    let (vision, text) = (sees.args.join(" "), reads.args.join(" "));
    assert!(vision.contains("--model /m/Deixis-0.8B-Q4_K_M.gguf"));
    assert!(vision.contains("--mmproj /m/mmproj-Deixis-0.8B-F16.gguf"));
    assert!(text.contains("--model /m/plans.gguf"));
    assert!(!text.contains("--mmproj") && !text.contains("--lora"));
    assert!(text.contains("--ctx-size 16384") && text.contains("--jinja"));
    for s in [&sees, &reads] {
        let args = s.args.join(" ");
        assert!(args.contains("--host 127.0.0.1 --port {port}"), "{args}");
        // The key goes in its environment, which others cannot read.
        assert!(!args.contains("key"), "{args}");
        assert!(s.env.contains(&("LLAMA_API_KEY".into(), "{key}".into())));
        assert!(s.ready.is_match("srv    operator(): model loaded"));
        assert!(s.ready.is_match(
            "main: server is listening on http://127.0.0.1:8080 - starting the main loop"
        ));
        // Before the model is loaded: not ready.
        assert!(
            !s.ready
                .is_match("main: HTTP server is listening, hostname: 127.0.0.1, port: 8080")
        );
    }
}

/// A request to plan `task`.
fn to_plan(task: &str) -> PlanRequest {
    PlanRequest {
        system: String::new(),
        turns: Vec::new(),
        max_tokens: 1024,
        task: Some(TaskView {
            request: task.into(),
            ..TaskView::default()
        }),
        grammar: None,
    }
}

/// Which process answered `task`.
async fn answered(p: &LocalPlanner, task: &str) -> Result<String, PlannerError> {
    let out: PlanOutcome = p.plan(&to_plan(task)).await?.finish().await?;
    let said = out.reply.text;
    Ok(said
        .split_once("Done: by ")
        .unwrap_or_else(|| panic!("{said}"))
        .1
        .trim()
        .to_string())
}

/// On its own thread, off the runtime's: whether every process ended.
async fn all_gone(mut watch: Watch) -> (Watch, bool) {
    tokio::task::spawn_blocking(move || {
        let gone = watch.all_gone();
        (watch, gone)
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_local_planner_loads_its_model_once_and_when_first_asked() {
    let mut watch = Watch::new();
    let p = LocalPlanner::new("tiny", spec("plan", &watch));
    assert_eq!((p.name(), p.model(), p.sees()), ("local", "tiny", false));
    assert!(watch.arrivals.try_recv().is_err(), "nothing is started yet");
    let first = answered(&p, "open the notes").await.unwrap();
    let second = answered(&p, "close them").await.unwrap();
    assert_eq!(first, second, "one server answered both");
    watch.arrived(1);
    assert!(watch.arrivals.try_recv().is_err(), "only one was started");
    drop(p);
    assert!(all_gone(watch).await.1, "it stops with its planner");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_local_model_is_unloaded_and_loads_again_when_asked() {
    let mut watch = Watch::new();
    let p = LocalPlanner::new("tiny", spec("plan", &watch)).with_idle(Duration::from_millis(300));
    let first = answered(&p, "open the notes").await.unwrap();
    watch.arrived(1);
    let (mut watch, gone) = all_gone(watch).await;
    assert!(gone, "unloaded when idle");
    let second = answered(&p, "close them").await.unwrap();
    assert_ne!(first, second, "a new server");
    watch.arrived(1);
    drop(p);
    assert!(all_gone(watch).await.1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reply_being_written_keeps_its_model_loaded() {
    let mut watch = Watch::new();
    let p = LocalPlanner::new("tiny", spec("plan", &watch)).with_idle(Duration::from_millis(100));
    let mut reply = p.plan(&to_plan("do it slowly")).await.unwrap();
    watch.arrived(1);
    assert_eq!(reply.text.recv().await.as_deref(), Some("Note: asked\n"));
    // Idle for long: it is let go of, but the reply still holds it.
    let started = tokio::time::Instant::now();
    tokio::select! {
        t = reply.text.recv() => panic!("it was cut off: {t:?}"),
        () = tokio::time::sleep_until(started + Duration::from_millis(600)) => {}
    }
    watch.conns[0].write_all(b"g").unwrap();
    let out = reply.finish().await.unwrap();
    assert!(out.reply.text.contains("Done: by "), "{}", out.reply.text);
    // The reply has ended, and nothing else holds the model.
    assert!(all_gone(watch).await.1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_local_model_whose_server_died_gets_one_fresh_start() {
    let mut watch = Watch::new();
    let p = LocalPlanner::new("tiny", spec("plan", &watch));
    let first = answered(&p, "open the notes").await.unwrap();
    // It takes every server down: the one that was running, and the fresh
    // start; then the error is told.
    let e = answered(&p, "crash").await.unwrap_err();
    assert!(matches!(e, PlannerError::Connect(_)), "{e}");
    watch.arrived(2);
    // The next question starts another.
    let third = answered(&p, "close them").await.unwrap();
    assert_ne!(first, third);
    watch.arrived(1);
    drop(p);
    assert!(all_gone(watch).await.1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_local_model_that_does_not_load_says_why() {
    let watch = Watch::new();
    let p = LocalPlanner::new("tiny", spec("fail", &watch));
    let e = answered(&p, "open the notes")
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("failed to open model file"), "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_model_that_is_kept_loaded_is_not_loaded_again() {
    let mut watch = Watch::new();
    let dir = tempfile::tempdir().unwrap();
    let spec = spec("plan", &watch);
    let planner = || LocalPlanner::new("tiny", spec.clone()).with_kept_in(dir.path().into());
    assert!(kept(&spec, dir.path()).is_none());
    let start = || {
        let (spec, dir) = (spec.clone(), dir.path().to_path_buf());
        tokio::task::spawn_blocking(move || Keeper::start(&spec, &dir))
    };
    let keeper = start().await.unwrap().unwrap();
    watch.arrived(1);
    let e = start().await.unwrap().err().unwrap();
    assert!(e.contains("another `deskmage models keep`"), "{e}");
    // Two planners ask it, and end without ending it.
    let first = answered(&planner(), "open the notes").await.unwrap();
    let second = answered(&planner(), "close them").await.unwrap();
    assert_eq!(first, second);
    assert!(watch.arrivals.try_recv().is_err(), "nothing else started");
    // Another model is not what is kept.
    let mut other = spec.clone();
    other.args.push("--other".into());
    assert!(kept(&other, dir.path()).is_none());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for f in std::fs::read_dir(dir.path()).unwrap().flatten() {
            let mode = f.metadata().unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "{:?}", f.path());
        }
    }
    // One whose server died: the planner loads its own.
    let p = planner();
    let e = answered(&p, "crash").await.unwrap_err();
    assert!(matches!(e, PlannerError::Connect(_)), "{e}");
    watch.arrived(1);
    let third = answered(&p, "open the notes").await;
    assert!(matches!(third, Err(PlannerError::Connect(_)) | Ok(_)));
    drop((p, keeper));
    // A note without its keeper is no use.
    assert!(kept(&spec, dir.path()).is_none());
    let fourth = answered(&planner(), "open the notes").await.unwrap();
    assert_ne!(first, fourth);
}

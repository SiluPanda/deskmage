//! End-to-end: the `deskmage` binary and the daemon over a real socket.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

const PLAN: &str = r#"[
  {"op": "focus_or_click", "target": {"label": "Search"}},
  {"op": "type", "text": "groceries", "clear_first": true},
  {"op": "wait_for", "any": [{"ax_changed": true}, {"frame_diff_pct": 1.5}], "timeout_ms": 1500}
]"#;

/// Tests never drive the real desktop: `daemon`, `run` and `voice` must
/// be simulated (`--sim`) or confined to a test app (`--scope-pid`).
/// Whether this OS has a native backend, so that `daemon`, `run`, `voice`
/// and `task` would drive its real desktop.
const NATIVE: bool = cfg!(any(target_os = "macos", target_os = "linux", windows));

/// A models folder with nothing in it.
const NO_MODELS: &str = concat!(env!("CARGO_TARGET_TMPDIR"), "/no-models");

fn assert_contained(args: &[&str]) {
    let drives = matches!(args.first(), Some(&"daemon" | &"run" | &"voice" | &"task"))
        || args.starts_with(&["playbook", "run"]);
    if drives {
        assert!(
            args.iter().any(|a| *a == "--sim" || *a == "--scope-pid"),
            "a test must not start deskmage on the real desktop: {args:?}"
        );
    }
}

fn deskmage(args: &[&str], stdin: &str) -> Output {
    deskmage_env(args, stdin, &[])
}

/// With environment variables set for it.
fn deskmage_env(args: &[&str], stdin: &str, env: &[(&str, &Path)]) -> Output {
    if NATIVE {
        assert_contained(args);
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_deskmage"))
        .args(args)
        // Never a model installed on this machine, nor a mirror it uses.
        .env("DESKMAGE_MODELS", NO_MODELS)
        .env_remove("HF_ENDPOINT")
        .envs(env.iter().map(|(k, v)| (*k, *v)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// Everything a run printed, for an assert's message: a failure shows the
/// report on stdout as well as the progress and errors on stderr.
fn both(out: &Output) -> String {
    format!(
        "--- stdout:\n{}\n--- stderr:\n{}",
        text(&out.stdout),
        text(&out.stderr)
    )
}

#[test]
fn check_validates_plans_and_fails_with_a_location() {
    let ok = deskmage(&["check"], PLAN);
    assert!(ok.status.success(), "{}", both(&ok));
    assert!(
        text(&ok.stdout).ends_with("ok: 3 action(s), background mode\n"),
        "{}",
        text(&ok.stdout)
    );

    let bad = deskmage(
        &["check", "-"],
        "{\"op\":\"observe\"}\n{\"op\":\"observe\"} rm -rf ~\n",
    );
    assert_eq!(bad.status.code(), Some(1), "{}", both(&bad));
    assert!(
        text(&bad.stdout).contains("line 2"),
        "{}",
        text(&bad.stdout)
    );

    let guide = deskmage(&["check", "--mode", "guide"], PLAN);
    assert_eq!(guide.status.code(), Some(1), "{}", both(&guide));
}

#[test]
fn firewall_shows_the_tier_and_why() {
    let out = deskmage(
        &[
            "firewall",
            r#"{"op":"key","combo":"Return"}"#,
            "--app",
            "com.apple.Terminal",
            "--terminal-line",
            "% rm -rf ~",
        ],
        "",
    );
    assert!(out.status.success(), "{}", both(&out));
    assert!(
        text(&out.stdout).starts_with("RED\n"),
        "{}",
        text(&out.stdout)
    );
    let press = r#"{"op":"press","target":{"label":"Submit"}}"#;
    for (request, tier) in [
        ("answer the RSVP and submit it", "YELLOW\n"),
        ("answer the RSVP", "RED\n"),
        ("answer the RSVP, but don't submit it", "RED\n"),
    ] {
        let on = ["--label", "Submit", "--role", "AXButton"];
        let args = [&["firewall", press, "--request", request], &on[..]].concat();
        let out = text(&deskmage(&args, "").stdout);
        assert!(out.starts_with(tier), "{request}: {out}");
    }
    let json = deskmage(&["firewall", r#"{"op":"observe"}"#, "--json"], "");
    let v: Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(v["tier"], "green");
}

/// The demo as a newcomer runs it, with no key and no permission: every
/// act shows, every check holds, and nothing is left behind.
#[test]
fn the_demo_shows_every_act_and_checks_itself() {
    let out = deskmage(&["demo", "--no-input"], "");
    let stdout = text(&out.stdout);
    assert!(out.status.success(), "{stdout}\n{}", text(&out.stderr));
    // Six acts, and the closing line.
    assert_eq!(stdout.matches("every check held").count(), 7, "{stdout}");
    for shown in [
        "1/6 · Instant commands",
        "not an instant command: a planner takes it whole",
        "2/6 · The risk firewall",
        "No one is at the keyboard to allow it.",
        "Denied, so nothing was sent",
        "The shell ran nothing.",
        "back as they were, byte for byte",
        "3/6 · Saved tasks",
        "the Trip ideas note is open in",
        "4/6 · Shadow tools",
        "in 1 action instead of 36",
        "5/6 · Aim checks",
        "snapped to the control",
        "read off the screen on this device: on target",
        "6/6 · Six clocks",
        "ui_settled",
        "6 acts shown, and every check held.",
        "The demo's temporary files are gone.",
    ] {
        assert!(stdout.contains(shown), "{shown:?} is missing:\n{stdout}");
    }
    // Not a terminal: no colors, and nothing asked.
    assert!(!stdout.contains('\x1b'), "{stdout}");
    assert!(!stdout.contains("Allow it?"), "{stdout}");
}

#[test]
fn the_demo_runs_the_acts_it_is_named() {
    // Outside a terminal it asks nothing, even without --no-input.
    let out = deskmage(&["demo", "aim"], "y\n");
    let stdout = text(&out.stdout);
    assert!(out.status.success(), "{stdout}\n{}", text(&out.stderr));
    assert!(stdout.contains("1/1 · Aim checks"), "{stdout}");
    assert!(!stdout.contains("Instant commands"), "{stdout}");
    assert!(
        stdout.contains("1 act shown, and every check held."),
        "{stdout}"
    );
    let out = deskmage(&["demo", "everything"], "");
    assert_eq!(out.status.code(), Some(2), "{}", both(&out));
    assert!(
        text(&out.stderr).contains("invalid value"),
        "{}",
        text(&out.stderr)
    );
}

/// `deskmage demo | head -1`: the reader leaves after its line. The demo
/// ends too, takes its files with it, and does not look like a crash.
#[test]
fn the_demo_ends_quietly_when_its_reader_leaves() {
    use std::io::{BufRead, BufReader, Read};
    let scratch = Path::new(env!("CARGO_TARGET_TMPDIR")).join("demo-unread");
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_deskmage"))
        .args(["demo", "--no-input"])
        .env("DESKMAGE_MODELS", NO_MODELS)
        // Where its temporary folder goes: Unix, then Windows.
        .env("TMPDIR", &scratch)
        .env("TMP", &scratch)
        .env("TEMP", &scratch)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut first = String::new();
    // The reader goes at the end of this line, and its end of the pipe.
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let mut said = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut said)
        .unwrap();
    let ended = child.wait().unwrap();
    assert!(!ended.success(), "it had more to say than one line");
    assert_eq!(said, "");
    let left: Vec<_> = std::fs::read_dir(&scratch).unwrap().collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn run_sim_executes_and_reports_six_clocks() {
    let out = deskmage(&["run", "--sim"], PLAN);
    assert!(out.status.success(), "{}", both(&out));
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["status"], "completed", "{result}");
    let clocks: Value = serde_json::from_str(text(&out.stderr).lines().last().unwrap()).unwrap();
    for c in [
        "endpoint",
        "feedback",
        "pointer",
        "action",
        "ui_settled",
        "done",
    ] {
        assert!(
            clocks[format!("{c}_us")].is_number(),
            "{c} missing: {clocks}"
        );
    }
    assert!(clocks["done_us"].as_i64() >= clocks["action_us"].as_i64());
}

#[test]
fn run_sim_uses_the_workspace_tools_and_red_ones_wait_for_a_human() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("sales.csv"),
        "region,amount\nwest,900\neast,1200\nwest,80\n",
    )
    .unwrap();
    let ws = dir.path().to_str().unwrap();
    let plan = r#"[
      {"op": "tool", "tool": {"name": "csv_query", "path": "sales.csv",
        "filter": [{"column": "region", "op": "eq", "value": "west"}], "output": "west.json"}},
      {"op": "tool", "tool": {"name": "json_query", "path": "west.json", "pointer": "/0/amount"}}
    ]"#;
    let out = deskmage(&["run", "--sim", "--workspace", ws], plan);
    assert!(out.status.success(), "{}", both(&out));
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["status"], "completed", "{result}");
    assert_eq!(result["steps"][0]["tier"], "yellow");
    assert_eq!(result["steps"][1]["output"]["value"], 900);
    let west: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("west.json")).unwrap())
            .unwrap();
    assert_eq!(west.as_array().unwrap().len(), 2);
    assert!(text(&out.stderr).contains("deskmage: workspace"));
    // A Red tool is refused by the sim's gate, which denies them all.
    let del = r#"[{"op": "tool", "tool": {"name": "delete", "path": "sales.csv"}}]"#;
    let out = deskmage(&["run", "--sim", "--workspace", ws], del);
    assert!(!out.status.success(), "{}", both(&out));
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        (&result["status"], &result["step"]),
        (&json!("denied"), &json!(0)),
        "{result}"
    );
    assert!(dir.path().join("sales.csv").exists());
    // Without a workspace there are no tools.
    let out = deskmage(&["run", "--sim"], del);
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        result.to_string().contains("no workspace folder"),
        "{result}"
    );
}

#[test]
fn models_lists_the_catalog_and_downloads_nothing_without_a_yes() {
    let dir = tempfile::tempdir().unwrap();
    let env = [("DESKMAGE_MODELS", dir.path())];
    let run = |args: &[&str]| deskmage_env(args, "", &env);
    let out = run(&["models"]);
    assert!(out.status.success(), "{}", both(&out));
    let list = text(&out.stdout);
    for want in [
        "Planning models",
        "deskmage-e2b",
        "Grounding models",
        "deixis-0.8b",
        "holo-3.1-0.8b",
        "deixis-4b",
        "dexter-1-0.8b",
        "not installed",
        "Apache-2.0",
        &dir.path().display().to_string(),
    ] {
        assert!(list.contains(want), "{want}: {list}");
    }
    // No terminal to ask on, no --yes: nothing is downloaded.
    let out = run(&["models", "pull", "deixis-0.8b"]);
    assert!(!out.status.success(), "{}", both(&out));
    let err = text(&out.stderr);
    assert!(err.contains("--yes") && err.contains("739.7 MB"), "{err}");
    // Without a name, it is the one that plans: a file of Google's and ours.
    let out = run(&["models", "pull"]);
    assert!(!out.status.success(), "{}", both(&out));
    let err = text(&out.stderr);
    for want in [
        "deskmage-e2b: ",
        "3.35 GB from https://huggingface.co/google/",
        "deskmage-e2b.gguf, 48.3 MB from https://github.com/SiluPanda/deskmage/releases/tag/",
        "--yes",
    ] {
        assert!(err.contains(want), "{want}: {err}");
    }
    // Where Hugging Face's own tools go, if they are told of a mirror.
    let from = |mirror: &str, args: &[&str]| {
        let env = [env[0], ("HF_ENDPOINT", Path::new(mirror))];
        deskmage_env(args, "", &env)
    };
    let out = from("https://hf-mirror.com/", &["models", "pull"]);
    assert!(!out.status.success(), "{}", both(&out));
    let err = text(&out.stderr);
    for want in [
        "3.35 GB from https://hf-mirror.com/google/",
        "hf-mirror.com is the mirror of Hugging Face that HF_ENDPOINT names",
        "deskmage-e2b.gguf, 48.3 MB from https://github.com/SiluPanda/deskmage/releases/tag/",
        "--yes",
    ] {
        assert!(err.contains(want), "{want}: {err}");
    }
    // One that is not safe is refused, but only where something is downloaded.
    let out = from("http://hf-mirror.com", &["models", "pull", "--yes"]);
    assert!(!out.status.success(), "{}", both(&out));
    let err = text(&out.stderr);
    assert!(
        err.contains("HF_ENDPOINT: ") && err.contains("must be https"),
        "{err}"
    );
    let out = from("http://hf-mirror.com", &["models"]);
    assert!(out.status.success(), "{}", both(&out));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    let out = run(&["models", "pull", "gpt-5"]);
    let err = text(&out.stderr);
    assert!(
        err.contains("deskmage knows deskmage-e2b, deixis-0.8b"),
        "{err}"
    );
    let out = run(&["models", "verify"]);
    assert!(text(&out.stdout).contains("no models are installed"));
    let out = run(&["models", "verify", "deixis-0.8b"]);
    assert!(!out.status.success(), "{}", both(&out));
    assert!(text(&out.stderr).contains("Deixis-0.8B-Q4_K_M.gguf is missing"));
    let out = run(&["models", "remove", "deixis-0.8b"]);
    assert!(text(&out.stdout).contains("was not installed"));
    let out = run(&["models", "dir"]);
    assert_eq!(text(&out.stdout).trim(), dir.path().display().to_string());
}

#[test]
fn a_local_planner_must_be_installed_first_and_be_a_planning_model() {
    let dir = tempfile::tempdir().unwrap();
    let env = [("DESKMAGE_MODELS", dir.path())];
    let task = |more: &[&str]| {
        let args = [&["task", "--sim", "--no-playbooks", "open my notes"], more].concat();
        deskmage_env(&args, "", &env)
    };
    let out = task(&["--planner", "local"]);
    assert_eq!(out.status.code(), Some(2), "{}", both(&out));
    let err = text(&out.stderr);
    assert!(
        err.contains("deskmage-e2b is not installed")
            && err.contains("deskmage models pull deskmage-e2b"),
        "{err}"
    );
    let out = task(&["--planner", "local", "--planner-model", "deixis-0.8b"]);
    let err = text(&out.stderr);
    assert!(
        err.contains("it cannot plan") && err.contains("deskmage-e2b"),
        "{err}"
    );
    // Nor can a planning model find controls.
    let out = deskmage_env(&["run", "--sim", "--grounder", "deskmage-e2b"], PLAN, &env);
    let err = text(&out.stderr);
    assert!(err.contains("it cannot be the grounder"), "{err}");
    // With none installed, or none wanted, there is no planner: it says why.
    for (more, why) in [
        (&[][..], "`deskmage models pull` gets one"),
        (&["--planner", "none"], "--planner none turns it off"),
    ] {
        let out = task(more);
        assert_eq!(out.status.code(), Some(2), "{}", both(&out));
        let err = text(&out.stderr);
        assert!(err.contains(why), "{err}");
    }
    // Also when playbooks were tried first, and none matched.
    let out = deskmage_env(
        &["task", "--sim", "open my notes"],
        "",
        &[
            ("DESKMAGE_MODELS", dir.path()),
            ("DESKMAGE_PLAYBOOKS", dir.path()),
        ],
    );
    assert_eq!(out.status.code(), Some(1), "{}", both(&out));
    let err = text(&out.stderr);
    assert!(err.contains("`deskmage models pull` gets one"), "{err}");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

/// Its flags are for the command bar: a daemon without one says so, and
/// does not start.
#[test]
fn a_daemon_with_no_command_bar_takes_no_planner() {
    for flag in ["--planner", "--advisor"] {
        let out = deskmage(&["daemon", "--sim", flag, "anthropic"], "");
        assert_eq!(out.status.code(), Some(2), "{}", both(&out));
        let err = text(&out.stderr);
        assert!(
            err.contains("command bar") && err.contains("deskmage task"),
            "{err}"
        );
    }
}

#[test]
fn a_session_never_downloads_its_grounding_model() {
    let dir = tempfile::tempdir().unwrap();
    let env = [("DESKMAGE_MODELS", dir.path())];
    let out = deskmage_env(&["run", "--sim", "--grounder", "deixis-0.8b"], PLAN, &env);
    assert_eq!(out.status.code(), Some(2), "{}", both(&out));
    let err = text(&out.stderr);
    assert!(
        err.contains("deixis-0.8b is not installed") && err.contains("deskmage models pull"),
        "{err}"
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    let out = deskmage_env(&["run", "--sim", "--grounder", "dexter-1-0.8b"], PLAN, &env);
    assert!(text(&out.stderr).contains("cannot be the grounder"));
    // Another machine sees the screen only when allowed.
    let out = deskmage(
        &[
            "run",
            "--sim",
            "--grounder-url",
            "https://vision.example.com/v1",
        ],
        PLAN,
    );
    assert!(text(&out.stderr).contains("another machine"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_sim_grounds_a_described_target_with_a_running_server() {
    use deskmage_brain::planner::mock::MockHttp;
    let mut server = MockHttp::start().await;
    let url = server.url("/v1");
    let child = tokio::process::Command::new(env!("CARGO_BIN_EXE_deskmage"))
        .args([
            "run",
            "--sim",
            "--grounder-url",
            &url,
            "--grounder-model",
            "deixis-test",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut child = child;
    let mut stdin = child.stdin.take().unwrap();
    stdin
        .write_all(br#"[{"op": "click", "target": {"vla_hint": "the New Note button"}}]"#)
        .await
        .unwrap();
    drop(stdin);
    let req = server.request().await;
    let prompt = req.body["messages"][0]["content"][1]["text"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        prompt.ends_with("Your target is:\nthe New Note button"),
        "{prompt}"
    );
    assert!(prompt.contains("not_found"), "a Deixis model's prompt");
    // The sim's New Note button, (165, 134) on its 1470 × 956 screen.
    let answer = json!({"choices": [{"message": {"content": "{\"x\": 112, \"y\": 140}"}}]});
    req.respond(200, &[], "application/json", &answer.to_string())
        .await;
    let out = child.wait_with_output().await.unwrap();
    assert!(out.status.success(), "{}", both(&out));
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["status"], "completed", "{result}");
    let aim = &result["steps"][0]["aim"];
    assert_eq!(aim["how"], "grounded", "{result}");
    assert_eq!(aim["model"], "deixis-test");
    assert!(
        aim.get("error_pt").is_none(),
        "no planner point to compare with"
    );
}

/// A chat reply whose one token's log-probabilities are `top`.
fn logprob_reply(top: &[(&str, f64)]) -> String {
    let top: Vec<Value> = top
        .iter()
        .map(|(t, l)| json!({ "token": t, "logprob": l }))
        .collect();
    json!({ "choices": [{
        "message": { "content": top[0]["token"] },
        "logprobs": { "content": [{ "token": top[0]["token"], "logprob": top[0]["logprob"],
                                    "top_logprobs": top }] }
    }] })
    .to_string()
}

#[tokio::test]
async fn decide_ask_prints_every_answers_probability() {
    use deskmage_brain::planner::mock::MockHttp;
    let mut server = MockHttp::start().await;
    let url = server.url("/v1");
    let child = tokio::process::Command::new(env!("CARGO_BIN_EXE_deskmage"))
        .args([
            "decide",
            "ask",
            "Was the note saved?",
            "--choice",
            "yes=It was saved",
            "--choice",
            "no=It was not",
            "--kind",
            "done",
            "--decider",
            "logprob",
            "--decider-url",
            &url,
            "--decider-model",
            "qwen3.5-2b",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let req = server.request().await;
    assert_eq!(req.body["max_tokens"], 1);
    let prompt = req.body["messages"][1]["content"].as_str().unwrap();
    assert!(prompt.ends_with("A. It was saved\nB. It was not\n\nAnswer with the letter only."));
    req.respond(
        200,
        &[],
        "application/json",
        &logprob_reply(&[("B", 0.6f64.ln()), ("A", 0.3f64.ln())]),
    )
    .await;
    let out = child.wait_with_output().await.unwrap();
    assert!(out.status.success(), "{}", both(&out));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["choice"], "no");
    let p = v["p"].as_f64().unwrap();
    assert!((p - 0.6 / 0.9).abs() < 1e-9, "{v}");
    assert!((v["coverage"].as_f64().unwrap() - 0.9).abs() < 1e-9);
    assert_eq!(v["calibrated"], false);
}

#[test]
fn decide_calibrate_fits_recorded_decisions() {
    let dir = tempfile::tempdir().unwrap();
    let samples = dir.path().join("decisions.jsonl");
    let out_file = dir.path().join("cal.json");
    // Says 0.95 and is right four times in five.
    let lines: String = (0..50)
        .map(|i| {
            format!(
                "{{\"kind\":\"risk\",\"probs\":[0.95,0.05],\"truth\":{}}}\n",
                usize::from(i % 5 == 4)
            )
        })
        .collect();
    std::fs::write(&samples, lines).unwrap();
    let out = deskmage(
        &[
            "decide",
            "calibrate",
            samples.to_str().unwrap(),
            "--model",
            "qwen3.5-2b",
            "--out",
            out_file.to_str().unwrap(),
        ],
        "",
    );
    assert!(out.status.success(), "{}", both(&out));
    let table = text(&out.stderr);
    assert!(table.contains("risk ") && table.contains("→"), "{table}");
    let cal: Value = serde_json::from_slice(&std::fs::read(&out_file).unwrap()).unwrap();
    assert_eq!(cal["model"], "qwen3.5-2b");
    let t = cal["temperatures"]["risk"].as_f64().unwrap();
    // Tempered by t, 0.95 becomes 0.8: (0.95/0.05)^(1/t) = 4.
    let want = 19f64.ln() / 4f64.ln();
    assert!((t - want).abs() < 1e-3, "{t} vs {want}");
}

#[tokio::test]
async fn run_sim_asks_the_decider_about_a_yellow_step() {
    use deskmage_brain::planner::mock::MockHttp;
    let mut server = MockHttp::start().await;
    let url = server.url("/v1");
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_deskmage"))
        .args([
            "run",
            "--sim",
            "--decider",
            "logprob",
            "--decider-url",
            &url,
            "--decider-model",
            "risk-test",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin
        .write_all(br#"[{"op": "click", "target": {"label": "Search"}}]"#)
        .await
        .unwrap();
    drop(stdin);
    let req = server.request().await;
    let text_sent = req.body["messages"][1]["content"].as_str().unwrap();
    assert!(text_sent.contains("Action: Click"), "{text_sent}");
    // A: risky.
    req.respond(
        200,
        &[],
        "application/json",
        &logprob_reply(&[("A", 0.8f64.ln()), ("B", 0.15f64.ln())]),
    )
    .await;
    let out = child.wait_with_output().await.unwrap();
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["status"], "denied", "{result}");
    let step = &result["steps"][0];
    assert_eq!(step["tier"], "red");
    assert_eq!(step["risk"]["raised"], true);
    assert_eq!(step["risk"]["model"], "risk-test");
    let p = step["risk"]["p"].as_f64().unwrap();
    assert!((p - 0.8 / 0.95).abs() < 1e-9, "{step}");
}

#[test]
fn doctor_reports_the_real_machine() {
    let out = deskmage(&["doctor", "--json"], "");
    assert!(out.status.success(), "{}", both(&out));
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["version"], env!("CARGO_PKG_VERSION"));
    assert!(r["machine"].as_str().is_some_and(|m| !m.is_empty()));
    if cfg!(target_os = "macos") {
        // Speech Recognition is not needed any more from macOS 26 on.
        assert!(matches!(
            r["permissions"].as_array().map(Vec::len),
            Some(5 | 6)
        ));
        assert!(r["displays"].as_array().is_some_and(|d| !d.is_empty()));
    }
    // Windows: every check of the backend's judge, each saying what it found.
    if cfg!(windows) {
        let checks = r["permissions"].as_array().unwrap();
        assert_eq!(checks.len(), 9, "{checks:?}");
        assert!(checks.iter().all(|c| c["found"].is_string()), "{checks:?}");
    }
    let human = deskmage(&["doctor"], "");
    assert!(text(&human.stdout).contains("permissions") || !cfg!(target_os = "macos"));

    // A key is named by where it is, and never shown.
    let keyed = Command::new(env!("CARGO_BIN_EXE_deskmage"))
        .args(["doctor", "--json"])
        .env("GEMINI_API_KEY", "doctor-test-key-5150")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let shown = format!("{}{}", text(&keyed.stdout), text(&keyed.stderr));
    assert!(!shown.contains("doctor-test-key-5150"), "{shown}");
    let r: Value = serde_json::from_slice(&keyed.stdout).unwrap();
    assert_eq!(
        r["keys"][0],
        json!({ "provider": "gemini", "found": { "from": "env", "name": "GEMINI_API_KEY" } })
    );
}

/// Where there is no native backend, none is pretended. (On macOS the
/// real daemon is tested in `tests/native.rs`, confined to a test app.)
#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
#[test]
fn native_backend_is_not_pretended() {
    for args in [&["daemon"][..], &["run"][..]] {
        let out = deskmage(args, PLAN);
        assert_eq!(out.status.code(), Some(2), "{}", both(&out));
        assert!(
            text(&out.stderr).contains("no native backend"),
            "{}",
            text(&out.stderr)
        );
    }
}

/// On Linux the native session starts only on a desktop, and says so
/// before it connects to anything. (Confined to pid 1 all the same, and
/// with no display or bus to reach.)
#[cfg(target_os = "linux")]
#[test]
fn without_a_desktop_the_linux_session_says_so() {
    let args = ["run", "--scope-pid", "1", "--no-capture"];
    assert_contained(&args);
    let mut child = Command::new(env!("CARGO_BIN_EXE_deskmage"))
        .args(args)
        .env_remove("XDG_SESSION_TYPE")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env_remove("XDG_RUNTIME_DIR")
        .env_remove("AT_SPI_BUS_ADDRESS")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(PLAN.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success(), "{}", both(&out));
    let err = text(&out.stderr);
    assert!(err.contains("no graphical session"), "{err}");
    assert!(!err.contains("no native backend"), "{err}");
}

#[test]
fn tests_cannot_start_deskmage_on_the_real_desktop() {
    let refused = std::panic::catch_unwind(|| assert_contained(&["daemon"]));
    assert!(refused.is_err());
    assert!(std::panic::catch_unwind(|| assert_contained(&["run", "--no-capture"])).is_err());
    assert!(std::panic::catch_unwind(|| assert_contained(&["task", "open my notes"])).is_err());
    assert!(
        std::panic::catch_unwind(|| assert_contained(&["playbook", "run", "find-note"])).is_err()
    );
    assert_contained(&["daemon", "--sim", "--socket", "/x"]);
    assert_contained(&["run", "--scope-pid", "42"]);
    assert_contained(&["doctor"]);
}

/// The daemon's socket protocol over a Unix socket. (On Windows the pipe
/// is tested in `daemon_windows.rs`.)
#[cfg(unix)]
mod daemon_socket {
    use std::path::Path;

    use deskmage_bench::rig::Rig;
    use deskmage_bench::sim::SimConfig;
    use deskmage_cli::daemon;
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt as _, BufReader, Lines};
    use tokio::net::UnixStream;
    use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

    use super::PLAN;

    struct Conn {
        lines: Lines<BufReader<OwnedReadHalf>>,
        w: OwnedWriteHalf,
    }

    impl Conn {
        async fn open(path: &Path) -> Self {
            let (r, w) = UnixStream::connect(path).await.unwrap().into_split();
            Self {
                lines: BufReader::new(r).lines(),
                w,
            }
        }
        async fn send(&mut self, v: Value) {
            self.w.write_all(format!("{v}\n").as_bytes()).await.unwrap();
        }
        async fn next(&mut self) -> Option<Value> {
            self.lines
                .next_line()
                .await
                .unwrap()
                .map(|l| serde_json::from_str(&l).unwrap())
        }
        /// The first message answering request `id`, whatever its type.
        async fn answer(&mut self, id: u64) -> Value {
            loop {
                let m = self.next().await.expect("connection closed");
                if m["id"] == id {
                    return m;
                }
            }
        }
        async fn reply(&mut self, id: u64, kind: &str) -> Value {
            loop {
                let m = self.next().await.expect("connection closed");
                if m["id"] == id && m["type"] == kind {
                    return m;
                }
            }
        }
        async fn hello(&mut self) -> u64 {
            self.send(json!({"v":1,"id":1,"type":"hello","client":"cli-test","protocol":{"major":1,"minor":0}})).await;
            self.reply(1, "welcome").await["session"].as_u64().unwrap()
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn daemon_serves_concurrent_sessions_and_shuts_down_cleanly() {
        let dir = std::env::temp_dir().join(format!("odd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("d.sock");
        let (listener, owner) = daemon::bind(&path).await.unwrap();
        let mut rig = Rig::basic(SimConfig::default());
        rig.start_frames();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(daemon::serve(listener, owner, rig.engine.clone(), async {
            let _ = stopped.await;
        }));

        let mut a = Conn::open(&path).await;
        a.send(json!({"v":1,"id":9,"type":"observe"})).await;
        assert_eq!(a.reply(9, "error").await["code"], "hello_required");
        let mut b = Conn::open(&path).await;
        let (sa, sb) = (a.hello().await, b.hello().await);
        assert_ne!(sa, sb, "each connection is its own session");

        // The batch ends by waiting for a note the test adds, so it is
        // surely running when the other session asks to observe. (The
        // list shows only notes that match the search it types.)
        let go_on = "groceries: go on";
        let mut batch: Vec<Value> = serde_json::from_str(PLAN).unwrap();
        batch.push(json!({"op": "wait_for", "any": [{"element_exists": {"label": go_on}}], "timeout_ms": 60_000}));
        a.send(
            json!({"v":1,"id":2,"type":"run_batch","batch":{"mode":"background","actions":batch}}),
        )
        .await;
        let first = a.reply(2, "event").await;
        assert_eq!(first["index"], 0, "{first}");
        // An observation now would start a generation under the refs the
        // batch is acting on: refused, and the session stays open.
        b.send(json!({"v":1,"id":3,"type":"observe"})).await;
        let busy = b.answer(3).await;
        assert_eq!(
            (busy["type"].as_str(), busy["code"].as_str()),
            (Some("error"), Some("busy")),
            "{busy}"
        );
        rig.sim.add_note(go_on, "");
        let res = a.reply(2, "batch_result").await;
        assert_eq!(res["result"]["status"], "completed", "{res}");
        b.send(json!({"v":1,"id":4,"type":"observe"})).await;
        let snap = b.reply(4, "snapshot").await;
        assert!(
            snap["snapshot"]["elements"]
                .as_array()
                .is_some_and(|e| e.iter().any(|x| x["label"] == "Search")),
            "{snap}"
        );
        assert!(
            rig.sim
                .log()
                .iter()
                .any(|l| format!("{l:?}").contains("groceries"))
        );

        stop.send(()).unwrap();
        server.await.unwrap().unwrap();
        assert_eq!(a.next().await, None, "sessions are closed on shutdown");
        assert_eq!(b.next().await, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn run_sim_records_a_playbook_that_replays_with_new_values() {
    let dir = tempfile::tempdir().unwrap();
    let env = [("DESKMAGE_PLAYBOOKS", dir.path())];
    let search = r#"[
      {"op": "focus_or_click", "target": {"label": "Search", "role": "search_field"}},
      {"op": "type", "text": "Q4 revenue deck", "clear_first": true},
      {"op": "key", "combo": "Return"},
      {"op": "wait_for", "any": [{"ax_changed": true}, {"frame_diff_pct": 1.5}], "timeout_ms": 1500}
    ]"#;
    let out = deskmage_env(
        &[
            "run",
            "--sim",
            "--record",
            "find-note",
            "--goal",
            "find my Q4 revenue deck note",
        ],
        search,
        &env,
    );
    assert!(out.status.success(), "{}", both(&out));
    assert!(
        text(&out.stderr).contains("recorded"),
        "{}",
        text(&out.stderr)
    );
    assert!(dir.path().join("find-note.json").exists());

    let out = deskmage_env(&["playbook"], "", &env);
    let listed = text(&out.stdout);
    assert!(listed.contains("find-note  v1  4 steps"), "{listed}");
    assert!(listed.contains("“find my {search} note”"), "{listed}");

    let out = deskmage_env(&["playbook", "match", "Find my Trip ideas note"], "", &env);
    let m: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(m["playbook"], "find-note");
    assert_eq!(m["args"]["search"], "Trip ideas");

    let out = deskmage_env(
        &[
            "playbook",
            "run",
            "find-note",
            "--param",
            "search=Trip ideas",
            "--sim",
        ],
        "",
        &env,
    );
    assert!(out.status.success(), "{}", both(&out));
    let rep: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(rep["outcome"], "completed", "{rep}");
    let typed = &rep["batches"][0]["steps"][1];
    assert_eq!(typed["op"], "type");
    assert_eq!(typed["acted_on"]["label"], "Search", "{typed}");
    let shown = deskmage_env(&["playbook", "show", "find-note"], "", &env);
    let p: Value = serde_json::from_slice(&shown.stdout).unwrap();
    assert_eq!(p["stats"]["runs"], 1);
    assert_eq!(p["stats"]["completed"], 1);

    // A parameter that is not there is named, with what was recorded.
    let out = deskmage_env(&["playbook", "run", "find-note", "--sim"], "", &env);
    assert!(!out.status.success(), "{}", both(&out));
    assert!(
        text(&out.stderr).contains("search (--param search=…, recorded as \"Q4 revenue deck\")"),
        "{}",
        text(&out.stderr)
    );

    let out = deskmage_env(&["playbook", "remove", "find-note"], "", &env);
    assert!(out.status.success(), "{}", both(&out));
    assert!(!dir.path().join("find-note.json").exists());
}

/// A compatible server's streamed reply.
async fn stream_reply(req: deskmage_brain::planner::mock::MockRequest, reply: &str) {
    let mut s = req.stream(200, "text/event-stream").await;
    let chunk = |v: Value| format!("data: {v}\n\n");
    s.send(&chunk(json!({"model": "plan-test", "choices": [
        {"index": 0, "delta": {"content": reply}, "finish_reason": null}
    ]})))
    .await;
    s.send(&chunk(
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
    ))
    .await;
    s.send(&chunk(json!({"choices": [], "usage": {
        "prompt_tokens": 1200, "completion_tokens": 80, "total_tokens": 1280
    }})))
    .await;
    s.send("data: [DONE]\n\n").await;
    s.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_sim_plans_keeps_a_playbook_and_the_next_task_needs_no_model() {
    use deskmage_brain::planner::mock::MockHttp;
    let dir = tempfile::tempdir().unwrap();
    let mut server = MockHttp::start().await;
    let url = server.url("/v1");
    let log = dir.path().join("task.log").display().to_string();
    let args = [
        "task",
        "--sim",
        "--record",
        "--log",
        &log,
        "--no-screenshots",
        "--planner",
        "compat",
        "--planner-url",
        &url,
        "--planner-model",
        "plan-test",
        "find my Groceries note",
    ];
    assert_contained(&args);
    let child = tokio::process::Command::new(env!("CARGO_BIN_EXE_deskmage"))
        .args(args)
        .env("DESKMAGE_PLAYBOOKS", dir.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let req = server.request().await;
    assert_eq!(req.path, "/v1/chat/completions");
    let sent = req.body["messages"].to_string();
    assert!(sent.contains("Task: find my Groceries note"), "{sent}");
    assert!(
        sent.contains("search_field"),
        "the screen goes along: {sent}"
    );
    stream_reply(
        req,
        concat!(
            "Searching.\n",
            r#"{"op": "focus_or_click", "target": {"label": "Search", "role": "search_field"}}"#,
            "\n",
            r#"{"op": "type", "text": "Groceries", "clear_first": true}"#,
            "\n",
            r#"{"op": "key", "combo": "Return"}"#,
            "\n",
            r#"{"op": "wait_for", "any": [{"ax_changed": true}, {"frame_diff_pct": 1.5}], "timeout_ms": 1500}"#,
            "\n",
        ),
    )
    .await;
    let req = server.request().await;
    let sent = req.body["messages"].to_string();
    assert!(sent.contains("The batch ended"), "{sent}");
    stream_reply(req, "Done: the Groceries note is open").await;
    let out = child.wait_with_output().await.unwrap();
    assert!(out.status.success(), "{}", both(&out));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["outcome"], "done", "{report}");
    assert_eq!(report["usage"]["planner_calls"], 2);
    assert_eq!(report["usage"]["input_tokens"], 2400);
    assert_eq!(report["saved"]["saved"], "recorded", "{report}");
    assert_eq!(report["saved"]["name"], "find-my-groceries-note");
    let err = text(&out.stderr);
    assert!(err.contains("deskmage: planner, turn 1"), "{err}");
    assert!(err.contains("deskmage: “Searching.”"), "{err}");
    // The log has what was asked, what was answered, and what came of it.
    let logged = std::fs::read_to_string(&log).unwrap();
    let mut rest = logged.as_str();
    for next in [
        "Request: find my Groceries note",
        "=== plan-test is asked\n",
        "search_field",
        "=== answered after ",
        "Searching.\n{\"op\": \"focus_or_click\"",
        "  ✓ Going to “Search”\n",
        "  ✓ Typing\n",
        "  ✓ Pressing Return\n",
        "=== plan-test is asked\n",
        "Done: the Groceries note is open\n",
        "The Groceries note is open. (3 steps, ",
    ] {
        let at = rest.find(next);
        rest =
            &rest[at.unwrap_or_else(|| panic!("no {next:?} in {rest}\n{logged}")) + next.len()..];
    }

    // Next time, the playbook does it with no planner at all.
    let out = deskmage_env(
        &["task", "--sim", "find my Trip ideas note"],
        "",
        &[("DESKMAGE_PLAYBOOKS", dir.path())],
    );
    assert!(out.status.success(), "{}", both(&out));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["outcome"], "done", "{report}");
    assert_eq!(report["playbook"]["name"], "find-my-groceries-note");
    assert_eq!(report["usage"]["planner_calls"], 0);
    assert!(
        text(&out.stderr).contains("replaying playbook find-my-groceries-note"),
        "{}",
        text(&out.stderr)
    );

    // What it does not know, without a planner, it says so.
    let out = deskmage_env(
        &["task", "--sim", "archive everything"],
        "",
        &[("DESKMAGE_PLAYBOOKS", dir.path())],
    );
    assert_eq!(out.status.code(), Some(1), "{}", both(&out));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["outcome"], "gave_up", "{report}");
}

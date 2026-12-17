use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};

use super::*;
use crate::action::{Action, Batch, ExecMode};
use crate::firewall::{Firewall, RiskTier};
use crate::gate::{Scripted, ScriptedGate};
use crate::input::recording::RecordingInput;
use crate::platform::UnsupportedPlatform;
use crate::runner::{BatchStatus, Engine, EngineConfig, EngineParts, StepOutcome};
use crate::snapshot::ElementSource;

/// A workspace in a temporary folder, beside a "home" with a secret in it.
struct Ws {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    tools: Arc<ShadowTools>,
}

fn ws_with(sandbox: Sandbox) -> Ws {
    let tmp = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(tmp.path()).unwrap();
    let home = base.join("home");
    let root = home.join("work");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(home.join("secret.txt"), "the secret").unwrap();
    let tools = ShadowTools::open_with(&root, sandbox, Some(&home)).unwrap();
    Ws {
        _tmp: tmp,
        root,
        home,
        tools,
    }
}

fn ws() -> Ws {
    ws_with(Sandbox::detect())
}

fn call(v: Value) -> ToolCall {
    serde_json::from_value(v).unwrap()
}

impl Ws {
    async fn run(&self, v: Value) -> Result<Value, ToolError> {
        let c = call(v);
        let facts = self.tools.inspect(&c).await?;
        self.tools.run(&c, &facts).await
    }
    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.root.join(rel)).unwrap()
    }
    fn write(&self, rel: &str, text: &str) {
        let p = self.root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    fn exists(&self, rel: &str) -> bool {
        self.root.join(rel).exists()
    }
}

#[test]
fn calls_parse_strictly_and_validate() {
    let c = call(json!({"name": "read_file", "path": "a.txt"}));
    assert_eq!(c.name(), "read_file");
    assert!(c.read_only());
    assert!(
        serde_json::from_value::<ToolCall>(
            json!({"name": "read_file", "path": "a", "risk": "green"})
        )
        .is_err()
    );
    assert!(serde_json::from_value::<ToolCall>(json!({"name": "format_disk"})).is_err());
    for (bad, why) in [
        (
            json!({"name": "search", "pattern": "(", "regex": true}),
            "pattern",
        ),
        (
            json!({"name": "search", "pattern": "x", "regex": true, "glob": "a[b"}),
            "glob",
        ),
        (
            json!({"name": "rename_batch", "glob": "*.jpeg", "to": "{stem}.{nope}"}),
            "template field",
        ),
        (
            json!({"name": "rename_batch", "glob": "*", "to": "sub/{name}"}),
            "no `/`",
        ),
        (
            json!({"name": "json_query", "path": "a.json", "pointer": "items"}),
            "JSON pointer",
        ),
        (json!({"name": "shell", "command": " "}), "empty"),
        (
            json!({"name": "shell", "command": "ls", "timeout_ms": 0}),
            "timeout_ms",
        ),
        (
            json!({"name": "read_file", "path": "a", "max_bytes": 0}),
            "max_bytes",
        ),
        (
            json!({"name": "csv_query", "path": "a.csv", "limit": 0}),
            "limit",
        ),
    ] {
        let c: ToolCall = serde_json::from_value(bad.clone()).unwrap();
        let e = c.validate().unwrap_err();
        assert!(e.contains(why), "{bad}: {e}");
    }
    // A literal search for a regex metacharacter is fine.
    assert!(
        call(json!({"name": "search", "pattern": "("}))
            .validate()
            .is_ok()
    );
    // Every tool has a name in TOOLS, and only reads are read-only.
    let writes = [
        "write_file",
        "append_file",
        "make_dir",
        "copy",
        "move",
        "delete",
        "replace_text",
        "rename_batch",
        "convert",
        "shell",
        "undo",
    ];
    let samples = [
        json!({"name": "read_file", "path": "a"}),
        json!({"name": "list_dir"}),
        json!({"name": "search", "pattern": "x"}),
        json!({"name": "write_file", "path": "a", "text": ""}),
        json!({"name": "append_file", "path": "a", "text": ""}),
        json!({"name": "make_dir", "path": "a"}),
        json!({"name": "copy", "from": "a", "to": "b"}),
        json!({"name": "move", "from": "a", "to": "b"}),
        json!({"name": "delete", "path": "a"}),
        json!({"name": "replace_text", "path": "a", "find": "x", "replace": "y"}),
        json!({"name": "rename_batch", "glob": "*", "to": "{name}"}),
        json!({"name": "csv_query", "path": "a.csv"}),
        json!({"name": "convert", "from": "a.csv", "to": "a.json"}),
        json!({"name": "json_query", "path": "a.json"}),
        json!({"name": "shell", "command": "ls"}),
        json!({"name": "undo"}),
    ];
    let names: Vec<&str> = samples.iter().map(|v| call(v.clone()).name()).collect();
    assert_eq!(names, TOOLS);
    for v in samples {
        let c = call(v);
        assert_eq!(c.read_only(), !writes.contains(&c.name()), "{}", c.name());
    }
    let q = call(json!({"name": "csv_query", "path": "a.csv", "output": "b.csv"}));
    assert!(!q.read_only(), "a query with an output writes");
}

#[tokio::test]
async fn files_are_written_read_listed_and_searched_in_the_workspace() {
    let w = ws();
    let out = w
        .run(json!({"name": "write_file", "path": "notes/todo.md", "text": "- buy milk\n- call Bo\n"}))
        .await
        .unwrap();
    assert_eq!(out["wrote"], "notes/todo.md");
    assert_eq!(w.read("notes/todo.md"), "- buy milk\n- call Bo\n");
    // Writing over it needs `overwrite`; appending does not.
    let e = w
        .run(json!({"name": "write_file", "path": "notes/todo.md", "text": "x"}))
        .await
        .unwrap_err();
    assert!(matches!(e, ToolError::Exists(_)), "{e}");
    w.run(json!({"name": "append_file", "path": "notes/todo.md", "text": "- pay rent\n"}))
        .await
        .unwrap();
    let r = w
        .run(json!({"name": "read_file", "path": "notes/todo.md"}))
        .await
        .unwrap();
    assert_eq!(r["text"], "- buy milk\n- call Bo\n- pay rent\n");
    assert_eq!(r["truncated"], false);
    let cut = w
        .run(json!({"name": "read_file", "path": "notes/todo.md", "max_bytes": 5}))
        .await
        .unwrap();
    assert_eq!(cut["text"], "- buy");
    assert_eq!(cut["truncated"], true);

    w.write("notes/old/2019.md", "milk was cheaper");
    let all = w
        .run(json!({"name": "list_dir", "recursive": true}))
        .await
        .unwrap();
    let paths: Vec<&str> = all["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        paths,
        ["notes", "notes/old", "notes/todo.md", "notes/old/2019.md"]
    );
    let md = w
        .run(json!({"name": "list_dir", "recursive": true, "glob": "**/*.md"}))
        .await
        .unwrap();
    assert_eq!(md["entries"].as_array().unwrap().len(), 2);

    let hits = w
        .run(json!({"name": "search", "pattern": "milk"}))
        .await
        .unwrap();
    let found: Vec<(String, u64)> = hits["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            (
                m["path"].as_str().unwrap().to_string(),
                m["line"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            ("notes/todo.md".to_string(), 1),
            ("notes/old/2019.md".to_string(), 1)
        ]
    );
    let re = w
        .run(json!({"name": "search", "path": "notes/todo.md", "pattern": "^- (call|pay)", "regex": true}))
        .await
        .unwrap();
    assert_eq!(re["matches"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn nothing_leaves_the_workspace_unseen_and_links_cannot_smuggle_a_path_out() {
    let w = ws();
    // `..` and absolute paths are placed where they really go: outside.
    let c = call(json!({"name": "read_file", "path": "../secret.txt"}));
    let f = w.tools.inspect(&c).await.unwrap();
    assert!(!f.paths[0].inside);
    assert_eq!(
        f.paths[0].shown,
        w.home.join("secret.txt").display().to_string()
    );
    assert_eq!(Firewall::default().classify_tool(&f).tier, RiskTier::Red);
    assert!(f.summary(&c).ends_with("(outside the workspace)"));
    // A link inside the workspace that points out is placed outside too…
    if test_symlink(&w.home, w.root.join("up")) {
        let c = call(json!({"name": "read_file", "path": "up/secret.txt"}));
        let f = w.tools.inspect(&c).await.unwrap();
        assert!(!f.paths[0].inside, "{f:?}");
    }
    // …and a workspace path that turns into such a link after it was
    // checked is refused by the directory handle itself.
    w.write("docs/a.txt", "inside");
    let c = call(json!({"name": "read_file", "path": "docs/a.txt"}));
    let checked = w.tools.inspect(&c).await.unwrap();
    assert!(checked.paths[0].inside);
    std::fs::remove_dir_all(w.root.join("docs")).unwrap();
    if test_symlink(&w.home, w.root.join("docs")) {
        std::fs::write(w.home.join("a.txt"), "outside").unwrap();
        let e = w.tools.run(&c, &checked).await.unwrap_err();
        assert!(
            matches!(e, ToolError::Changed(_)),
            "the facts changed: it now leads outside ({e})"
        );
    }
    // The reserved folder is not the tools' to touch.
    let e = w
        .run(json!({"name": "write_file", "path": ".opendive/undo/1/x", "text": "x"}))
        .await
        .unwrap_err();
    assert!(e.to_string().contains("opendive keeps for itself"), "{e}");
    let listed = w.run(json!({"name": "list_dir"})).await.unwrap();
    assert!(!listed.to_string().contains(".opendive"));
    // Links are never followed while walking a folder.
    let all = w
        .run(json!({"name": "search", "pattern": "secret"}))
        .await
        .unwrap();
    assert_eq!(all["matches"].as_array().unwrap().len(), 0, "{all}");
}

#[test]
fn the_directory_handle_refuses_a_link_out_even_if_placement_were_fooled() {
    let w = ws();
    if !test_symlink(w.home.join("secret.txt"), w.root.join("s.txt")) {
        return;
    }
    // Treat the link as a workspace path, as a racing swap could make
    // placement do: the handle itself will not follow it out.
    let at = paths::Place::Workspace("s.txt".into());
    let e = w.tools.read(&at, 100).unwrap_err();
    assert!(e.to_string().contains("leads out of the workspace"), "{e}");
}

#[tokio::test]
async fn copies_moves_deletes_and_replacements_can_all_be_undone() {
    let w = ws();
    w.write("a.txt", "alpha");
    w.write("b.txt", "beta");
    w.run(json!({"name": "copy", "from": "a.txt", "to": "copies/a.txt"}))
        .await
        .unwrap();
    assert_eq!(w.read("copies/a.txt"), "alpha");
    w.run(json!({"name": "move", "from": "b.txt", "to": "moved/b.txt"}))
        .await
        .unwrap();
    assert!(!w.exists("b.txt"));
    w.run(json!({"name": "delete", "path": "a.txt"}))
        .await
        .unwrap();
    assert!(!w.exists("a.txt"));
    assert!(w.exists(".opendive/trash"), "deleted files are kept");
    w.write("src/x.rs", "let total = 1; // total\n");
    w.write("src/y.rs", "no match here\n");
    let r = w
        .run(json!({"name": "replace_text", "path": "src", "glob": "*.rs", "find": "total", "replace": "sum"}))
        .await
        .unwrap();
    assert_eq!(r["replacements"], 2);
    assert_eq!(r["files_changed"], json!(["x.rs"]));
    assert_eq!(w.read("src/x.rs"), "let sum = 1; // sum\n");
    // Undo, newest first.
    w.run(json!({"name": "undo"})).await.unwrap();
    assert_eq!(w.read("src/x.rs"), "let total = 1; // total\n");
    w.run(json!({"name": "undo"})).await.unwrap();
    assert_eq!(w.read("a.txt"), "alpha");
    w.run(json!({"name": "undo"})).await.unwrap();
    assert_eq!(w.read("b.txt"), "beta");
    assert!(!w.exists("moved/b.txt"));
    assert!(!w.exists("moved"), "the folder the move made is gone");
    w.run(json!({"name": "undo"})).await.unwrap();
    assert!(!w.exists("copies/a.txt"));
    let e = w.run(json!({"name": "undo"})).await.unwrap_err();
    assert_eq!(e, ToolError::NothingToUndo);
    // A regex replacement may use groups.
    w.write("dates.txt", "2026-12-17 and 2025-01-02");
    w.run(json!({"name": "replace_text", "path": "dates.txt", "find": "(\\d{4})-(\\d{2})-(\\d{2})", "replace": "$3/$2/$1", "regex": true}))
        .await
        .unwrap();
    assert_eq!(w.read("dates.txt"), "17/12/2026 and 02/01/2025");
}

#[tokio::test]
async fn a_batch_rename_numbers_files_and_handles_chains_and_collisions() {
    let w = ws();
    for n in [
        "IMG_0003.jpeg",
        "IMG_0001.jpeg",
        "IMG_0002.jpeg",
        "notes.txt",
    ] {
        w.write(&format!("photos/{n}"), n);
    }
    let r = w
        .run(json!({"name": "rename_batch", "path": "photos", "glob": "*.jpeg", "to": "trip-{n:02}.jpg"}))
        .await
        .unwrap();
    assert_eq!(r["renamed"].as_array().unwrap().len(), 3);
    assert_eq!(w.read("photos/trip-01.jpg"), "IMG_0001.jpeg");
    assert_eq!(w.read("photos/trip-03.jpg"), "IMG_0003.jpeg");
    assert!(w.exists("photos/notes.txt"));
    // A chain: a → b while b → c.
    w.write("chain/a", "A");
    w.write("chain/b", "B");
    let r = w
        .run(json!({"name": "rename_batch", "path": "chain", "glob": "?", "to": "{n}"}))
        .await
        .unwrap();
    assert_eq!(r["renamed"].as_array().unwrap().len(), 2);
    assert_eq!(
        (w.read("chain/1"), w.read("chain/2")),
        ("A".into(), "B".into())
    );
    // Collisions are refused before anything moves.
    w.write("c/x.txt", "x");
    w.write("c/y.txt", "y");
    let e = w
        .run(json!({"name": "rename_batch", "path": "c", "glob": "*.txt", "to": "same.txt"}))
        .await
        .unwrap_err();
    assert!(e.to_string().contains("both be named"), "{e}");
    assert!(w.exists("c/x.txt") && w.exists("c/y.txt"));
    // Undo puts the photos back.
    w.run(json!({"name": "undo"})).await.unwrap();
    w.run(json!({"name": "undo"})).await.unwrap();
    assert_eq!(w.read("photos/IMG_0002.jpeg"), "IMG_0002.jpeg");
    assert!(!w.exists("photos/trip-02.jpg"));
}

#[tokio::test]
async fn tables_are_queried_written_and_converted() {
    let w = ws();
    w.write(
        "sales.csv",
        "region,rep,amount\nwest,ana,900\neast,bo,1200\nwest,cy,80\neast,bo,1200\n",
    );
    let q = w
        .run(json!({
            "name": "csv_query", "path": "sales.csv",
            "select": ["rep", "amount"],
            "filter": [{"column": "amount", "op": "ge", "value": "100"}],
            "sort": [{"column": "amount", "desc": true}],
            "dedupe": true
        }))
        .await
        .unwrap();
    assert_eq!(q["rows"], json!([["bo", "1200"], ["ana", "900"]]));
    assert_eq!(q["matched"], 3);
    w.run(json!({"name": "csv_query", "path": "sales.csv", "filter": [{"column": "region", "op": "eq", "value": "west"}], "output": "out/west.json"}))
        .await
        .unwrap();
    let west: Value = serde_json::from_str(&w.read("out/west.json")).unwrap();
    assert_eq!(
        west,
        json!([{"region": "west", "rep": "ana", "amount": 900}, {"region": "west", "rep": "cy", "amount": 80}])
    );
    w.run(json!({"name": "convert", "from": "out/west.json", "to": "out/west.csv"}))
        .await
        .unwrap();
    assert_eq!(
        w.read("out/west.csv"),
        "region,rep,amount\nwest,ana,900\nwest,cy,80\n"
    );
    let e = w
        .run(json!({"name": "convert", "from": "out/west.json", "to": "out/west.csv"}))
        .await
        .unwrap_err();
    assert!(matches!(e, ToolError::Exists(_)));
    let j = w
        .run(json!({"name": "json_query", "path": "out/west.json", "pointer": "/1/rep"}))
        .await
        .unwrap();
    assert_eq!(j["value"], "cy");
    let e = w
        .run(json!({"name": "csv_query", "path": "sales.csv", "select": ["revenue"]}))
        .await
        .unwrap_err();
    assert!(e.to_string().contains("no column \"revenue\""), "{e}");
}

#[tokio::test]
async fn what_a_tool_returns_has_its_secrets_redacted() {
    let w = ws();
    w.write(
        "config/app.toml",
        "name = \"demo\"\napi_key = \"sk-ant-api03-abcdefghijklmnopqrstuvwxyz012345\"\n",
    );
    let r = w
        .run(json!({"name": "read_file", "path": "config/app.toml"}))
        .await
        .unwrap();
    let text = r["text"].as_str().unwrap();
    assert!(text.contains("name = \"demo\""));
    assert!(text.contains("[redacted: Anthropic API key]"), "{text}");
    assert!(!text.contains("abcdefghijklmnop"));
    assert_eq!(r["redacted"], json!(["Anthropic API key"]));
    // The file itself is untouched.
    assert!(
        w.read("config/app.toml")
            .contains("sk-ant-api03-abcdefghij")
    );
    // Credentials files are Red before anything is read.
    w.write(".env", "TOKEN=x");
    let f = w
        .tools
        .inspect(&call(json!({"name": "read_file", "path": ".env"})))
        .await
        .unwrap();
    assert_eq!(f.paths[0].credentials, Some("an environment file"));
    assert_eq!(Firewall::default().classify_tool(&f).tier, RiskTier::Red);
}

/// The sandbox's promises, on macOS (seatbelt) and on Linux where
/// bubblewrap is installed and can make its namespaces.
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod sandboxed_shell {
    use super::*;

    fn shell(command: &str) -> Value {
        json!({"name": "shell", "command": command, "timeout_ms": 20_000})
    }

    /// A workspace under this system's sandbox; `None` (and a note) on a
    /// Linux without a working bubblewrap.
    fn sandboxed() -> Option<Ws> {
        let w = ws();
        if w.tools.sandbox().is_sandboxed() {
            return Some(w);
        }
        #[cfg(target_os = "macos")]
        panic!("seatbelt is on macOS");
        #[cfg(not(target_os = "macos"))]
        {
            eprintln!("skipped: no working bubblewrap on this system");
            None
        }
    }

    #[tokio::test]
    async fn a_command_runs_in_the_workspace_and_cannot_write_or_read_outside_it() {
        let Some(w) = sandboxed() else { return };
        let ok = w
            .run(shell(
                "printf 'a,b\\n1,2\\n' > made.csv && wc -l < made.csv && pwd",
            ))
            .await
            .unwrap();
        assert_eq!(ok["exit_code"], 0, "{ok}");
        assert_eq!(ok["sandboxed"], true);
        let lines: Vec<&str> = ok["stdout"].as_str().unwrap().lines().collect();
        assert_eq!(lines[0].trim(), "2");
        assert_eq!(lines[1], w.root.display().to_string());
        assert_eq!(w.read("made.csv"), "a,b\n1,2\n");
        // Writing beside the workspace, or reading the home folder, fails.
        let out = w
            .run(shell(&format!("echo x > {}/escaped.txt", w.home.display())))
            .await
            .unwrap();
        assert_ne!(out["exit_code"], 0);
        let err = out["stderr"].as_str().unwrap();
        assert!(
            // Seatbelt; bubblewrap's read-only mounts.
            err.contains("Operation not permitted") || err.contains("Read-only file system"),
            "{out}"
        );
        assert!(!w.home.join("escaped.txt").exists());
        let out = w
            .run(shell(&format!("cat {}/secret.txt", w.home.display())))
            .await
            .unwrap();
        assert_ne!(out["exit_code"], 0);
        assert!(!out["stdout"].as_str().unwrap().contains("the secret"));
        // A clean environment: nothing from opendive's own.
        let env = w.run(shell("env")).await.unwrap();
        let allowed = [
            "PATH",
            "HOME",
            "TMPDIR",
            "LANG",
            "PWD",
            "SHLVL",
            "_",
            "OLDPWD",
            "__CF_USER_TEXT_ENCODING",
        ];
        for line in env["stdout"].as_str().unwrap().lines() {
            let key = line.split('=').next().unwrap();
            assert!(allowed.contains(&key), "{key} leaked into the shell");
        }
    }

    #[tokio::test]
    async fn the_network_is_closed_unless_asked_for() {
        let Some(w) = sandboxed() else { return };
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let curl = format!("/usr/bin/curl -s -m 3 -o /dev/null http://127.0.0.1:{port}/; echo $?");
        let closed = w.run(shell(&curl)).await.unwrap();
        let code = closed["stdout"].as_str().unwrap().trim().to_string();
        assert_eq!(code, "7", "curl could not connect: {closed}");
        // With `network`, the same command reaches the listener.
        listener.set_nonblocking(false).unwrap();
        let accept = std::thread::spawn(move || listener.accept().map(|_| ()).is_ok());
        let open = w
            .run(json!({"name": "shell", "command": curl, "network": true, "timeout_ms": 20_000}))
            .await
            .unwrap();
        assert_ne!(open["stdout"].as_str().unwrap().trim(), "7", "{open}");
        assert!(accept.join().unwrap(), "the sandboxed command connected");
    }

    #[tokio::test]
    async fn a_command_that_runs_too_long_is_stopped_with_its_children() {
        let Some(w) = sandboxed() else { return };
        let started = std::time::Instant::now();
        let e = w
            .run(json!({"name": "shell", "command": "echo started; sleep 30 & wait", "timeout_ms": 400}))
            .await
            .unwrap_err();
        let ToolError::Timeout(partial) = &e else {
            panic!("{e}");
        };
        assert_eq!(partial["stdout"], "started\n");
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }
}

// ------------------------------------------------------------ through the engine

fn engine(tools: Option<Arc<ShadowTools>>, gate: Arc<ScriptedGate>) -> Arc<Engine> {
    let none = Arc::new(UnsupportedPlatform { platform: "test" });
    Engine::new(EngineParts {
        primary: none,
        primary_source: ElementSource::Sim,
        extra: Vec::new(),
        input: Arc::new(RecordingInput::default()),
        overlay: None,
        audio: None,
        capture: None,
        tools,
        grounder: None,
        decisions: None,
        gate,
        firewall: Firewall::default(),
        config: EngineConfig::default(),
    })
}

fn batch(mode: ExecMode, tools: &[Value]) -> Batch {
    Batch {
        id: Some("t".into()),
        mode,
        actions: tools
            .iter()
            .map(|t| Action::Tool {
                tool: call(t.clone()),
            })
            .collect(),
    }
}

#[tokio::test]
async fn the_engine_runs_green_and_yellow_tools_and_reports_what_they_returned() {
    let w = ws();
    let gate = Arc::new(ScriptedGate::new([]));
    let e = engine(Some(w.tools.clone()), gate.clone());
    let r = e
        .run_batch(
            batch(
                ExecMode::Background,
                &[
                    json!({"name": "write_file", "path": "a.txt", "text": "hello"}),
                    json!({"name": "read_file", "path": "a.txt"}),
                ],
            ),
            None,
            None,
        )
        .await;
    assert!(r.is_completed(), "{r:?}");
    assert_eq!(r.steps[0].tier, Some(RiskTier::Yellow));
    assert_eq!(r.steps[1].tier, Some(RiskTier::Green));
    assert_eq!(r.steps[1].output.as_ref().unwrap()["text"], "hello");
    assert!(gate.requests().is_empty(), "nothing needed a human");
    let wire = serde_json::to_value(&r).unwrap();
    assert_eq!(wire["steps"][1]["output"]["text"], "hello");
    assert_eq!(wire["steps"][0]["op"], "tool");
}

#[tokio::test]
async fn a_red_tool_waits_for_a_human_and_a_denial_leaves_everything_as_it_was() {
    let w = ws();
    w.write("report.csv", "a\n1\n");
    let gate = Arc::new(ScriptedGate::new([Scripted::Deny, Scripted::Approve]));
    let e = engine(Some(w.tools.clone()), gate.clone());
    let del = [json!({"name": "delete", "path": "report.csv"})];
    let r = e
        .run_batch(batch(ExecMode::Background, &del), None, None)
        .await;
    assert_eq!(r.status, BatchStatus::Denied { step: 0 });
    assert!(w.exists("report.csv"));
    let asked = gate.requests();
    assert_eq!(asked[0].summary, "Delete report.csv");
    assert_eq!(asked[0].verdict.tier, RiskTier::Red);
    // Approved: it goes to the trash, and undo brings it back.
    let r = e
        .run_batch(batch(ExecMode::Background, &del), None, None)
        .await;
    assert!(r.is_completed(), "{r:?}");
    assert!(!w.exists("report.csv"));
    let r = e
        .run_batch(
            batch(ExecMode::Background, &[json!({"name": "undo"})]),
            None,
            None,
        )
        .await;
    assert!(r.is_completed());
    assert_eq!(w.read("report.csv"), "a\n1\n");
    // An outside path's review card names the real place.
    let r = e
        .run_batch(
            batch(
                ExecMode::Background,
                &[json!({"name": "read_file", "path": "../secret.txt"})],
            ),
            None,
            None,
        )
        .await;
    assert_eq!(
        r.status,
        BatchStatus::Denied { step: 0 },
        "the script ran out: deny"
    );
    let card = &gate.requests()[2].summary;
    assert_eq!(
        card,
        &format!(
            "Read {} (outside the workspace)",
            w.home.join("secret.txt").display()
        )
    );
}

#[tokio::test]
async fn dry_runs_judge_without_acting_and_guide_mode_only_reads() {
    let w = ws();
    let e = engine(Some(w.tools.clone()), Arc::new(ScriptedGate::new([])));
    let r = e
        .run_batch(
            batch(
                ExecMode::DryRun,
                &[json!({"name": "write_file", "path": "x.txt", "text": "x"})],
            ),
            None,
            None,
        )
        .await;
    assert!(r.is_completed());
    assert_eq!(r.steps[0].outcome, StepOutcome::WouldRun);
    assert_eq!(r.steps[0].tier, Some(RiskTier::Yellow));
    assert!(!w.exists("x.txt"));
    w.write("r.txt", "r");
    let r = e
        .run_batch(
            batch(
                ExecMode::Guide,
                &[json!({"name": "read_file", "path": "r.txt"})],
            ),
            None,
            None,
        )
        .await;
    assert!(r.is_completed(), "{r:?}");
    let r = e
        .run_batch(
            batch(
                ExecMode::Guide,
                &[json!({"name": "write_file", "path": "g.txt", "text": "g"})],
            ),
            None,
            None,
        )
        .await;
    assert!(matches!(r.status, BatchStatus::Rejected { .. }), "{r:?}");
    assert!(!w.exists("g.txt"));
}

#[tokio::test]
async fn without_a_workspace_tool_steps_are_refused() {
    let e = engine(None, Arc::new(ScriptedGate::new([])));
    let r = e
        .run_batch(
            batch(ExecMode::Background, &[json!({"name": "list_dir"})]),
            None,
            None,
        )
        .await;
    let BatchStatus::Failed { error, .. } = &r.status else {
        panic!("{r:?}");
    };
    assert!(error.to_string().contains("no workspace folder"), "{error}");
}

/// Any path built from these parts is placed where it really leads, and
/// a workspace path, opened through the workspace's handle, never reads a
/// file outside it, whatever `..` and links it holds.
#[test]
fn placement_and_the_handle_agree_and_never_reach_outside() {
    let w = ws();
    std::fs::create_dir_all(w.root.join("a/b")).unwrap();
    std::fs::write(w.root.join("x.txt"), "root").unwrap();
    std::fs::write(w.root.join("a/b/x.txt"), "ab").unwrap();
    std::fs::write(w.home.join("x.txt"), "home").unwrap();
    if !(test_symlink("../..", w.root.join("a/b/up2"))
        && test_symlink("b", w.root.join("a/inner"))
        && test_symlink(&w.home, w.root.join("a/out")))
    {
        return;
    }
    let parts = ["a", "b", "..", ".", "up2", "inner", "out"];
    let (mut inside, mut outside) = (0, 0);
    for i in parts {
        for j in parts {
            for k in parts {
                let given = format!("{i}/{j}/{k}/x.txt");
                let Ok(at) = paths::place(&w.root, Some(&w.home), &given) else {
                    continue;
                };
                match &at {
                    paths::Place::Workspace(p) => {
                        inside += 1;
                        assert!(w.root.join(p).starts_with(&w.root), "{given}");
                        if let Ok((bytes, _)) = w.tools.read(&at, 100) {
                            assert_ne!(bytes, b"home", "{given} read outside");
                        }
                        // The literal path, opened through the handle.
                        if let Ok(mut f) = w.tools.dir.open(&given) {
                            let mut s = String::new();
                            std::io::Read::read_to_string(&mut f, &mut s).unwrap();
                            assert_ne!(s, "home", "{given} opened outside");
                        }
                    }
                    paths::Place::Outside(p) => {
                        outside += 1;
                        assert!(!p.starts_with(&w.root), "{given} -> {p:?}");
                    }
                }
            }
        }
    }
    assert!(
        inside > 50 && outside > 50,
        "{inside} inside, {outside} outside"
    );
}

#[tokio::test]
async fn folder_wide_tools_leave_credentials_and_repository_internals_alone() {
    let w = ws();
    w.write("app/.env", "DB_PASSWORD=hunter2\n");
    w.write("app/main.py", "password = os.environ['DB_PASSWORD']\n");
    w.write("app/.git/config", "[core]\n\thooksPath = DB_PASSWORD\n");
    w.write("app/certs/server.pem", "DB_PASSWORD\n");
    let hits = w
        .run(json!({"name": "search", "path": "app", "pattern": "DB_PASSWORD"}))
        .await
        .unwrap();
    let files: Vec<&str> = hits["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["path"].as_str().unwrap())
        .collect();
    assert_eq!(files, ["main.py"], "{hits}");
    assert_eq!(hits["protected_skipped"], 2, "{hits}");
    assert!(!hits.to_string().contains("hunter2"));
    let r = w
        .run(json!({"name": "replace_text", "path": "app", "find": "DB_PASSWORD", "replace": "DATABASE_PASSWORD"}))
        .await
        .unwrap();
    assert_eq!(r["files_changed"], json!(["main.py"]), "{r}");
    assert_eq!(w.read("app/.env"), "DB_PASSWORD=hunter2\n");
    assert_eq!(w.read("app/certs/server.pem"), "DB_PASSWORD\n");
    assert_eq!(
        w.read("app/.git/config"),
        "[core]\n\thooksPath = DB_PASSWORD\n"
    );
    // A repository's internals are listed but not walked.
    let all = w
        .run(json!({"name": "list_dir", "path": "app", "recursive": true}))
        .await
        .unwrap();
    let listed = all.to_string();
    assert!(
        listed.contains("\".git\"") && !listed.contains(".git/config"),
        "{all}"
    );
    // Named, a protected file is Red, and a human approved folder covers
    // its own files.
    let f = w
        .tools
        .inspect(&call(
            json!({"name": "search", "path": "app/certs", "pattern": "DB"}),
        ))
        .await
        .unwrap();
    assert_eq!(Firewall::default().classify_tool(&f).tier, RiskTier::Green);
    let f = w
        .tools
        .inspect(&call(json!({"name": "read_file", "path": "app/.env"})))
        .await
        .unwrap();
    assert_eq!(Firewall::default().classify_tool(&f).tier, RiskTier::Red);
    w.write("keys/.ssh/config", "Host x\n");
    let c = call(json!({"name": "search", "path": "keys/.ssh", "pattern": "Host"}));
    let f = w.tools.inspect(&c).await.unwrap();
    assert_eq!(Firewall::default().classify_tool(&f).tier, RiskTier::Red);
    let hits = w.tools.run(&c, &f).await.unwrap();
    assert_eq!(hits["matches"].as_array().unwrap().len(), 1, "{hits}");
}

#[tokio::test]
async fn nothing_outside_is_overwritten_without_a_copy_in_the_trash() {
    let w = ws();
    let outside = w.home.join("report.txt");
    std::fs::write(&outside, "the original").unwrap();
    w.write("new.txt", "the new one");
    let out = w
        .run(json!({"name": "copy", "from": "new.txt", "to": outside.display().to_string(), "overwrite": true}))
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "the new one");
    let kept = out["previous_kept_in"].as_str().unwrap();
    assert!(kept.starts_with(".opendive/trash/"), "{kept}");
    assert_eq!(w.read(kept), "the original");
    // A move over an outside file puts the old one in the trash too.
    w.write("newer.txt", "the newer one");
    let out = w
        .run(json!({"name": "move", "from": "newer.txt", "to": outside.display().to_string(), "overwrite": true}))
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "the newer one");
    assert_eq!(
        w.read(out["previous_kept_in"].as_str().unwrap()),
        "the new one"
    );
    assert!(!w.exists("newer.txt"));
}

#[tokio::test]
async fn big_files_are_copied_and_moved_by_streaming() {
    let w = ws();
    let big: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(w.root.join("big.bin"), &big).unwrap();
    let out = w
        .run(json!({"name": "copy", "from": "big.bin", "to": "copy/big.bin"}))
        .await
        .unwrap();
    assert_eq!(out["bytes"], big.len());
    assert_eq!(std::fs::read(w.root.join("copy/big.bin")).unwrap(), big);
    // Out of the workspace and back: across the boundary, still whole.
    let away = w.home.join("big.bin");
    w.run(json!({"name": "move", "from": "copy/big.bin", "to": away.display().to_string()}))
        .await
        .unwrap();
    assert_eq!(std::fs::read(&away).unwrap(), big);
    w.run(json!({"name": "move", "from": away.display().to_string(), "to": "back.bin"}))
        .await
        .unwrap();
    assert_eq!(std::fs::read(w.root.join("back.bin")).unwrap(), big);
    assert!(!away.exists());
}

#[tokio::test]
async fn undo_copies_go_once_they_cannot_be_used() {
    let w = ws();
    w.write("n.txt", "0");
    for i in 1..=MAX_UNDO + 1 {
        w.run(json!({"name": "write_file", "path": "n.txt", "text": i.to_string(), "overwrite": true}))
            .await
            .unwrap();
    }
    let undo = w.root.join(".opendive/undo");
    let kept = std::fs::read_dir(&undo).unwrap().count();
    assert_eq!(kept, MAX_UNDO, "one folder per undoable call");
    assert!(
        !undo.join("1").exists(),
        "the oldest went with its journal entry"
    );
    w.run(json!({"name": "undo"})).await.unwrap();
    assert_eq!(w.read("n.txt"), MAX_UNDO.to_string());
    assert_eq!(std::fs::read_dir(&undo).unwrap().count(), MAX_UNDO - 1);
}

/// A file replaced whole keeps its permissions: a private file stays
/// private, a script stays runnable.
#[cfg(unix)]
#[tokio::test]
async fn a_replaced_file_keeps_its_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let w = ws();
    for (name, mode) in [("private.txt", 0o600), ("run.sh", 0o755)] {
        w.write(name, "old");
        std::fs::set_permissions(w.root.join(name), std::fs::Permissions::from_mode(mode)).unwrap();
        w.run(json!({"name": "write_file", "path": name, "text": "new", "overwrite": true}))
            .await
            .unwrap();
        assert_eq!(w.read(name), "new");
        let now = std::fs::metadata(w.root.join(name))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(now & 0o777, mode, "{name}");
    }
}

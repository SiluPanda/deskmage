//! What `deskmage` does with its arguments; see `deskmage --help`.

use std::io::{IsTerminal, Read};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

#[cfg(any(unix, windows))]
use crate::daemon;
use crate::decider::DeciderChoice;
use crate::models::{GrounderChoice, Grounding};
use crate::{check, decider, demo, doctor, inspect, models, parse_mode, playbook, task, voice};
use clap::{Parser, Subcommand};
use deskmage_bench::rig::{Rig, RigExtras};
use deskmage_bench::sim::SimConfig;
use deskmage_brain::models::store::ModelStore;
use deskmage_brain::planner::log::PlanLog;
use deskmage_brain::task::TaskStop;
use deskmage_core::decide::DecisionGate;
use deskmage_core::shadow::ShadowTools;
use deskmage_core::telemetry::{Clock, TurnClocks};

#[derive(Parser)]
#[command(
    name = "deskmage",
    version,
    about = "Fast, safe computer use: a native agent runtime with a code-enforced risk firewall"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Print version and protocol information.
    Version,
    /// See what deskmage does, on a simulated desktop: instant commands,
    /// the risk firewall, a playbook replayed with no model, a tool call
    /// against 36 clicks, aim checks and the six clocks. No API key, no
    /// permission; nothing touches your real screen, keyboard or sound.
    Demo {
        /// Only these acts, in this order (all six when none is named).
        #[arg(value_enum)]
        acts: Vec<demo::Act>,
        /// Ask nothing: run straight through, and refuse every Red step
        /// (what happens anyway when not run in a terminal).
        #[arg(long)]
        no_input: bool,
    },
    /// Check permissions, displays and browsers.
    Doctor {
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// What macOS allows this program now, as bits: for the window in which
    /// the app asks for its permissions.
    #[cfg(target_os = "macos")]
    #[command(hide = true)]
    Permissions,
    /// Validate a batch or planner output (file, or stdin) without running it.
    Check {
        file: Option<PathBuf>,
        /// Override the batch's mode: background, auto, drive, guide or
        /// dry-run.
        #[arg(long)]
        mode: Option<String>,
    },
    /// Show how the risk firewall classifies one action.
    Firewall {
        /// The action, as JSON (e.g. '{"op":"key","combo":"Return"}').
        action: String,
        /// Bundle id of the app the action lands in.
        #[arg(long)]
        app: Option<String>,
        /// Display name of that app.
        #[arg(long)]
        app_name: Option<String>,
        /// Page URL (browsers).
        #[arg(long)]
        url: Option<String>,
        /// Label of the element the action lands on.
        #[arg(long)]
        label: Option<String>,
        /// Its accessibility role (AXButton, AXTextField, …).
        #[arg(long)]
        role: Option<String>,
        /// The element is a secure (password) field.
        #[arg(long)]
        secure: bool,
        /// The field's autocomplete hint (web), e.g. one-time-code or cc-number.
        #[arg(long)]
        autocomplete: Option<String>,
        /// The field's input type (web), e.g. password or email.
        #[arg(long)]
        input_type: Option<String>,
        /// Terminals: the current input line.
        #[arg(long)]
        terminal_line: Option<String>,
        /// The dialog's default button, which Return presses.
        #[arg(long, value_name = "LABEL")]
        default_button: Option<String>,
        /// What you asked for: "fill in the form, but do not submit it".
        #[arg(long, value_name = "TEXT")]
        request: Option<String>,
        /// Execution mode: background, auto, drive, guide or dry-run.
        #[arg(long, default_value = "background")]
        mode: String,
        /// For a `tool` action: the workspace folder its paths are in
        /// (default: the current folder). Only looked at, never changed.
        #[arg(long, value_name = "DIR")]
        workspace: Option<PathBuf>,
        /// Print the verdict as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Serve the protocol on a private socket (a named pipe on Windows),
    /// driving this desktop: the overlay and the Esc×2 kill switch come with
    /// it (and on macOS the menu-bar item and the ⌃⌥Space command bar,
    /// where --planner carries out what you type).
    Daemon {
        /// Drive the built-in simulated desktop instead of this one.
        #[arg(long)]
        sim: bool,
        #[arg(long)]
        socket: Option<PathBuf>,
        #[command(flatten)]
        planner: PlannerArg,
        #[command(flatten)]
        workspace: WorkspaceArg,
        #[command(flatten)]
        grounder: GrounderArg,
        #[command(flatten)]
        decider: DeciderArg,
        #[command(flatten)]
        native: NativeArgs,
    },
    /// Serve MCP on stdin/stdout, so other agents can use deskmage. Tool
    /// calls go to the running daemon, through its firewall.
    Mcp {
        /// The daemon's socket (default: the one `deskmage daemon` uses).
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    /// Talk with the agent: a live model hears the microphone and answers
    /// aloud, and acts through the engine. Talking over it cuts it off, Esc
    /// silences it, and instant commands ("scroll down") run on the spot.
    /// Lines typed on stdin go to the model as text; the end of input or
    /// Ctrl-C ends the session. Events print as JSON lines.
    Voice {
        /// The live model service: gemini (Gemini Live) or openai (OpenAI
        /// Realtime). Its key comes from the environment (GEMINI_API_KEY,
        /// OPENAI_API_KEY) or the keychain (service dev.deskmage.app,
        /// account gemini or openai).
        #[arg(long, default_value = "gemini")]
        backend: String,
        /// The model (default: gemini-4-live, or gpt-realtime-2.1).
        #[arg(long)]
        model: Option<String>,
        /// The service's WebSocket URL: wss://, or ws:// to this machine.
        #[arg(long)]
        url: Option<String>,
        /// A voice the service offers, for the agent.
        #[arg(long)]
        voice: Option<String>,
        /// How the agent acts: drive, auto, background, guide or dry-run.
        #[arg(long, default_value = "drive")]
        mode: String,
        /// Also stream the screen to the model, about a frame a second.
        #[arg(long, conflicts_with = "no_capture")]
        video: bool,
        /// Always wait the usual pause before a command runs, even after one
        /// no more words can change ("new tab"): for people who pause
        /// longer than 200 ms between a short command's words.
        #[arg(long)]
        no_quick_pause: bool,
        /// Talk to the built-in simulated desktop and sound device instead
        /// of this computer's.
        #[arg(long)]
        sim: bool,
        /// With --sim: what the simulated microphone hears first, a 16 kHz
        /// mono WAV file (then a quiet room).
        #[arg(long, value_name = "WAV", requires = "sim")]
        mic: Option<PathBuf>,
        #[command(flatten)]
        workspace: WorkspaceArg,
        #[command(flatten)]
        grounder: GrounderArg,
        #[command(flatten)]
        decider: DeciderArg,
        #[command(flatten)]
        native: NativeArgs,
    },
    /// The local models: the ones that carry out a request in words, and
    /// the ones that find what a plan describes on the screen ("the gear
    /// icon"). List them, download one (it asks first), verify or remove
    /// them.
    Models {
        #[command(subcommand)]
        cmd: Option<ModelsCmd>,
    },
    /// The 1-pass decision gate: ask its model a question, or fit its
    /// calibration to recorded decisions.
    Decide {
        #[command(subcommand)]
        cmd: DecideCmd,
    },
    /// Recorded tasks ("muscle memory"), replayed with no model: list,
    /// show, run, match a request, or remove them.
    Playbook {
        #[command(subcommand)]
        cmd: Option<PlaybookCmd>,
    },
    /// Carry out a request in words: a playbook that matches replays with
    /// no model; otherwise the planner works turn by turn, its "done"
    /// checked by the --decider, and an --advisor asked when it is stuck.
    /// Every step passes the firewall.
    Task(TaskArgs),
    /// Run one batch and print its result and six clocks.
    Run {
        file: Option<PathBuf>,
        /// Run against the built-in simulated desktop.
        #[arg(long)]
        sim: bool,
        #[arg(long)]
        mode: Option<String>,
        /// If the batch completes, keep it as a playbook of this name.
        #[arg(long, value_name = "NAME", requires = "goal")]
        record: Option<String>,
        /// What the batch does, in the words that should run it again
        /// ("find my Q4 revenue deck note"). Typed text these words
        /// contain becomes a parameter.
        #[arg(long, value_name = "TEXT", requires = "record")]
        goal: Option<String>,
        #[command(flatten)]
        workspace: WorkspaceArg,
        #[command(flatten)]
        grounder: GrounderArg,
        #[command(flatten)]
        decider: DeciderArg,
        #[command(flatten)]
        native: NativeArgs,
    },
}

#[derive(clap::Args)]
struct TaskArgs {
    /// What to do, in words ("find my Q4 revenue deck note").
    request: String,
    /// Run against the built-in simulated desktop.
    #[arg(long)]
    sim: bool,
    /// How the planner's batches run: auto (the default: in the background,
    /// with the pointer only where an app offers no other way), background
    /// (never with the pointer) or drive (always).
    #[arg(long)]
    mode: Option<String>,
    /// Keep a clean planner run as a playbook, named NAME or after the
    /// request. (A playbook that drifted is healed either way.)
    #[arg(long, value_name = "NAME", num_args = 0..=1, default_missing_value = "")]
    record: Option<String>,
    /// Do not look for a playbook first.
    #[arg(long)]
    no_playbooks: bool,
    /// Planner turns before the task is given up (default: 12, and 16 with a
    /// small local model, which takes smaller steps).
    #[arg(long)]
    max_turns: Option<u32>,
    /// Send the planner the accessibility outline only, no screenshots.
    #[arg(long)]
    no_screenshots: bool,
    /// Print the whole report as JSON. So it is, too, when the output is
    /// not a terminal.
    #[arg(long)]
    json: bool,
    /// Add to FILE what the planner was shown and what it answered, word for
    /// word, and each step: for finding out why a task went wrong. It holds
    /// what was on your screen, so read it before you give it to anyone.
    #[arg(long, value_name = "FILE")]
    log: Option<PathBuf>,
    #[command(flatten)]
    planner: PlannerArg,
    #[command(flatten)]
    workspace: WorkspaceArg,
    #[command(flatten)]
    grounder: GrounderArg,
    #[command(flatten)]
    decider: DeciderArg,
    #[command(flatten)]
    native: NativeArgs,
}

type DynPlanner = Arc<dyn deskmage_brain::planner::Planner>;

/// The turn-based planner, and the advisor it gets when stuck.
#[derive(clap::Args, Default, Clone, Debug)]
struct PlannerArg {
    /// What plans: local (a model from `deskmage models`, run on this
    /// computer), anthropic (Claude), openai (the Responses API), gemini,
    /// ollama (a local server), compat (any OpenAI-compatible Chat
    /// Completions server; its key, if it needs one, in
    /// $DESKMAGE_PLANNER_API_KEY) or none. Default: local if a planning
    /// model is installed, else none. Cloud keys come from the environment
    /// or the keychain, as `deskmage doctor` lists them.
    #[arg(long, value_name = "API")]
    planner: Option<String>,
    /// The model (default for local: the one installed; for anthropic:
    /// claude-opus-5-5).
    #[arg(long, value_name = "NAME", requires = "planner")]
    planner_model: Option<String>,
    /// The API root (needed for compat; for the others, a gateway).
    #[arg(long, value_name = "URL", requires = "planner")]
    planner_url: Option<String>,
    /// How the planner is asked: full (every action, the conversation and
    /// a screenshot) or compact (a short prompt a small local model can
    /// follow, one step per line). Default: compact for Deskmage's own
    /// model, else full.
    #[arg(long, value_name = "STYLE", requires = "planner")]
    planner_prompt: Option<task::Prompt>,
    /// A frontier model asked for advice only when the planner is stuck
    /// (one target failing twice, nothing changing twice, a "done" the
    /// check does not bear out), at most twice a task. The same APIs; a
    /// compat server's key in $DESKMAGE_ADVISOR_API_KEY.
    #[arg(long, value_name = "API")]
    advisor: Option<String>,
    #[arg(long, value_name = "NAME", requires = "advisor")]
    advisor_model: Option<String>,
    #[arg(long, value_name = "URL", requires = "advisor")]
    advisor_url: Option<String>,
}

impl PlannerArg {
    fn open(c: &task::PlannerChoice, flag: &str, key_env: &str) -> Result<DynPlanner, String> {
        let compat_key = std::env::var(key_env)
            .ok()
            .and_then(deskmage_core::secret::Secret::new);
        task::open_planner(
            c,
            flag,
            |p| decider::cloud_key(p, deskmage_core::secret::process_env, crate::keychain()),
            compat_key,
        )
    }

    /// The planner (a local one is run by `llama_server`), or why there is
    /// none, for whoever needs one. The outer error is a mistake in the
    /// flags.
    fn planner(
        &self,
        llama_server: Option<&PathBuf>,
        log: Option<Arc<PlanLog>>,
    ) -> Result<Result<DynPlanner, String>, String> {
        let Some(api) = &self.planner else {
            return Ok(task::installed_planner(llama_server, log));
        };
        if api.eq_ignore_ascii_case(task::NO_PLANNER) {
            return Ok(Err(
                "that needs a planner, and --planner none turns it off".into()
            ));
        }
        let c = task::PlannerChoice {
            api: api.clone(),
            model: self.planner_model.clone(),
            url: self.planner_url.clone(),
            prompt: self.planner_prompt,
            llama_server: llama_server.cloned(),
            log,
        };
        Self::open(&c, "planner", task::COMPAT_KEY_ENV[0]).map(Ok)
    }

    /// What carries out the command bar's requests.
    #[cfg(target_os = "macos")]
    fn planning(&self, llama_server: Option<&PathBuf>) -> Result<crate::bar::Planning, String> {
        use crate::bar::Planning;
        let planning = if self.planner.is_none() {
            // Looked for when it is needed: it may be installed later.
            Planning::installed(llama_server.cloned())
        } else {
            match self.planner(llama_server, None)? {
                Ok(p) => Planning::with(p),
                Err(why) => Planning::without(why),
            }
        };
        Ok(planning.with_advisor(self.advisor(None)?))
    }

    /// These flags on a daemon that has no command bar.
    fn unused_by_the_daemon(&self) -> Result<(), String> {
        if self.planner.is_none() && self.advisor.is_none() {
            return Ok(());
        }
        Err(
            "daemon: --planner and --advisor are for the command bar, which only the macOS \
             desktop has; `deskmage task` carries out a request here"
                .into(),
        )
    }

    fn advisor(&self, log: Option<Arc<PlanLog>>) -> Result<Option<DynPlanner>, String> {
        let Some(api) = &self.advisor else {
            return Ok(None);
        };
        let c = task::PlannerChoice {
            api: api.clone(),
            model: self.advisor_model.clone(),
            url: self.advisor_url.clone(),
            prompt: Some(task::Prompt::Full),
            llama_server: None,
            log,
        };
        Self::open(&c, "advisor", task::COMPAT_KEY_ENV[1]).map(Some)
    }
}

#[derive(Subcommand)]
#[allow(
    clippy::large_enum_variant,
    reason = "parsed once from the command line: a box would only add an allocation"
)]
enum PlaybookCmd {
    /// The playbooks, with their triggers and parameters (the default).
    List,
    /// Print a playbook.
    Show { name: String },
    /// Replay a playbook. Every step goes through the firewall: Red steps
    /// ask you first. It stops where the screen is not what it expects.
    Run {
        name: String,
        /// A parameter, NAME=VALUE. Secret ones are read from
        /// $DESKMAGE_SECRET_<NAME> instead.
        #[arg(long = "param", value_name = "NAME=VALUE")]
        params: Vec<String>,
        /// Run against the built-in simulated desktop.
        #[arg(long)]
        sim: bool,
        #[command(flatten)]
        workspace: WorkspaceArg,
        #[command(flatten)]
        grounder: GrounderArg,
        #[command(flatten)]
        decider: DeciderArg,
        #[command(flatten)]
        native: NativeArgs,
    },
    /// The playbook a request would run, and the arguments it gives.
    Match { request: String },
    /// Delete a playbook.
    Remove { name: String },
    /// Print the folder playbooks are kept in ($DESKMAGE_PLAYBOOKS
    /// overrides it).
    Dir,
}

#[derive(Subcommand)]
enum ModelsCmd {
    /// The models deskmage knows, and which are installed (the default).
    List,
    /// Download a model, checked against its pinned size and SHA-256
    /// (it asks first).
    Pull {
        /// Default: the one that carries out requests in words.
        model: Option<String>,
        /// Download without asking.
        #[arg(long)]
        yes: bool,
    },
    /// Read installed models again and check them against their hashes.
    Verify { model: Option<String> },
    /// Keep the planning model loaded until you press Ctrl-C: `deskmage task`
    /// then starts without loading it each time.
    Keep {
        /// Default: the one that is installed.
        model: Option<String>,
        /// The llama-server to run it with (default: deskmage's own, or the
        /// one on the PATH).
        #[arg(long, value_name = "PROGRAM")]
        llama_server: Option<PathBuf>,
    },
    /// Delete a model's files.
    Remove { model: String },
    /// Print the folder models are kept in ($DESKMAGE_MODELS overrides it).
    Dir,
}

#[derive(Subcommand)]
enum DecideCmd {
    /// Ask the decision model one question, and print each answer's
    /// probability.
    Ask {
        /// The question.
        question: String,
        /// An answer, as ID=MEANING (give two or more).
        #[arg(long = "choice", value_name = "ID=MEANING", required = true)]
        choices: Vec<String>,
        /// What the model reads before the question.
        #[arg(long, default_value = "")]
        context: String,
        /// Its kind, for calibration: done, stale, risk, addressed or other.
        #[arg(long, default_value = "other")]
        kind: String,
        #[command(flatten)]
        decider: DeciderArg,
    },
    /// Fit a temperature for each kind of question to recorded decisions
    /// (JSON lines of kind, probs and truth), and print how well
    /// calibrated they were before and after.
    Calibrate {
        samples: PathBuf,
        /// The decision model they were recorded from.
        #[arg(long)]
        model: String,
        /// Write the fitted temperatures here (for --decider-calibration);
        /// without it they are printed.
        #[arg(long)]
        out: Option<PathBuf>,
        /// A kind needs this many samples to be fitted (default 30).
        #[arg(long)]
        min_samples: Option<usize>,
    },
}

/// The grounding model that finds targets a plan describes (`vla_hint`).
#[derive(clap::Args, Default, Clone, Debug)]
struct GrounderArg {
    /// A model from `deskmage models`, run for the session by llama.cpp's
    /// llama-server on a loopback port. It sees only the masked screen.
    #[arg(long, value_name = "MODEL", conflicts_with = "grounder_url")]
    grounder: Option<String>,
    /// Or a vision server that is already running a grounding model: its
    /// OpenAI-compatible root, such as http://127.0.0.1:8080/v1.
    #[arg(long, value_name = "URL")]
    grounder_url: Option<String>,
    /// The model's name on that server.
    #[arg(long, value_name = "NAME", requires = "grounder_url")]
    grounder_model: Option<String>,
    /// How that model is prompted: holo or deixis (default: deixis if its
    /// name says so, else holo).
    #[arg(long, value_name = "STYLE", requires = "grounder_url")]
    grounder_prompt: Option<String>,
    /// Let a grounding server on another machine (https) see the masked
    /// screen.
    #[arg(long, requires = "grounder_url")]
    grounder_remote: bool,
    /// The llama-server program that runs local models (default: on PATH,
    /// or Homebrew's).
    #[arg(long, value_name = "PATH")]
    llama_server: Option<PathBuf>,
}

impl GrounderArg {
    /// The grounder, started now (a catalog model loads in llama-server).
    fn open(&self) -> Result<Grounding, String> {
        models::open_grounder(&GrounderChoice {
            model: self.grounder.clone(),
            url: self.grounder_url.clone(),
            name: self.grounder_model.clone(),
            prompt: self.grounder_prompt.clone(),
            allow_remote: self.grounder_remote,
            llama_server: self.llama_server.clone(),
        })
    }
}

/// The 1-pass decision gate: a model that double-checks each Yellow step
/// for risk the rules cannot see (a send button drawn as an icon), and can
/// only make a step Red, never less.
#[derive(clap::Args, Default, Clone, Debug)]
struct DeciderArg {
    /// The decision model's API: logprob (an instruct model on a local
    /// server that returns log-probabilities: llama-server, Ollama 0.12.11
    /// or newer, LM Studio, vLLM), systemone (a native decision model under
    /// llama.cpp), typesafe (Jev, TypeSafe's cloud) or openai (OpenAI's
    /// Decisions API).
    #[arg(long, value_name = "API")]
    decider: Option<String>,
    /// The server's root, such as http://127.0.0.1:8080/v1 (the cloud's by
    /// default for typesafe and openai).
    #[arg(long, value_name = "URL", requires = "decider")]
    decider_url: Option<String>,
    /// The model's name (default for typesafe: jev-1.16.0; for openai:
    /// gpt-6-luna).
    #[arg(long, value_name = "NAME", requires = "decider")]
    decider_model: Option<String>,
    /// The model takes images: show it the masked screen around the target.
    #[arg(long, requires = "decider")]
    decider_vision: bool,
    /// Let a decider on another machine (https) be sent each checked step's
    /// context (and with --decider-vision, the masked screen). typesafe and
    /// openai need it.
    #[arg(long, requires = "decider")]
    decider_remote: bool,
    /// Fitted temperatures for the model, from `deskmage decide calibrate`.
    /// They temper only answers from that model, as the server names it:
    /// to calibrate a cloud model, pin its snapshot with --decider-model.
    #[arg(long, value_name = "FILE", requires = "decider")]
    decider_calibration: Option<PathBuf>,
}

impl DeciderArg {
    fn open(&self) -> Result<Option<DecisionGate>, String> {
        let Some(api) = &self.decider else {
            return Ok(None);
        };
        decider::open_decider(
            &DeciderChoice {
                api: api.clone(),
                url: self.decider_url.clone(),
                model: self.decider_model.clone(),
                vision: self.decider_vision,
                allow_remote: self.decider_remote,
                calibration: self.decider_calibration.clone(),
            },
            |p| decider::cloud_key(p, deskmage_core::secret::process_env, crate::keychain()),
        )
        .map(Some)
    }
}

/// The engine's optional parts: tools, a grounding model, a decision gate.
fn extras(
    workspace: &WorkspaceArg,
    grounding: &Grounding,
    decider: &DeciderArg,
) -> Result<RigExtras, String> {
    Ok(RigExtras {
        tools: workspace.open()?,
        grounder: grounding.grounder.clone(),
        decisions: decider.open()?,
    })
}

/// The folder the agent's `tool` steps work in.
#[derive(clap::Args, Default)]
struct WorkspaceArg {
    /// A folder whose files the agent may work on directly with tools:
    /// reading freely, writing with undo; deleting, leaving the folder and
    /// shell commands (sandboxed to it) ask you first. Without it, there
    /// are no tools.
    #[arg(long, value_name = "DIR")]
    workspace: Option<PathBuf>,
}

impl WorkspaceArg {
    fn open(&self) -> Result<Option<Arc<ShadowTools>>, String> {
        let Some(dir) = &self.workspace else {
            return Ok(None);
        };
        let tools = ShadowTools::open(dir).map_err(|e| format!("--workspace: {e}"))?;
        let shell = if tools.sandbox().is_sandboxed() {
            format!("confined to it by {}", tools.sandbox().describe())
        } else {
            "NOT sandboxed on this system: each one asks you".to_string()
        };
        eprintln!(
            "deskmage: workspace {} (shell commands {shell})",
            tools.root().display()
        );
        Ok(Some(tools))
    }
}

/// How to drive this desktop (ignored with --sim).
#[derive(clap::Args, Debug, Clone)]
struct NativeArgs {
    /// Do not capture the screen: no Screen Recording permission needed
    /// (macOS), but no frame-diff waits (`frame_diff_pct`, `ui_settled`)
    /// either.
    #[arg(long)]
    no_capture: bool,
    /// Also drive a Chromium browser over DevTools: `auto`, or the
    /// user-data directory of the browser to use. Its remote debugging
    /// must be on; deskmage only uses an endpoint you turned on.
    #[arg(long, value_name = "DIR|auto")]
    cdp: Option<String>,
    /// Observe and act only in this process (testing, or "work in this
    /// app only").
    #[arg(long, value_name = "PID")]
    scope_pid: Option<i32>,
    /// Behave as Deskmage.app: ask for missing permissions in a window.
    #[arg(long, hide = true)]
    app: bool,
}

/// Started as Deskmage.app: the bundle's executable is `Deskmage` and it
/// gets no arguments (old macOS versions may add a `-psn_…` one). A CLI
/// invocation, under any name, has a subcommand.
fn launched_as_app(args: &[std::ffi::OsString]) -> bool {
    let named_app = args
        .first()
        .and_then(|a| std::path::Path::new(a).file_name())
        .is_some_and(|n| n == "Deskmage");
    named_app
        && args
            .iter()
            .skip(1)
            .all(|a| a.to_string_lossy().starts_with("-psn_"))
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn native_options(a: &NativeArgs, shell: bool, parts: RigExtras) -> crate::native::NativeOptions {
    use crate::native::{BrowserChoice, NativeOptions};
    NativeOptions {
        capture: !a.no_capture,
        browser: a.cdp.as_deref().map(|c| match c {
            "auto" => BrowserChoice::Auto,
            dir => BrowserChoice::Profile(PathBuf::from(dir)),
        }),
        scope_pid: a.scope_pid,
        shell,
        app: a.app,
        tools: parts.tools,
        grounder: parts.grounder,
        decisions: parts.decisions,
        #[cfg(target_os = "macos")]
        planning: Arc::new(crate::bar::Planning::installed(None)),
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
const NO_NATIVE_BACKEND: &str = "this OS has no native backend; pass --sim";

/// The daemon's private socket: a Unix socket, or a named pipe on Windows.
#[cfg(not(any(unix, windows)))]
const NO_LOCAL_SOCKET: &str = "the daemon's private local socket is not built for this OS";

/// `deskmage daemon --sim`: the protocol on the simulated desktop.
#[cfg(any(unix, windows))]
fn sim_daemon(socket: Option<PathBuf>, parts: RigExtras) -> Result<(), String> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    rt.block_on(async {
        let path = socket.unwrap_or_else(daemon::default_socket_path);
        let (listener, owner) = daemon::bind(&path).await.map_err(|e| e.to_string())?;
        let mut rig = Rig::basic_with(SimConfig::default(), parts);
        rig.start_frames();
        eprintln!(
            "deskmage daemon (simulated desktop) listening on {}",
            path.display()
        );
        let served = daemon::serve(listener, owner, rig.engine.clone(), interrupted()).await;
        daemon::release(&path);
        served.map_err(|e| e.to_string())
    })
}

#[cfg(not(any(unix, windows)))]
fn sim_daemon(_: Option<PathBuf>, _: RigExtras) -> Result<(), String> {
    Err(NO_LOCAL_SOCKET.into())
}

/// `deskmage mcp`: MCP on stdio, bridged to the running daemon.
#[cfg(any(unix, windows))]
fn mcp_bridge(socket: Option<PathBuf>) -> Result<(), String> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let served = rt.block_on(crate::mcp::serve_stdio(
        socket.unwrap_or_else(daemon::default_socket_path),
    ));
    // Stdin's reader thread cannot be interrupted: do not wait on it.
    rt.shutdown_timeout(std::time::Duration::from_millis(100));
    served.map_err(|e| e.to_string())
}

#[cfg(not(any(unix, windows)))]
fn mcp_bridge(_: Option<PathBuf>) -> Result<(), String> {
    Err(NO_LOCAL_SOCKET.into())
}

fn read_input(file: Option<PathBuf>) -> Result<String, String> {
    match file {
        Some(p) if p.as_os_str() != "-" => {
            std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))
        }
        _ => {
            let mut s = String::new();
            std::io::stdin()
                .read_to_string(&mut s)
                .map_err(|e| format!("stdin: {e}"))?;
            Ok(s)
        }
    }
}

/// Ctrl-C, SIGTERM or SIGHUP: either way, shut down cleanly (abort and
/// release input, remove the socket). A second one stops at once.
fn interrupted() -> impl std::future::Future<Output = ()> + Send + 'static {
    crate::signals::interrupted()
}

/// `deskmage models keep`: until Ctrl-C.
fn keep_model(
    store: &ModelStore,
    id: Option<&str>,
    program: Option<&PathBuf>,
) -> Result<String, String> {
    eprintln!("deskmage: loading the model … (the first time can take a few minutes)");
    let (m, _keeper) = models::keep(store, id, program)?;
    eprintln!("deskmage: {} is loaded. Ctrl-C lets go of it.", m.id);
    tokio::runtime::Builder::new_current_thread()
        .build()
        .map_err(|e| e.to_string())?
        .block_on(interrupted());
    Ok(String::new())
}

/// The program, from its arguments to its exit code.
pub fn main() -> ExitCode {
    // Before anything is started: no signal ends the process with a model
    // server left running.
    if let Err(e) = crate::signals::install() {
        eprintln!(
            "deskmage: signals cannot be caught ({e}): a Ctrl-C may leave a model server running"
        );
    }
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let app = launched_as_app(&args);
    let cmd = if app {
        Cmd::Daemon {
            sim: false,
            socket: None,
            // Tools, grounding and the decision gate are opt-in: the app
            // starts without them. Its command bar plans with the model
            // installed here, if there is one.
            planner: PlannerArg::default(),
            workspace: WorkspaceArg::default(),
            grounder: GrounderArg::default(),
            decider: DeciderArg::default(),
            native: NativeArgs {
                no_capture: false,
                cdp: None,
                scope_pid: None,
                app: true,
            },
        }
    } else {
        Cli::parse().cmd
    };
    match run(cmd) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("deskmage: {e}");
            // An app has no terminal to read this in.
            #[cfg(target_os = "macos")]
            if app {
                deskmage_platform_macos::system::alert("Deskmage could not start", &e);
            }
            ExitCode::from(2)
        }
    }
}

/// `deskmage demo | head` closes the pipe once it has its lines. The next one
/// ends the demo, and that is no crash to report. (Only for the demo, which
/// touches nothing real: elsewhere, a result that could not be printed is
/// worth a word.)
fn quiet_once_no_one_reads() {
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // What `println!` says: 32 is EPIPE, 109 and 232 are Windows' words
        // for a pipe that has ended and for one that is being closed.
        let no_one_reads = info.payload_as_str().is_some_and(|said| {
            said.starts_with("failed printing to stdout")
                && ["(os error 32)", "(os error 109)", "(os error 232)"]
                    .iter()
                    .any(|code| said.ends_with(code))
        });
        if !no_one_reads {
            report(info);
        }
    }));
}

fn run(cmd: Cmd) -> Result<ExitCode, String> {
    match cmd {
        Cmd::Demo { acts, no_input } => {
            quiet_once_no_one_reads();
            let asks =
                !no_input && std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
            let human: Arc<dyn demo::Human> = if asks {
                Arc::new(demo::Keyboard)
            } else {
                Arc::new(demo::NoOne)
            };
            let style = demo::Style::detect();
            let scratch = tempfile::Builder::new()
                .prefix("deskmage-demo-")
                .tempdir()
                .map_err(|e| format!("a temporary folder for the demo: {e}"))?;
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?;
            let shown = rt.block_on(demo::run(&acts, human, style, scratch.path()));
            // Every task, and the files it held open, ends with the runtime.
            drop(rt);
            let removed = scratch.close().map_err(|e| e.to_string());
            let held = demo::all_held(&shown) && removed.is_ok();
            demo::finish(&shown, removed, style);
            return Ok(if held {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            });
        }
        Cmd::Version => {
            let v = deskmage_core::protocol::ProtocolVersion::CURRENT;
            println!(
                "deskmage {} (protocol {}.{})",
                deskmage_core::VERSION,
                v.major,
                v.minor
            );
        }
        Cmd::Doctor { json } => {
            let r = doctor::gather();
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&r).map_err(|e| e.to_string())?
                );
            } else {
                print!("{}", doctor::render(&r));
            }
        }
        #[cfg(target_os = "macos")]
        Cmd::Permissions => {
            use deskmage_platform_macos::system::Permissions;
            println!("{}", Permissions::current().bits());
        }
        Cmd::Check { file, mode } => {
            let mode = mode.as_deref().map(parse_mode).transpose()?;
            match check::check(&read_input(file)?, mode) {
                Ok(c) => print!("{}", check::render(&c)),
                Err(e) => {
                    println!("{e}");
                    return Ok(ExitCode::from(1));
                }
            }
        }
        Cmd::Firewall {
            action,
            app,
            app_name,
            url,
            label,
            role,
            secure,
            autocomplete,
            input_type,
            terminal_line,
            default_button,
            request,
            mode,
            workspace,
            json,
        } => {
            let s = inspect::Situation {
                app_bundle: app,
                app_name,
                url,
                label,
                role,
                secure,
                autocomplete,
                input_type,
                terminal_line,
                default_button,
                request,
                mode: parse_mode(&mode)?,
                workspace,
            };
            let v = inspect::classify(&action, &s)?;
            if json {
                println!(
                    "{}",
                    serde_json::json!({"tier": v.tier, "reasons": v.reasons})
                );
            } else {
                print!("{}", inspect::render(&v));
            }
        }
        Cmd::Daemon {
            sim: false,
            socket,
            planner,
            workspace,
            grounder,
            decider,
            native,
        } => {
            #[cfg(target_os = "macos")]
            let planning = Arc::new(planner.planning(grounder.llama_server.as_ref())?);
            #[cfg(not(target_os = "macos"))]
            planner.unused_by_the_daemon()?;
            // Started first, stopped last: the session's grounding model.
            let grounding = grounder.open()?;
            let parts = extras(&workspace, &grounding, &decider)?;
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            let opts = native_options(&native, true, parts);
            #[cfg(target_os = "macos")]
            let opts = crate::native::NativeOptions { planning, ..opts };
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            native_daemon(socket, opts)?;
            #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
            {
                let _ = (socket, native, parts);
                return Err(NO_NATIVE_BACKEND.into());
            }
        }
        Cmd::Daemon {
            sim: true,
            socket,
            planner,
            workspace,
            grounder,
            decider,
            ..
        } => {
            planner.unused_by_the_daemon()?;
            let grounding = grounder.open()?;
            sim_daemon(socket, extras(&workspace, &grounding, &decider)?)?;
        }
        Cmd::Models { cmd } => {
            let store = models::store()?;
            let out = match cmd.unwrap_or(ModelsCmd::List) {
                ModelsCmd::List => Ok(models::list(&store)),
                ModelsCmd::Pull { model, yes } => {
                    models::pull(&models::mirrored(store)?, model.as_deref(), yes)
                }
                ModelsCmd::Verify { model } => models::verify(&store, model.as_deref()),
                ModelsCmd::Keep {
                    model,
                    llama_server,
                } => keep_model(&store, model.as_deref(), llama_server.as_ref()),
                ModelsCmd::Remove { model } => models::remove(&store, &model),
                ModelsCmd::Dir => Ok(format!("{}\n", store.dir().display())),
            }?;
            print!("{out}");
        }
        Cmd::Playbook { cmd } => return playbook_cmd(cmd.unwrap_or(PlaybookCmd::List)),
        Cmd::Task(t) => return task_cmd(t),
        Cmd::Decide { cmd } => match cmd {
            DecideCmd::Ask {
                question,
                choices,
                context,
                kind,
                decider,
            } => {
                let gate = decider
                    .open()?
                    .ok_or("pass --decider (and --decider-url) to choose the model")?;
                let kind = kind.parse()?;
                let choices = decider::parse_choices(&choices)?;
                print!("{}", decider::ask(&gate, kind, context, question, choices)?);
            }
            DecideCmd::Calibrate {
                samples,
                model,
                out,
                min_samples,
            } => {
                let text = std::fs::read_to_string(&samples)
                    .map_err(|e| format!("{}: {e}", samples.display()))?;
                let (cal, table) = decider::calibrate(&text, &model, min_samples)?;
                let json = serde_json::to_string_pretty(&cal).map_err(|e| e.to_string())?;
                eprint!("{table}");
                match out {
                    Some(p) => std::fs::write(&p, json + "\n")
                        .map_err(|e| format!("{}: {e}", p.display()))?,
                    None => println!("{json}"),
                }
            }
        },
        Cmd::Mcp { socket } => mcp_bridge(socket)?,
        Cmd::Voice {
            backend,
            model,
            url,
            voice,
            mode,
            video,
            no_quick_pause,
            sim,
            mic,
            workspace,
            grounder,
            decider,
            native,
        } => {
            let backend = voice::Backend::parse(&backend)?;
            let mut cfg = deskmage_brain::voice::VoiceConfig {
                mode: parse_mode(&mode)?,
                voice,
                quick_pause: !no_quick_pause,
                ..Default::default()
            };
            if video {
                cfg.video = Some(Default::default());
            }
            // The key first: without one, nothing else is started.
            let (key, from) = voice::key_for(
                backend,
                deskmage_core::secret::process_env,
                crate::keychain(),
            )?;
            eprintln!(
                "deskmage: {} key from {}",
                backend.name(),
                match from {
                    deskmage_core::secret::KeySource::Env(var) => var.to_string(),
                    deskmage_core::secret::KeySource::Keychain => "the keychain".to_string(),
                }
            );
            let live = voice::live_backend(backend, key, url.as_deref(), model.as_deref())?;
            let mic = mic.as_deref().map(voice::read_wav).transpose()?;
            let grounding = grounder.open()?;
            let parts = extras(&workspace, &grounding, &decider)?;
            let (stats, ended) = if sim {
                sim_voice(live, cfg, mic.unwrap_or_default(), parts)?
            } else {
                native_voice(live, cfg, &native, parts)?
            };
            eprintln!(
                "{}",
                serde_json::json!({ "stats": stats, "ended": match &ended {
                    voice::Ended::ByUser(why) | voice::Ended::ByModel(why) => why,
                } })
            );
            if let voice::Ended::ByModel(why) = ended {
                return Err(why);
            }
        }
        Cmd::Run {
            file,
            sim: false,
            mode,
            record: Some(name),
            goal: Some(goal),
            workspace,
            grounder,
            decider,
            native,
        } => {
            let mode = mode.as_deref().map(parse_mode).transpose()?;
            let checked = check::check(&read_input(file)?, mode)?;
            let grounding = grounder.open()?;
            let store = playbook::store()?;
            let (result, saved) = native_session(
                &native,
                extras(&workspace, &grounding, &decider)?,
                move |engine, stop| {
                    Box::pin(async move {
                        Ok(playbook::run_and_record(
                            &engine,
                            checked.batch,
                            &goal,
                            &name,
                            &store,
                            stop.batch_cancel(),
                        )
                        .await)
                    })
                },
            )?;
            return recorded(&result, saved);
        }
        Cmd::Run {
            file,
            sim: true,
            mode,
            record: Some(name),
            goal: Some(goal),
            workspace,
            grounder,
            decider,
            ..
        } => {
            let mode = mode.as_deref().map(parse_mode).transpose()?;
            let checked = check::check(&read_input(file)?, mode)?;
            let grounding = grounder.open()?;
            let parts = extras(&workspace, &grounding, &decider)?;
            let store = playbook::store()?;
            let (result, saved) = sim_session(parts, move |rig| {
                Box::pin(async move {
                    Ok(playbook::run_and_record(
                        &rig.engine,
                        checked.batch,
                        &goal,
                        &name,
                        &store,
                        deskmage_core::runner::BatchCancel::new(),
                    )
                    .await)
                })
            })?;
            return recorded(&result, saved);
        }
        Cmd::Run {
            file,
            sim: false,
            mode,
            workspace,
            grounder,
            decider,
            native,
            ..
        } => {
            let mode = mode.as_deref().map(parse_mode).transpose()?;
            let checked = check::check(&read_input(file)?, mode)?;
            let grounding = grounder.open()?;
            let (result, clocks) = native_run(
                checked.batch,
                &native,
                extras(&workspace, &grounding, &decider)?,
            )?;
            println!(
                "{}",
                serde_json::to_string_pretty(&result).map_err(|e| e.to_string())?
            );
            eprintln!(
                "{}",
                serde_json::to_string(&clocks).map_err(|e| e.to_string())?
            );
            if !result.is_completed() {
                return Ok(ExitCode::from(1));
            }
        }
        Cmd::Run {
            file,
            sim: true,
            mode,
            workspace,
            grounder,
            decider,
            ..
        } => {
            let mode = mode.as_deref().map(parse_mode).transpose()?;
            let checked = check::check(&read_input(file)?, mode)?;
            let grounding = grounder.open()?;
            let parts = extras(&workspace, &grounding, &decider)?;
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?;
            let (result, clocks) = rt.block_on(async {
                let mut rig = Rig::basic_with(SimConfig::default(), parts);
                rig.start_frames();
                rig.wait_frames(2).await;
                let clocks = Arc::new(TurnClocks::new(tokio::time::Instant::now()));
                // Typed input: the command is complete the moment it is submitted.
                clocks.mark(Clock::Endpoint);
                let result = rig
                    .engine
                    .run_batch(checked.batch, Some(clocks.clone()), None)
                    .await;
                (result, clocks.record("run", 0))
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&result).map_err(|e| e.to_string())?
            );
            eprintln!(
                "{}",
                serde_json::to_string(&clocks).map_err(|e| e.to_string())?
            );
            if !result.is_completed() {
                return Ok(ExitCode::from(1));
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

type VoiceOutcome = (deskmage_brain::voice::VoiceStats, voice::Ended);

fn voice_parts(
    engine: Arc<deskmage_core::runner::Engine>,
    audio: Arc<dyn deskmage_core::platform::PlatformAudio>,
    live: Arc<dyn deskmage_brain::live::LiveBackend>,
) -> deskmage_brain::voice::VoiceParts {
    use deskmage_brain::instant::{Grammar, KeyStyle, Tier0};
    use deskmage_core::endpoint::{Endpointer, EndpointerConfig};
    deskmage_brain::voice::VoiceParts {
        engine,
        audio,
        live,
        tier0: Tier0::new(Grammar::new(KeyStyle::HERE)),
        vad: Box::new(Endpointer::new(EndpointerConfig::default())),
    }
}

/// A voice session with the simulated desktop: its sound device runs in
/// real time, and its microphone hears `mic` first.
fn sim_voice(
    live: Arc<dyn deskmage_brain::live::LiveBackend>,
    cfg: deskmage_brain::voice::VoiceConfig,
    mic: Vec<f32>,
    parts: RigExtras,
) -> Result<VoiceOutcome, String> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let out = rt.block_on(async move {
        let mut rig = Rig::basic_with(SimConfig::default(), parts);
        rig.start_frames();
        rig.engine.observe().await.map_err(|e| e.to_string())?;
        let parts = voice_parts(rig.engine.clone(), rig.sim.clone(), live);
        let session = deskmage_brain::voice::VoiceSession::start(parts, cfg)
            .await
            .map_err(|e| e.to_string())?;
        let device = tokio::spawn(voice::run_sim_device(rig.sim.clone(), mic));
        let out = voice::converse(
            session,
            voice::stdin_lines(),
            interrupted(),
            std::io::stdout(),
            |_| {},
        )
        .await;
        device.abort();
        Ok::<_, String>(out)
    });
    // Nothing waits on stdin's reader: it ends with the process.
    rt.shutdown_timeout(std::time::Duration::from_millis(100));
    out
}

/// The microphone and speaker, once the OS lets deskmage record.
#[cfg(target_os = "macos")]
async fn native_audio() -> Result<Arc<dyn deskmage_core::platform::PlatformAudio>, String> {
    use deskmage_core::platform::MicAccess;
    use deskmage_platform_macos::audio::MacAudio;
    // Off the main thread, whose loop shows the prompt; macOS prompts
    // only if it never asked.
    let access = tokio::task::spawn_blocking(|| {
        MacAudio::new().request_microphone(std::time::Duration::from_secs(60))
    })
    .await
    .map_err(|e| e.to_string())?;
    if !matches!(access, MicAccess::Granted) {
        return Err(format!(
            "the microphone is not available ({access:?}): allow the app that runs \
             deskmage (e.g. your terminal) in System Settings › Privacy & Security › \
             Microphone"
        ));
    }
    Ok(Arc::new(MacAudio::new()))
}

/// The microphone and speaker: the sound server, through its tools.
#[cfg(target_os = "linux")]
async fn native_audio() -> Result<Arc<dyn deskmage_core::platform::PlatformAudio>, String> {
    use deskmage_core::platform::{MicAccess, PlatformAudio};
    use deskmage_platform_linux::audio::PulseAudio;
    let audio = PulseAudio::new();
    let access = tokio::task::spawn_blocking({
        let a = audio.clone();
        move || a.microphone_access()
    })
    .await
    .map_err(|e| e.to_string())?;
    if access != MicAccess::Granted {
        return Err(
            "no sound server to record from: install pulseaudio-utils (pactl, parec, pacat) \
             and run PipeWire or PulseAudio"
                .into(),
        );
    }
    Ok(Arc::new(audio))
}

/// The microphone and speaker: WASAPI, once Windows' privacy settings
/// let desktop apps record.
#[cfg(windows)]
async fn native_audio() -> Result<Arc<dyn deskmage_core::platform::PlatformAudio>, String> {
    use deskmage_core::platform::{MicAccess, PlatformAudio};
    use deskmage_platform_win::WasapiAudio;
    let access = tokio::task::spawn_blocking(|| WasapiAudio.microphone_access())
        .await
        .map_err(|e| e.to_string())?;
    if matches!(access, MicAccess::Denied | MicAccess::Restricted) {
        return Err(format!(
            "the microphone is not available ({access:?}): turn on Settings › Privacy & \
             security › Microphone › Let desktop apps access your microphone"
        ));
    }
    Ok(Arc::new(WasapiAudio))
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn native_voice(
    live: Arc<dyn deskmage_brain::live::LiveBackend>,
    cfg: deskmage_brain::voice::VoiceConfig,
    args: &NativeArgs,
    parts: RigExtras,
) -> Result<VoiceOutcome, String> {
    use crate::native::{self, Native};
    use deskmage_core::platform::{OverlayCommand, PlatformOverlay};
    native::run(
        native_options(args, true, parts),
        Box::new(move |n: Native| {
            Box::pin(async move {
                let audio = native_audio().await?;
                let parts = voice_parts(n.engine.clone(), audio, live);
                let session = deskmage_brain::voice::VoiceSession::start(parts, cfg)
                    .await
                    .map_err(|e| e.to_string())?;
                // A single Esc silences the agent on the event tap's
                // thread, before anything else hears of it.
                let hush = session.hush_handle();
                n.hush.set(move || hush.hush());
                let quit = n.quit.clone();
                let stop = async move {
                    tokio::select! {
                        () = interrupted() => {}
                        () = quit.cancelled() => {}
                    }
                };
                let overlay = n.overlay.clone();
                let mut pill = voice::Pill::default();
                let out = voice::converse(
                    session,
                    voice::stdin_lines(),
                    stop,
                    std::io::stdout(),
                    move |e| {
                        if let Some((mode, text)) = pill.on(e) {
                            let _ = PlatformOverlay::apply(
                                &*overlay,
                                OverlayCommand::Pill { mode, text },
                            );
                        }
                    },
                )
                .await;
                n.hush.clear();
                Ok(out)
            })
        }),
    )
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn native_voice(
    _: Arc<dyn deskmage_brain::live::LiveBackend>,
    _: deskmage_brain::voice::VoiceConfig,
    _: &NativeArgs,
    _: RigExtras,
) -> Result<VoiceOutcome, String> {
    Err(NO_NATIVE_BACKEND.into())
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn native_daemon(
    socket: Option<PathBuf>,
    opts: crate::native::NativeOptions,
) -> Result<(), String> {
    use crate::native::{self, Native};
    #[cfg(target_os = "macos")]
    if opts.app && !native::may_run(&opts)? {
        return Ok(());
    }
    let path = socket.unwrap_or_else(daemon::default_socket_path);
    native::run(
        opts,
        Box::new(move |n: Native| {
            Box::pin(async move {
                let (listener, owner) = daemon::bind(&path).await.map_err(|e| e.to_string())?;
                eprintln!(
                    "deskmage daemon listening on {}{}",
                    path.display(),
                    n.browser
                        .as_ref()
                        .map(|b| format!(" (with {} over DevTools)", b.name))
                        .unwrap_or_default()
                );
                let quit = n.quit.clone();
                let shutdown = async move {
                    tokio::select! {
                        () = interrupted() => {}
                        () = quit.cancelled() => {}
                    }
                };
                let served = daemon::serve(listener, owner, n.engine.clone(), shutdown).await;
                daemon::release(&path);
                served.map_err(|e| e.to_string())
            })
        }),
    )
}

/// Print a recorded batch's result, and where it was kept.
fn recorded(
    result: &deskmage_core::runner::BatchResult,
    saved: Result<PathBuf, String>,
) -> Result<ExitCode, String> {
    println!(
        "{}",
        serde_json::to_string_pretty(result).map_err(|e| e.to_string())?
    );
    match saved {
        Ok(path) => {
            eprintln!("deskmage: recorded {}", path.display());
            Ok(ExitCode::SUCCESS)
        }
        Err(e) => {
            eprintln!("deskmage: {e}");
            Ok(ExitCode::from(1))
        }
    }
}

fn playbook_cmd(cmd: PlaybookCmd) -> Result<ExitCode, String> {
    let store = playbook::store()?;
    match cmd {
        PlaybookCmd::List => print!("{}", playbook::list_text(&store)),
        PlaybookCmd::Dir => println!("{}", store.dir().display()),
        PlaybookCmd::Show { name } => {
            let p = playbook::load(&store, &name)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&*p).map_err(|e| e.to_string())?
            );
        }
        PlaybookCmd::Remove { name } => {
            if !store.remove(&name).map_err(|e| e.to_string())? {
                return Err(format!("there is no playbook {name:?}"));
            }
            eprintln!("deskmage: removed {name}");
        }
        PlaybookCmd::Match { request } => {
            let Some(f) = store.find(&request, None) else {
                eprintln!("deskmage: no playbook matches {request:?}");
                return Ok(ExitCode::from(1));
            };
            println!(
                "{}",
                serde_json::json!({
                    "playbook": f.playbook.name,
                    "trigger": f.trigger,
                    "args": f.args,
                    "missing": f.missing,
                })
            );
        }
        PlaybookCmd::Run {
            name,
            params,
            sim,
            workspace,
            grounder,
            decider,
            native,
        } => {
            let book = playbook::load(&store, &name)?;
            let args = playbook::arguments(&book, &params, |k| std::env::var(k).ok())?;
            let grounding = grounder.open()?;
            let parts = extras(&workspace, &grounding, &decider)?;
            let rep = if sim {
                sim_session(parts, move |rig| {
                    Box::pin(async move {
                        playbook::run(
                            &rig.engine,
                            &store,
                            &book,
                            &args,
                            deskmage_core::runner::BatchCancel::new(),
                        )
                        .await
                    })
                })?
            } else {
                native_session(&native, parts, move |engine, stop| {
                    Box::pin(async move {
                        playbook::run(&engine, &store, &book, &args, stop.batch_cancel()).await
                    })
                })?
            };
            println!(
                "{}",
                serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
            );
            if !rep.is_completed() {
                return Ok(ExitCode::from(1));
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn task_cmd(t: TaskArgs) -> Result<ExitCode, String> {
    use crate::demo::Style;
    use crate::told::{Teller, ending, lacked_a_planner, thinking};
    use deskmage_brain::advisor::Advisor;
    use deskmage_brain::task::{Progress, Task, TaskConfig, TaskOutcome, TaskReport, with_answer};
    use deskmage_brain::voice::JpegOptions;

    let mode = t
        .mode
        .as_deref()
        .map(parse_mode)
        .transpose()?
        .unwrap_or(TaskConfig::default().mode);
    let log = t.log.as_deref().map(task::open_log).transpose()?;
    let planner = t
        .planner
        .planner(t.grounder.llama_server.as_ref(), log.clone())?;
    let advisor = t.planner.advisor(log.clone())?;
    let grounding = t.grounder.open()?;
    // One gate: the engine's risk checks and the task's "done" check.
    let gate = t.decider.open()?;
    let parts = RigExtras {
        tools: t.workspace.open()?,
        grounder: grounding.grounder.clone(),
        decisions: gate.clone(),
    };
    let store = if t.no_playbooks {
        None
    } else {
        Some(playbook::store()?)
    };
    // Why there is no planner, for a request that turns out to need one.
    let (planner, no_planner) = match planner {
        Ok(p) => (Some(p), None),
        Err(why) => (None, Some(why)),
    };
    let named = t.planner.planner.as_deref();
    let ours = named.is_none_or(|api| api.eq_ignore_ascii_case("local"))
        && t.planner.planner_model.is_none();
    // The built-in rules need neither.
    let known = deskmage_brain::instant::anywhere(&t.request).is_some();
    if let (Some(why), None, false) = (&no_planner, &store, known) {
        return Err(format!("with --no-playbooks, {why}"));
    }
    // Said before the desktop is asked for its permissions, which would be
    // for nothing.
    let fits = |s: &deskmage_core::playbook::PlaybookStore| s.find(&t.request, None).is_some();
    let nothing_fits = (planner.is_none() && !known && !store.as_ref().is_some_and(fits))
        .then(|| TaskReport::nothing_fits(&t.request));
    let secrets = task::secrets_from(std::env::vars());
    let cfg = TaskConfig {
        mode,
        max_turns: t.max_turns,
        screenshots: (!t.no_screenshots).then(JpegOptions::default),
        record: t.record,
        asked_in_terminal: std::io::stdin().is_terminal()
            || std::io::stdout().is_terminal()
            || std::io::stderr().is_terminal(),
        ..TaskConfig::default()
    };
    // A person at a terminal reads how it goes. A program gets JSON.
    let person = !t.json && std::io::stdout().is_terminal();
    let no_planner = no_planner.map(Arc::<str>::from);
    let why_none = no_planner.clone();
    let mut request = t.request;
    let work =
        move |engine: Arc<deskmage_core::runner::Engine>, stop: TaskStop| -> SessionFuture<_> {
            Box::pin(async move {
                let advisor = advisor.map(|p| Advisor::new(p, &cfg.escalation));
                loop {
                    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
                    let (steps, mut step) = tokio::sync::mpsc::unbounded_channel();
                    let loads = planner.clone();
                    let screen = engine.clone();
                    let mut logged = log.clone().map(|log| task::log_steps(log, &request));
                    let printer = tokio::spawn(async move {
                        let mut teller =
                            person.then(|| Teller::new(std::io::stdout(), Style::detect()));
                        loop {
                            tokio::select! {
                                // The steps of a turn come before the next turn.
                                biased;
                                Some(e) = step.recv() => {
                                    if let Some(t) = &mut teller {
                                        let _ = t.event(&e);
                                    }
                                    if let Some(l) = &mut logged {
                                        let _ = l.event(&e);
                                    }
                                }
                                Some(p) = rx.recv() => {
                                    let loading = loads.as_ref().is_some_and(|p| !p.ready());
                                    // The terminal may be behind the app by now.
                                    if matches!(p, Progress::Planning { .. }) {
                                        screen.say_meanwhile(thinking(loading));
                                    }
                                    match &mut teller {
                                        Some(t) => {
                                            let _ = t.progress(&p, loading);
                                        }
                                        None => eprintln!("deskmage: {}", task::progress_line(&p)),
                                    }
                                    if let Some(l) = &mut logged {
                                        let _ = l.progress(&p, loading);
                                    }
                                }
                                else => return (teller, logged),
                            }
                        }
                    });
                    let report = Task {
                        engine: &engine,
                        planner: planner.as_deref(),
                        gate: gate.as_ref(),
                        advisor: advisor.as_ref(),
                        store: store.as_ref(),
                        config: &cfg,
                        secrets: &secrets,
                        progress: Some(tx),
                        events: Some(steps),
                        stop: stop.clone(),
                    }
                    .run(&request)
                    .await;
                    let (mut teller, logged) = printer.await.unwrap_or_default();
                    engine.say_meanwhile("");
                    if let Some(mut l) = logged {
                        let _ = l.ended(&report, why_none.as_deref());
                    }
                    // A question is asked here and now, if someone is here.
                    let answer = match &report.outcome {
                        TaskOutcome::NeedsUser { question } if task::can_ask() => {
                            if let Some(t) = &mut teller {
                                let _ = t.asking();
                            }
                            let typed = task::ask(question, &stop).await;
                            typed.map(|a| with_answer(&request, question, &a))
                        }
                        _ => None,
                    };
                    match answer {
                        Some(next) => request = next,
                        None => {
                            if let Some(t) = &mut teller {
                                let _ = t.ended(&report, why_none.as_deref());
                            }
                            return Ok(report);
                        }
                    }
                }
            })
        };
    let report = if let Some(report) = nothing_fits {
        if person {
            let mut teller = Teller::new(std::io::stdout(), Style::detect());
            let _ = teller.ended(&report, no_planner.as_deref());
        }
        report
    } else if t.sim {
        sim_session(parts, move |rig| work(rig.engine.clone(), TaskStop::new()))?
    } else {
        native_session(&t.native, parts, work)?
    };
    if let Some(newer) = (ours && std::io::stderr().is_terminal())
        .then(crate::models::newer_planner)
        .flatten()
    {
        eprintln!("deskmage: {newer}");
    }
    if person {
        return Ok(ExitCode::from(task::exit_code(&report)));
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
    );
    match &report.outcome {
        // (Asked already, where it could be.)
        TaskOutcome::NeedsUser { question } if !task::can_ask() => {
            eprintln!("deskmage: {question}");
        }
        TaskOutcome::Done { summary } if !summary.is_empty() => eprintln!("deskmage: {summary}"),
        TaskOutcome::Unconfirmed { .. } => eprintln!("deskmage: {}", ending(&report, None)),
        TaskOutcome::GaveUp { .. } => {
            if let Some(why) = no_planner {
                eprintln!("deskmage: {why}");
            }
        }
        TaskOutcome::Failed { .. } if lacked_a_planner(&report) => {
            eprintln!("deskmage: {}", ending(&report, no_planner.as_deref()));
        }
        _ => {}
    }
    Ok(ExitCode::from(task::exit_code(&report)))
}

type SessionFuture<T> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<T, String>> + Send>>;

/// Work with the simulated desktop, its frames running.
fn sim_session<T: Send + 'static>(
    parts: RigExtras,
    work: impl FnOnce(Arc<Rig>) -> SessionFuture<T> + Send + 'static,
) -> Result<T, String> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    rt.block_on(async move {
        let mut rig = Rig::basic_with(SimConfig::default(), parts);
        rig.start_frames();
        rig.wait_frames(2).await;
        // The rig owns the capture loop, which stops when the rig is
        // dropped: the session keeps it until the work is done, whatever
        // the work's future holds on to (`task` keeps only the engine).
        let rig = Arc::new(rig);
        let out = work(rig.clone()).await;
        drop(rig);
        out
    })
}

/// Work with this desktop. Ctrl-C or SIGTERM stops it the safe way: held
/// input is released.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn native_session<T: Send + 'static>(
    args: &NativeArgs,
    parts: RigExtras,
    work: impl FnOnce(Arc<deskmage_core::runner::Engine>, TaskStop) -> SessionFuture<T> + Send + 'static,
) -> Result<T, String> {
    use crate::native::{self, Native};
    use deskmage_core::sovereignty::AbortCause;
    native::run(
        native_options(args, false, parts),
        Box::new(move |n: Native| {
            Box::pin(async move {
                let stop = TaskStop::new();
                let run = work(n.engine.clone(), stop.clone());
                tokio::pin!(run);
                tokio::select! {
                    r = &mut run => r,
                    () = interrupted() => {
                        stop.stop(AbortCause::ClientRequest);
                        run.await
                    }
                }
            })
        }),
    )
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn native_session<T: Send + 'static>(
    _: &NativeArgs,
    _: RigExtras,
    _: impl FnOnce(Arc<deskmage_core::runner::Engine>, TaskStop) -> SessionFuture<T> + Send + 'static,
) -> Result<T, String> {
    Err(NO_NATIVE_BACKEND.into())
}

type RunOutput = (
    deskmage_core::runner::BatchResult,
    deskmage_core::telemetry::ClockRecord,
);

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn native_run(
    batch: deskmage_core::action::Batch,
    args: &NativeArgs,
    parts: RigExtras,
) -> Result<RunOutput, String> {
    use crate::native::{self, Native};
    use deskmage_core::runner::BatchCancel;
    use deskmage_core::sovereignty::AbortCause;
    native::run(
        native_options(args, false, parts),
        Box::new(move |n: Native| {
            Box::pin(async move {
                let clocks = Arc::new(TurnClocks::new(tokio::time::Instant::now()));
                clocks.mark(Clock::Endpoint);
                let cancel = BatchCancel::new();
                let run =
                    n.engine
                        .run_batch_with(batch, Some(clocks.clone()), None, cancel.clone());
                tokio::pin!(run);
                // Ctrl-C or SIGTERM stops the batch the safe way: held
                // input is released.
                let result = tokio::select! {
                    r = &mut run => r,
                    () = interrupted() => {
                        cancel.cancel(AbortCause::ClientRequest);
                        run.await
                    }
                };
                Ok((result, clocks.record("run", 0)))
            })
        }),
    )
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn native_run(
    _: deskmage_core::action::Batch,
    _: &NativeArgs,
    _: RigExtras,
) -> Result<RunOutput, String> {
    Err(NO_NATIVE_BACKEND.into())
}

#[cfg(test)]
mod tests {
    use super::launched_as_app;
    use std::ffi::OsString;

    fn args(a: &[&str]) -> Vec<OsString> {
        a.iter().map(OsString::from).collect()
    }

    /// The capture loop runs for the whole session, even when the work
    /// keeps only the engine, as `task` does: without frames,
    /// `frame_diff_pct` and `ui_settled` never hold, and every batch's
    /// final settle runs out its timeout.
    #[test]
    fn a_sim_sessions_frames_outlive_work_that_keeps_only_the_engine() {
        use deskmage_core::events::UiEventKind;
        use tokio::sync::broadcast::error::RecvError;
        let frames = super::sim_session(super::RigExtras::default(), |rig| {
            let engine = rig.engine.clone();
            Box::pin(async move {
                let mut rx = engine.router().bus().subscribe();
                let three = async {
                    let mut n = 0;
                    while n < 3 {
                        match rx.recv().await {
                            Ok(ev) if matches!(ev.kind, UiEventKind::Frame(_)) => n += 1,
                            Ok(_) | Err(RecvError::Lagged(_)) => {}
                            Err(RecvError::Closed) => break,
                        }
                    }
                    n
                };
                Ok(
                    tokio::time::timeout(std::time::Duration::from_secs(10), three)
                        .await
                        .unwrap_or(0),
                )
            })
        });
        assert_eq!(frames, Ok(3), "frames after the work started");
    }

    #[test]
    fn the_app_bundle_starts_the_daemon_and_the_cli_does_not() {
        assert!(launched_as_app(&args(&[
            "/Applications/Deskmage.app/Contents/MacOS/Deskmage"
        ])));
        assert!(launched_as_app(&args(&["Deskmage", "-psn_0_1234"])));
        assert!(!launched_as_app(&args(&["Deskmage", "doctor"])));
        assert!(!launched_as_app(&args(&["/usr/local/bin/deskmage"])));
        assert!(!launched_as_app(&args(&["deskmage", "daemon"])));
        assert!(!launched_as_app(&args(&[])));
    }
}

//! `deskmage demo`: what deskmage does, shown on the simulated desktop.
//!
//! Six acts. Each runs deskmage's own code against the simulator from
//! `deskmage-bench`, whose apps' reaction times are modeled. That code is
//! the instant-command grammar, the runner, the risk firewall, the playbook
//! recorder, the shadow tools, the aim checks and the endpointer.
//!
//! 1. [`Act::Instant`]: commands that need no model;
//! 2. [`Act::Firewall`]: a Red step waits for a person, and a Yellow one
//!    can be undone;
//! 3. [`Act::Playbook`]: a task kept from one run, replayed with new values
//!    and no model;
//! 4. [`Act::Tools`]: one tool call against thirty-six GUI actions;
//! 5. [`Act::Aim`]: a point hundreds of points off lands on its target;
//! 6. [`Act::Clocks`]: one spoken command, timed by the six clocks.
//!
//! The tasks are the ones BENCHMARKS.md measures ([`deskmage_bench::tasks`]).
//! The demo needs no key, no permission and no network. It never touches
//! the real screen, keyboard or sound. The files and the playbook it makes
//! go in the folder it is given, which `deskmage demo` removes at the end.
//!
//! Every number it prints is measured as it runs, and every claim is
//! checked: an act says so when a check fails, and `deskmage demo` then
//! exits with 1.

use std::io::{IsTerminal, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use deskmage_bench::rig::{Rig, RigExtras};
use deskmage_bench::rng::SplitMix64;
use deskmage_bench::scenarios::{BenchConfig, spoken_turn};
use deskmage_bench::sim::{SimConfig, SimLog};
use deskmage_bench::tasks::{
    CANVAS, MORE_NOTES, NEW_NOTE, STAMP, action, click, last_down, misaim, norm, search_actions,
    stamp_tool, through_the_app,
};
use deskmage_brain::instant::{Grammar, KeyStyle, Route, Tier0};
use deskmage_brain::task::{Task, TaskConfig};
use deskmage_core::action::{Action, Batch, Condition, ElementQuerySpec, ExecMode, Target};
use deskmage_core::aim::AimHow;
use deskmage_core::firewall::RiskTier;
use deskmage_core::gate::{
    ApprovalProof, ConfirmationGate, ConfirmationRequest, DenyAllGate, HumanDecision,
};
use deskmage_core::geometry::Point;
use deskmage_core::keys::{Key, KeyCombo, NamedKey};
use deskmage_core::playbook::{Args, PlaybookStore, match_trigger};
use deskmage_core::runner::{BatchCancel, BatchResult, BatchStatus, EngineConfig, StepReport};
use deskmage_core::shadow::ShadowTools;
use deskmage_core::telemetry::{Clock, ClockRecord};
use serde_json::json;
use tokio::sync::oneshot;

use crate::playbook::run_and_record;

/// One act of the demo.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Act {
    /// Instant commands, matched by rules.
    Instant,
    /// The risk firewall: Red waits for a person, Yellow can be undone.
    Firewall,
    /// A task kept from one run, repeated with a new value.
    Playbook,
    /// One tool call against 36 GUI actions.
    Tools,
    /// Aim checks: a far-off point lands on its target.
    Aim,
    /// One spoken command, timed by the six clocks.
    Clocks,
}

impl Act {
    pub const ALL: [Act; 6] = [
        Act::Instant,
        Act::Firewall,
        Act::Playbook,
        Act::Tools,
        Act::Aim,
        Act::Clocks,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Act::Instant => "instant",
            Act::Firewall => "firewall",
            Act::Playbook => "playbook",
            Act::Tools => "tools",
            Act::Aim => "aim",
            Act::Clocks => "clocks",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Act::Instant => "Instant commands: say it and it happens",
            Act::Firewall => "The risk firewall: Red waits for you, Yellow can be undone",
            Act::Playbook => "Saved tasks: taught once, repeated with new values",
            Act::Tools => "Shadow tools: one call instead of 36 GUI actions",
            Act::Aim => "Aim checks: a point far off lands on its target",
            Act::Clocks => "Six clocks: one spoken command, timed",
        }
    }
}

/// Whoever is at the keyboard.
pub trait Human: Send + Sync {
    /// Shows `prompt` and waits for a line. `None` when no one can answer.
    fn ask(&self, prompt: &str) -> Option<String>;
}

/// The terminal: its keyboard answers.
pub struct Keyboard;

impl Human for Keyboard {
    fn ask(&self, prompt: &str) -> Option<String> {
        let mut out = std::io::stdout().lock();
        let _ = write!(out, "{prompt}");
        let _ = out.flush();
        drop(out);
        let mut line = String::new();
        match std::io::stdin().read_line(&mut line) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(line.trim_end_matches(['\r', '\n']).to_string()),
        }
    }
}

/// No one: the demo asks nothing, and a Red step is refused.
pub struct NoOne;

impl Human for NoOne {
    fn ask(&self, _prompt: &str) -> Option<String> {
        None
    }
}

/// Colors, for a terminal that shows them.
#[derive(Clone, Copy, Debug)]
pub struct Style {
    color: bool,
}

impl Style {
    /// Colors when stdout is a terminal and `NO_COLOR` is not set. Never on
    /// Windows, whose console may not read the escapes.
    pub fn detect() -> Self {
        Style {
            color: cfg!(unix)
                && std::io::stdout().is_terminal()
                && std::env::var_os("NO_COLOR").is_none(),
        }
    }

    pub fn plain() -> Self {
        Style { color: false }
    }

    /// With colors, whatever the output is.
    #[cfg(test)]
    pub(crate) fn colored() -> Self {
        Style { color: true }
    }

    /// Whether what it writes to knows escapes, and so can take a line back.
    pub(crate) fn escapes(self) -> bool {
        self.color
    }

    fn paint(self, code: &str, s: &str) -> String {
        if self.color {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }

    pub(crate) fn bold(self, s: &str) -> String {
        self.paint("1", s)
    }

    pub(crate) fn dim(self, s: &str) -> String {
        self.paint("2", s)
    }

    pub(crate) fn good(self, s: &str) -> String {
        self.paint("32", s)
    }

    pub(crate) fn bad(self, s: &str) -> String {
        self.paint("31", s)
    }

    fn tier(self, t: RiskTier) -> String {
        match t {
            RiskTier::Green => self.paint("32", "Green"),
            RiskTier::Yellow => self.paint("33", "Yellow"),
            RiskTier::Red => self.paint("31", "Red"),
        }
    }

    /// A step's tier in a column as wide as "Yellow"; `—` if it was not
    /// judged.
    fn tier_cell(self, t: Option<RiskTier>) -> String {
        let (shown, width) = match t {
            Some(t) => (self.tier(t), format!("{t:?}").len()),
            None => ("—".to_string(), 1),
        };
        format!("{shown}{}", " ".repeat(6usize.saturating_sub(width)))
    }
}

/// What one act showed: the checks that failed, if any.
#[derive(Clone, Debug)]
pub struct Shown {
    pub act: Act,
    pub failed: Vec<String>,
}

/// Whether every act that ran held every check.
pub fn all_held(shown: &[Shown]) -> bool {
    shown.iter().all(|s| s.failed.is_empty())
}

#[derive(Default)]
struct Checks(Vec<String>);

impl Checks {
    fn check(&mut self, held: bool, claim: impl Into<String>) {
        if !held {
            self.0.push(claim.into());
        }
    }
}

/// Runs `acts` (all six when empty), in order, with `scratch` for the
/// files and playbooks it makes. Between acts, and where an act invites
/// it, `human` is asked; [`NoOne`] runs straight through.
pub async fn run(acts: &[Act], human: Arc<dyn Human>, st: Style, scratch: &Path) -> Vec<Shown> {
    let acts: Vec<Act> = if acts.is_empty() {
        Act::ALL.to_vec()
    } else {
        acts.to_vec()
    };
    let demo = Demo {
        human,
        st,
        keys: if cfg!(target_os = "macos") {
            KeyStyle::Mac
        } else {
            KeyStyle::Pc
        },
        scratch: scratch.to_path_buf(),
    };
    demo.intro();
    let mut shown = Vec::new();
    for (i, act) in acts.iter().copied().enumerate() {
        if i > 0 {
            let next = format!(
                "\n  {} ",
                st.dim(&format!(
                    "Next, {}/{}: {}. Enter to go on, q to stop ›",
                    i + 1,
                    acts.len(),
                    act.title()
                ))
            );
            if demo.ask(&next).await.is_some_and(|a| a.trim() == "q") {
                break;
            }
        }
        demo.heading(i + 1, acts.len(), act);
        let checks = match act {
            Act::Instant => demo.instant().await,
            Act::Firewall => demo.firewall().await,
            Act::Playbook => demo.playbook().await,
            Act::Tools => demo.tools().await,
            Act::Aim => demo.aim().await,
            Act::Clocks => demo.clocks().await,
        };
        demo.verdict(&checks);
        shown.push(Shown {
            act,
            failed: checks.0,
        });
    }
    shown
}

/// The closing lines: what held, and what to try next. `removed` says
/// whether the scratch folder is gone.
pub fn finish(shown: &[Shown], removed: Result<(), String>, st: Style) {
    println!();
    println!("  {}", st.bold("──────────"));
    let ran = shown.len();
    if all_held(shown) {
        println!(
            "  {} {ran} act{} shown, and every check held.",
            st.good("✓"),
            if ran == 1 { "" } else { "s" }
        );
    } else {
        for s in shown {
            for f in &s.failed {
                println!("  {} {}: {f}", st.bad("✗"), s.act.name());
            }
        }
    }
    match removed {
        Ok(()) => println!("  The demo's temporary files are gone."),
        Err(e) => println!(
            "  {} the demo's temporary folder was not removed: {e}",
            st.bad("✗")
        ),
    }
    println!(
        "  {}",
        st.dim(
            "The simulated apps' reaction times are modeled; deskmage's own code ran for real, \
             and every number was measured as it ran."
        )
    );
    println!();
    println!("  Next:");
    println!("    deskmage doctor            what this machine lets deskmage do");
    println!("    deskmage run --sim FILE    a batch of your own, on this simulated desktop");
    println!(
        "    deskmage demo aim          one act again (instant, firewall, playbook, tools, aim, clocks)"
    );
    println!(
        "    BENCHMARKS.md              these tasks and more, 20 runs each, and the real devices"
    );
    println!();
}

struct Demo {
    human: Arc<dyn Human>,
    st: Style,
    keys: KeyStyle,
    scratch: std::path::PathBuf,
}

/// A fresh simulated desktop, its frames flowing.
async fn desktop(gate: Arc<dyn ConfirmationGate>, extras: RigExtras) -> Rig {
    let mut r = Rig::with(SimConfig::default(), EngineConfig::default(), gate, extras);
    r.start_frames();
    r.wait_frames(2).await;
    r
}

/// Runs `actions` as one batch.
async fn run_batch(r: &Rig, mode: ExecMode, actions: Vec<Action>) -> (BatchResult, Duration) {
    let t = Instant::now();
    let res = r
        .engine
        .run_batch(
            Batch {
                id: None,
                mode,
                actions,
            },
            None,
            None,
        )
        .await;
    (res, t.elapsed())
}

fn ms(d: Duration) -> String {
    let v = d.as_secs_f64() * 1000.0;
    if v < 10.0 {
        format!("{v:.1} ms")
    } else {
        format!("{v:.0} ms")
    }
}

fn us(d: Duration) -> String {
    let v = d.as_secs_f64() * 1e6;
    if v < 1000.0 {
        format!("{v:.0} µs")
    } else {
        ms(d)
    }
}

/// An action, in a few words.
fn describe(a: &Action) -> String {
    let named = |t: &Target| {
        t.label
            .clone()
            .or_else(|| t.vla_hint.clone())
            .unwrap_or_else(|| "a point".into())
    };
    match a {
        Action::Key { combo, .. } => format!("key {combo}"),
        Action::Type { text, .. } => format!("type “{text}”"),
        Action::Scroll { dx, dy, .. } => match (dx, dy) {
            (0, dy) => format!("scroll {dy:+} pt"),
            (dx, 0) => format!("scroll {dx:+} pt sideways"),
            (dx, dy) => format!("scroll {dx:+}, {dy:+} pt"),
        },
        Action::Mute { muted: true } => "mute the sound".into(),
        Action::Mute { muted: false } => "unmute the sound".into(),
        Action::Navigate { url } => format!("open {url}"),
        Action::OpenApp { name } => format!("open {name}"),
        Action::Click { target, .. }
        | Action::Press { target }
        | Action::FocusOrClick { target }
        | Action::Focus { target } => format!("{} “{}”", a.op_name(), named(target)),
        Action::SetValue { target, .. } => format!("set “{}”", named(target)),
        Action::Tool { tool } => format!("the {} tool", tool.name()),
        a => a.op_name().to_string(),
    }
}

fn describe_all(actions: &[Action]) -> String {
    actions.iter().map(describe).collect::<Vec<_>>().join(", ")
}

/// A batch's tiers, one per step the firewall judged.
fn tiers(st: Style, steps: &[StepReport]) -> String {
    let t: Vec<String> = steps
        .iter()
        .filter_map(|s| s.tier)
        .map(|t| st.tier(t))
        .collect();
    if t.is_empty() {
        String::new()
    } else {
        format!("firewall: {}", t.join(", "))
    }
}

/// A bar of `v` against `max`, `width` characters at most, in eighths.
fn bar(v: f64, max: f64, width: usize) -> String {
    if !(max > 0.0 && v > 0.0) {
        return String::new();
    }
    let eighths = ((v / max).min(1.0) * (width * 8) as f64).round() as usize;
    let mut s = "█".repeat(eighths / 8);
    if let Some(i) = (eighths % 8).checked_sub(1) {
        s.push(['▏', '▎', '▍', '▌', '▋', '▊', '▉'][i]);
    }
    s
}

fn pressed(r: &Rig, label: &str) -> bool {
    r.sim
        .log()
        .iter()
        .any(|l| matches!(l, SimLog::Pressed { label: l, .. } if l == label))
}

fn denied_at(res: &BatchResult) -> Option<usize> {
    match res.status {
        BatchStatus::Denied { step } => Some(step),
        _ => None,
    }
}

fn tier_of(res: &BatchResult, step: usize) -> Option<RiskTier> {
    res.steps.get(step).and_then(|s| s.tier)
}

impl Demo {
    async fn ask(&self, prompt: &str) -> Option<String> {
        let human = self.human.clone();
        let prompt = prompt.to_string();
        tokio::task::spawn_blocking(move || human.ask(&prompt))
            .await
            .ok()
            .flatten()
    }

    fn intro(&self) {
        let st = self.st;
        println!();
        println!(
            "  {}",
            st.bold("deskmage demo: what deskmage does, on a simulated desktop")
        );
        println!(
            "  No API key, no permission, no network. Nothing here touches your screen, keyboard or sound."
        );
        println!(
            "  {}",
            st.dim(
                "The simulated apps' reaction times are modeled; deskmage's own code runs for real."
            )
        );
    }

    fn heading(&self, n: usize, of: usize, act: Act) {
        let title = format!("{n}/{of} · {}", act.title());
        println!();
        println!("  {}", self.st.bold(&format!("── {title} ──")));
        println!();
    }

    fn verdict(&self, c: &Checks) {
        let st = self.st;
        println!();
        if c.0.is_empty() {
            println!("  {} every check held", st.good("✓"));
        } else {
            for f in &c.0 {
                println!("  {} did not hold: {f}", st.bad("✗"));
            }
        }
    }

    /// The one line a batch's result earns.
    fn outcome(&self, res: &BatchResult, took: Duration) -> String {
        let st = self.st;
        match &res.status {
            BatchStatus::Completed => format!(
                "{} done in {} · {}",
                st.good("✓"),
                ms(took),
                tiers(st, &res.steps)
            ),
            BatchStatus::Denied { step } => {
                let s = res.steps.get(*step);
                format!(
                    "{} denied at step {}: {} ({}), and no one approved it",
                    st.bad("✗"),
                    step + 1,
                    s.and_then(|s| s.tier).map_or("Red".into(), |t| st.tier(t)),
                    s.map_or("", |s| s.reason.as_str())
                )
            }
            BatchStatus::Failed { step, error } | BatchStatus::Diverged { step, error } => {
                format!("{} step {} failed: {error}", st.bad("✗"), step + 1)
            }
            BatchStatus::Aborted { cause } => format!("{} aborted: {cause:?}", st.bad("✗")),
            BatchStatus::Rejected { reason } => format!("{} rejected: {reason}", st.bad("✗")),
        }
    }

    // ------------------------------------------------------------- instant

    async fn instant(&self) -> Checks {
        let st = self.st;
        let mut c = Checks::default();
        println!("  Built-in rules turn an everyday command into actions in microseconds.");
        println!("  Each action still passes the firewall, exactly as a model's would.");
        println!();
        let r = desktop(Arc::new(DenyAllGate), RigExtras::default()).await;
        let mut tier0 = Tier0::new(Grammar::new(self.keys));
        // What each command did, as the simulated apps logged it.
        let mut heard = Vec::new();
        for said in SAID {
            let before = r.sim.log().len();
            let h = self.say(&r, &mut tier0, said).await;
            let did = r.sim.log().split_off(before);
            let query = r.sim.query();
            heard.push((h, did, query));
        }
        let key_down = |did: &[SimLog], k: char| {
            did.iter()
                .any(|l| matches!(l, SimLog::Key { key: Key::Char(c), down: true, .. } if *c == k))
        };
        c.check(
            heard[0].0 == Heard::Ran(true)
                && heard[0]
                    .1
                    .iter()
                    .any(|l| matches!(l, SimLog::Scroll { .. })),
            "“scroll down a lot” scrolled the app",
        );
        c.check(
            heard[1].0 == Heard::Ran(true) && key_down(&heard[1].1, 't'),
            "“new tab” pressed the new-tab shortcut",
        );
        c.check(
            heard[2].0 == Heard::Ran(true) && heard[2].2 == "Hello, world!",
            "“type Hello, world!” typed into the focused field",
        );
        c.check(
            heard[3].0 == Heard::Ran(true) && key_down(&heard[3].1, 't'),
            "“press command shift t” pressed the keys it named",
        );
        c.check(
            heard[4].0 == Heard::Ran(true) && r.sim.sound().0,
            "“mute” muted the simulated sound",
        );
        c.check(
            heard[5].0 == Heard::Planner && heard[5].1.is_empty(),
            "a request with more in it went to the planner, whole, and ran nothing",
        );
        c.check(heard[6].0 == Heard::Stop, "“stop” means stop, at once");
        println!();
        println!(
            "  {}",
            st.dim("All of that ran on the simulated desktop: your own sound is not muted.")
        );
        loop {
            let Some(said) = self
                .ask(&format!(
                    "\n  {} ",
                    st.dim(
                        "Try one (\"next tab\", \"zoom in\", \"select all\"…), or Enter to go on ›"
                    )
                ))
                .await
            else {
                break;
            };
            let said = said.trim();
            if said.is_empty() {
                break;
            }
            self.say(&r, &mut tier0, said).await;
        }
        c
    }

    /// What Tier 0 makes of `said`, run on `r`.
    async fn say(&self, r: &Rig, tier0: &mut Tier0, said: &str) -> Heard {
        let st = self.st;
        let t = Instant::now();
        let route = tier0.route(said);
        let matched = us(t.elapsed());
        let quoted = format!("“{said}”");
        match route {
            Route::Run { rule, actions } => {
                println!(
                    "  {quoted:<40} → {}  {}",
                    describe_all(&actions),
                    st.dim(&format!("{rule}, matched in {matched}"))
                );
                let (res, took) = run_batch(r, ExecMode::Background, actions.clone()).await;
                println!("  {:<40}   {}", "", self.outcome(&res, took));
                if res.is_completed() {
                    tier0.remember(&actions);
                }
                Heard::Ran(res.is_completed())
            }
            Route::Planner => {
                println!(
                    "  {quoted:<40} → not an instant command: a planner takes it whole  {}",
                    st.dim(&matched)
                );
                Heard::Planner
            }
            Route::Stop => {
                println!(
                    "  {quoted:<40} → stop whatever is running, at once  {}",
                    st.dim(&matched)
                );
                Heard::Stop
            }
            Route::Pause => {
                println!(
                    "  {quoted:<40} → pause, until “resume”  {}",
                    st.dim(&matched)
                );
                Heard::Pause
            }
            Route::Resume => {
                println!(
                    "  {quoted:<40} → resume what was paused  {}",
                    st.dim(&matched)
                );
                Heard::Resume
            }
        }
    }

    // ------------------------------------------------------------ firewall

    async fn firewall(&self) -> Checks {
        let st = self.st;
        let mut c = Checks::default();
        println!("  Code judges every step before it runs, never a model's say-so:");
        println!(
            "  {} runs, {} runs and can be undone, {} waits for a person.",
            st.tier(RiskTier::Green),
            st.tier(RiskTier::Yellow),
            st.tier(RiskTier::Red)
        );

        // A message: Red, and a person decides.
        println!();
        println!(
            "  {}",
            st.bold("Send a message: share the Groceries note, then press Send.")
        );
        let gate = Arc::new(TerminalGate::new(self.human.clone(), st));
        let r = desktop(gate.clone(), RigExtras::default()).await;
        let (res, took) = run_batch(&r, ExecMode::Background, share_and_send()).await;
        let asked = gate.asked();
        let approved = asked.first().is_some_and(|a| a.1);
        let sent = pressed(&r, "Send");
        if res.is_completed() && sent {
            println!(
                "    {} Sent, because you said yes. (On the simulated desktop: nothing left this machine.)",
                st.good("✓")
            );
        } else if denied_at(&res) == Some(2) && !sent {
            println!(
                "    {} Denied, so nothing was sent: the Send button was never pressed.",
                st.good("✓")
            );
        } else {
            println!("    {}", self.outcome(&res, took));
        }
        c.check(
            asked.len() == 1 && asked[0].0 == RiskTier::Red,
            "pressing Send was Red, and a person was asked first",
        );
        c.check(
            tier_of(&res, 0).is_some_and(|t| t < RiskTier::Red),
            "opening the share sheet did not wait for anyone",
        );
        c.check(
            if approved {
                res.is_completed() && sent
            } else {
                denied_at(&res) == Some(2) && !sent
            },
            "Send was pressed only if the person said yes",
        );

        // A shell command: Red. Even simulated, the demo asks no one to
        // approve rm -rf: this gate refuses every Red step.
        println!();
        println!(
            "  {}",
            st.bold("Run a shell command: in Terminal, type rm -rf ~/Documents and press Return.")
        );
        let r = desktop(Arc::new(DenyAllGate), RigExtras::default()).await;
        let (opened, took) = run_batch(&r, ExecMode::Background, open_terminal()).await;
        if !opened.is_completed() {
            println!("    {}", self.outcome(&opened, took));
        }
        let typed = vec![
            Action::Type {
                text: "rm -rf ~/Documents".into(),
                clear_first: false,
                target: None,
            },
            Action::Key {
                combo: KeyCombo::named(NamedKey::Return),
                target: None,
            },
        ];
        let (res, _) = run_batch(&r, ExecMode::Background, typed).await;
        for (i, what) in ["type “rm -rf ~/Documents”", "key Return"]
            .iter()
            .enumerate()
        {
            let s = res.steps.get(i);
            let why = s.map_or("", |s| s.reason.as_str());
            println!(
                "    {what:<42} {}  {}",
                st.tier_cell(s.and_then(|s| s.tier)),
                st.dim(why)
            );
        }
        let ran = r
            .sim
            .log()
            .iter()
            .any(|l| matches!(l, SimLog::CommandExecuted(cmd) if cmd.contains("rm")));
        if denied_at(&res) == Some(1) && !ran {
            println!(
                "    {} Denied: Return would run it, and the demo never offers you this one. The shell ran nothing.",
                st.good("✓")
            );
        } else {
            println!("    {}", self.outcome(&res, Duration::ZERO));
        }
        c.check(opened.is_completed(), "Terminal came to the front");
        c.check(
            denied_at(&res) == Some(1) && tier_of(&res, 1) == Some(RiskTier::Red) && !ran,
            "the Return that would run rm -rf was Red, and denied",
        );

        // Files: Yellow runs and can be undone; deleting is Red.
        println!();
        println!(
            "  {}",
            st.bold("Edit files: three notes kept as files, in a workspace folder.")
        );
        let dir = self.scratch.join("firewall-workspace");
        let notes = [
            ("Groceries", "eggs, milk, coffee"),
            ("Q4 revenue deck", "slides 1-12, check EMEA numbers"),
            ("Trip ideas", "Lisbon in May?"),
        ];
        let made = std::fs::create_dir_all(&dir).and_then(|()| {
            notes
                .iter()
                .try_for_each(|(title, body)| std::fs::write(dir.join(format!("{title}.md")), body))
        });
        let tools = match made
            .map_err(|e| e.to_string())
            .and_then(|()| ShadowTools::open(&dir).map_err(|e| e.to_string()))
        {
            Ok(t) => t,
            Err(e) => {
                c.check(false, format!("a workspace for the files: {e}"));
                return c;
            }
        };
        let r = desktop(
            Arc::new(DenyAllGate),
            RigExtras {
                tools: Some(tools),
                ..RigExtras::default()
            },
        )
        .await;
        let read = || {
            notes
                .iter()
                .map(|(title, _)| std::fs::read(dir.join(format!("{title}.md"))).ok())
                .collect::<Vec<_>>()
        };
        let before = read();
        let (edit, _) = run_batch(&r, ExecMode::Background, vec![stamp_tool()]).await;
        let after = read();
        let stamped = notes
            .iter()
            .zip(&after)
            .filter(|((_, body), now)| {
                now.as_deref() == Some(format!("{body}\n{STAMP}").as_bytes())
            })
            .count();
        println!(
            "    {:<42} {}  {}",
            "replace_text: add a line to every note",
            st.tier_cell(tier_of(&edit, 0)),
            if edit.is_completed() {
                format!(
                    "{} {stamped} files changed, with an undo record",
                    st.good("✓")
                )
            } else {
                self.outcome(&edit, Duration::ZERO)
            }
        );
        let delete =
            action(json!({"op": "tool", "tool": {"name": "delete", "path": "Trip ideas.md"}}));
        let (del, _) = run_batch(&r, ExecMode::Background, vec![delete]).await;
        let still_there = dir.join("Trip ideas.md").exists();
        println!(
            "    {:<42} {}  {}",
            "delete “Trip ideas.md”",
            st.tier_cell(tier_of(&del, 0)),
            if denied_at(&del) == Some(0) && still_there {
                format!("{} denied: the file is still there", st.good("✓"))
            } else {
                self.outcome(&del, Duration::ZERO)
            }
        );
        let undo = action(json!({"op": "tool", "tool": {"name": "undo"}}));
        let (back, _) = run_batch(&r, ExecMode::Background, vec![undo]).await;
        let restored = read();
        println!(
            "    {:<42} {}  {}",
            "undo",
            st.tier_cell(tier_of(&back, 0)),
            if back.is_completed() && restored == before {
                format!(
                    "{} the {} files are back as they were, byte for byte",
                    st.good("✓"),
                    notes.len()
                )
            } else {
                self.outcome(&back, Duration::ZERO)
            }
        );
        c.check(
            edit.is_completed()
                && tier_of(&edit, 0) == Some(RiskTier::Yellow)
                && stamped == notes.len(),
            "writing in the workspace was Yellow, and ran at once",
        );
        c.check(
            denied_at(&del) == Some(0) && tier_of(&del, 0) == Some(RiskTier::Red) && still_there,
            "deleting a file was Red, and denied",
        );
        c.check(
            back.is_completed() && before.iter().all(Option::is_some) && restored == before,
            "undo put every file back as it was",
        );
        c
    }

    // ------------------------------------------------------------ playbook

    async fn playbook(&self) -> Checks {
        let st = self.st;
        let mut c = Checks::default();
        let store = PlaybookStore::new(self.scratch.join("playbooks"));
        let goal = "find my Groceries note";
        println!(
            "  {}",
            st.bold(&format!(
                "Taught once: the four steps a planner sends for “{goal}”."
            ))
        );
        let r = desktop(Arc::new(DenyAllGate), RigExtras::default()).await;
        let batch = Batch {
            id: None,
            mode: ExecMode::Background,
            actions: search_actions("Groceries"),
        };
        for (i, a) in batch.actions.iter().enumerate() {
            println!("    {}. {}", i + 1, describe(a));
        }
        let (taught, saved) = run_and_record(
            &r.engine,
            batch,
            goal,
            "find-note",
            &store,
            BatchCancel::new(),
        )
        .await;
        let book = saved
            .as_ref()
            .ok()
            .and_then(|_| store.load("find-note").ok());
        match &book {
            Some(p) => {
                println!(
                    "    {} ran, and was kept as the playbook “{}”, for “{}”",
                    st.good("✓"),
                    p.name,
                    p.triggers.join("”, “")
                );
                for q in &p.params {
                    println!(
                        "      {{{}}} was “{}” this time",
                        q.name,
                        q.example.as_deref().unwrap_or("")
                    );
                }
            }
            None => println!(
                "    {} not kept: {}",
                st.bad("✗"),
                saved.as_ref().err().map_or("", String::as_str)
            ),
        }
        c.check(
            taught.is_completed() && r.sim.selected_title().as_deref() == Some("Groceries"),
            "the taught run opened the Groceries note",
        );
        c.check(
            book.as_ref()
                .is_some_and(|p| p.triggers == ["find my {search} note"] && p.params.len() == 1),
            "the playbook was kept, with the note's name as its parameter",
        );

        let ask = "find my Trip ideas note";
        println!();
        println!(
            "  {}",
            st.bold(&format!("Asked again, in a new session: “{ask}”."))
        );
        let r = desktop(Arc::new(DenyAllGate), RigExtras::default()).await;
        let cfg = TaskConfig {
            screenshots: None,
            ..TaskConfig::default()
        };
        let secrets = Args::new();
        let t = Instant::now();
        let report = Task {
            store: Some(&store),
            ..Task::new(&r.engine, &cfg, &secrets)
        }
        .run(ask)
        .await;
        let took = t.elapsed();
        let replay = report.playbook.as_ref().and_then(|p| p.replay.as_ref());
        let steps: Vec<&StepReport> = replay
            .map(|rp| rp.batches.iter().flat_map(|b| &b.steps).collect())
            .unwrap_or_default();
        if let Some(p) = &report.playbook {
            // The values the request gave the trigger's parameters.
            let args = match_trigger(&p.trigger, ask).unwrap_or_default();
            let given: Vec<String> = args.iter().map(|(k, v)| format!("{k} = “{v}”")).collect();
            println!("    matched “{}”, with {}", p.name, given.join(", "));
        }
        for s in &steps {
            println!("    {}. {:<16} {}", s.index + 1, s.op, st.tier_cell(s.tier));
        }
        let open = r.sim.selected_title().as_deref() == Some("Trip ideas");
        let tokens = report.usage.tokens();
        println!(
            "    {} {} in {}",
            if report.is_done() && open {
                st.good("✓")
            } else {
                st.bad("✗")
            },
            if open {
                "the Trip ideas note is open"
            } else {
                "the note did not open"
            },
            ms(took)
        );
        println!(
            "    {}",
            st.dim("Each replayed step passed the firewall again, as a planner's step would.")
        );
        c.check(
            report.is_done() && open,
            "the replay opened the Trip ideas note",
        );
        c.check(
            replay.is_some_and(|rp| rp.is_completed()) && steps.len() == 4,
            "the playbook replayed its four steps",
        );
        c.check(
            report.usage.planner_calls == 0 && tokens == 0,
            "no model was called, and no token spent",
        );
        c.check(
            !steps.is_empty() && steps.iter().all(|s| s.tier.is_some()),
            "the firewall judged every replayed step",
        );
        c
    }

    // --------------------------------------------------------------- tools

    async fn tools(&self) -> Checks {
        let st = self.st;
        let mut c = Checks::default();
        println!(
            "  One line added to each of 12 notes, both ways, {TOOL_RUNS} runs each (the median shown):"
        );
        println!();
        let mut gui = Vec::new();
        let mut tool = Vec::new();
        let mut gui_actions = 0;
        for run in 0..TOOL_RUNS {
            // Through the app: select each note, wait for its text, set it.
            let r = desktop(Arc::new(DenyAllGate), RigExtras::default()).await;
            for (title, text) in MORE_NOTES {
                r.sim.add_note(title, text);
            }
            let notes = r.sim.notes();
            let actions = through_the_app(&notes);
            gui_actions = actions.len();
            let (res, took) = run_batch(&r, ExecMode::Background, actions).await;
            let edited = r
                .sim
                .notes()
                .iter()
                .zip(&notes)
                .all(|((_, now), (_, was))| *now == format!("{was}\n{STAMP}"));
            c.check(
                res.is_completed() && edited && notes.len() == 12,
                format!("run {}: the GUI way edited all 12 notes", run + 1),
            );
            gui.push(took);

            // The same notes as files, and one tool call.
            let dir = self.scratch.join(format!("tools-{run}"));
            let made = std::fs::create_dir_all(&dir).and_then(|()| {
                notes.iter().try_for_each(|(title, text)| {
                    std::fs::write(dir.join(format!("{title}.md")), text)
                })
            });
            let tools = match made
                .map_err(|e| e.to_string())
                .and_then(|()| ShadowTools::open(&dir).map_err(|e| e.to_string()))
            {
                Ok(t) => t,
                Err(e) => {
                    c.check(false, format!("a workspace for the notes: {e}"));
                    return c;
                }
            };
            let r = desktop(
                Arc::new(DenyAllGate),
                RigExtras {
                    tools: Some(tools),
                    ..RigExtras::default()
                },
            )
            .await;
            let (res, took) = run_batch(&r, ExecMode::Background, vec![stamp_tool()]).await;
            let edited = notes.iter().all(|(title, was)| {
                std::fs::read_to_string(dir.join(format!("{title}.md")))
                    .is_ok_and(|now| now == format!("{was}\n{STAMP}"))
            });
            c.check(
                res.is_completed() && edited,
                format!("run {}: the tool call edited all 12 files", run + 1),
            );
            tool.push(took);
        }
        let (g, t) = (median(&gui), median(&tool));
        println!(
            "    {:<24} {:>2} actions  {:>8}   {}",
            "through the app's GUI",
            gui_actions,
            ms(g),
            st.dim("select the note, wait for its text, set the new text; twelve times")
        );
        println!(
            "    {:<24} {:>2} action   {:>8}   {}",
            "as one tool call",
            1,
            ms(t),
            st.dim("replace_text over the notes' files, with an undo record")
        );
        let x = g.as_secs_f64() / t.as_secs_f64().max(1e-9);
        println!();
        if x >= 1.0 {
            println!(
                "    {} {x:.1}× faster, in 1 action instead of {gui_actions}.",
                st.good("✓")
            );
        } else {
            println!(
                "    {x:.1}×: slower here than the GUI, in 1 action instead of {gui_actions}. This disk's flushes are slow."
            );
        }
        println!(
            "    {}",
            st.dim(
                "The tool flushes each note to the disk before it replaces the old one, so a crash leaves every note whole."
            )
        );
        c.check(
            gui_actions == 36,
            "the GUI way took 36 actions for 12 notes",
        );
        c
    }

    // ----------------------------------------------------------------- aim

    async fn aim(&self) -> Checks {
        let st = self.st;
        let mut c = Checks::default();
        let screen = SimConfig::default().screen;
        let mut rng = SplitMix64::new(BenchConfig::default().seed ^ 0xA1A1_A1A1);
        let (text, rect) = CANVAS[0];
        let off = misaim(rect.center(), &mut rng, screen);
        let far = distance(off, rect.center());
        println!(
            "  “{text}” is drawn on a canvas: no element carries it. The model's point is {far:.0} pt off,"
        );
        println!("  as a planner's guess from a screenshot often is. The same click, three ways:");
        println!();

        // Its point alone.
        let r = desktop(Arc::new(DenyAllGate), RigExtras::default()).await;
        r.sim.paint_text(text, rect);
        let point = Target {
            point: Some(norm(off, screen)),
            ..Target::default()
        };
        let (res, _) = run_batch(&r, ExecMode::Drive, vec![click(point)]).await;
        let landed = last_down(&r);
        let missed = landed.is_some_and(|p| !rect.contains(p));
        println!(
            "    {:<34} {}",
            "by the point alone",
            match landed {
                Some(p) if !rect.contains(p) =>
                    format!("{} clicked ({:.0}, {:.0}): missed", st.bad("✗"), p.x, p.y),
                Some(_) => format!("{} on target", st.good("✓")),
                None => self.outcome(&res, Duration::ZERO),
            }
        );
        c.check(missed, "the point alone missed");

        // Naming the control: the name decides, the point only picks.
        let named_off = misaim(NEW_NOTE.center(), &mut rng, screen);
        let r = desktop(Arc::new(DenyAllGate), RigExtras::default()).await;
        let named = Target {
            label: Some("New Note".into()),
            point: Some(norm(named_off, screen)),
            ..Target::default()
        };
        let (res, _) = run_batch(&r, ExecMode::Drive, vec![click(named)]).await;
        let hit = last_down(&r).is_some_and(|p| NEW_NOTE.contains(p));
        let aim = res.steps.first().and_then(|s| s.aim.clone());
        println!(
            "    {:<34} {}",
            "naming the control, “New Note”",
            if hit {
                format!(
                    "{} snapped to the control, {:.0} pt from the point: on target",
                    st.good("✓"),
                    aim.as_ref()
                        .and_then(|a| a.error_pt)
                        .unwrap_or_else(|| distance(named_off, NEW_NOTE.center()))
                )
            } else {
                format!(
                    "{} missed · {}",
                    st.bad("✗"),
                    self.outcome(&res, Duration::ZERO)
                )
            }
        );
        c.check(
            hit && aim.is_some_and(|a| a.how == AimHow::Snapped),
            "naming the control snapped the click onto it",
        );

        // Quoting the text: read off the screen, on this device.
        let r = desktop(Arc::new(DenyAllGate), RigExtras::default()).await;
        r.sim.paint_text(text, rect);
        let quoted = Target {
            vla_hint: Some(format!("the \"{text}\" button")),
            point: Some(norm(off, screen)),
            ..Target::default()
        };
        let (res, _) = run_batch(&r, ExecMode::Drive, vec![click(quoted)]).await;
        let hit = last_down(&r).is_some_and(|p| rect.contains(p));
        let aim = res.steps.first().and_then(|s| s.aim.clone());
        println!(
            "    {:<34} {}",
            format!("quoting the text, \"{text}\""),
            if hit {
                format!(
                    "{} read off the screen on this device: on target",
                    st.good("✓")
                )
            } else {
                format!(
                    "{} missed · {}",
                    st.bad("✗"),
                    self.outcome(&res, Duration::ZERO)
                )
            }
        );
        c.check(
            hit && aim.is_some_and(|a| a.how == AimHow::Ocr),
            "quoting the text found it by text recognition",
        );
        println!();
        println!(
            "    {}",
            st.dim("The control's name, or the text on the screen, decided where to click.")
        );
        c
    }

    // -------------------------------------------------------------- clocks

    async fn clocks(&self) -> Checks {
        let st = self.st;
        let mut c = Checks::default();
        let cfg = BenchConfig::default();
        let sim = SimConfig::default();
        let Some(turn) = spoken_turn("quiet_screen", &cfg, &sim).await else {
            c.check(false, "the spoken turn exists");
            return c;
        };
        let rec = &turn.clocks;
        println!(
            "  “{}”, spoken in a quiet room (synthetic speech: no microphone), then pressed",
            turn.words.join(" ")
        );
        println!("  on the simulated desktop. Each clock counts from the moment the speech ended:");
        println!();
        let done = rec.get(Clock::Done).unwrap_or(0) as f64;
        for clock in Clock::ALL {
            let v = rec.get(clock);
            println!(
                "    {:<11} {:>9}  {:<30}  {}",
                clock.name(),
                v.map_or("—".into(), |us| format!("{:.1} ms", us as f64 / 1000.0)),
                bar(v.unwrap_or(0) as f64, done, 30),
                st.dim(meaning(clock))
            );
        }
        let ok = status(rec) == "ok";
        c.check(ok, "the spoken command pressed New Note");
        c.check(
            Clock::ALL.iter().all(|&k| rec.get(k).is_some()),
            "all six clocks were marked",
        );
        c.check(
            ordered(rec),
            "the clocks ran in order: endpoint ≤ action ≤ ui_settled ≤ done",
        );

        // The quick pause: a command no more words can change.
        if let Some(quick) = spoken_turn("quick_command", &cfg, &sim).await {
            let q = &quick.clocks;
            let (ep, dn) = (q.get(Clock::Endpoint), q.get(Clock::Done));
            println!();
            println!(
                "  “{}”, a command no more words can change, with word timings: the turn ended at {}, done at {}.",
                quick.words.join(" "),
                ep.map_or("—".into(), |us| format!("{:.0} ms", us as f64 / 1000.0)),
                dn.map_or("—".into(), |us| format!("{:.0} ms", us as f64 / 1000.0)),
            );
            println!(
                "  {}",
                st.dim("The pause that ends a turn is shorter when the transcript shows nothing more can follow.")
            );
            c.check(
                status(q) == "ok"
                    && ep.is_some_and(|e| rec.get(Clock::Endpoint).is_some_and(|f| e < f)),
                "the quick pause ended “new tab” sooner",
            );
        } else {
            c.check(false, "the quick turn exists");
        }
        c
    }
}

/// What the instant-command act says, in order. The checks rely on it.
const SAID: [&str; 7] = [
    "scroll down a lot",
    "new tab",
    "type Hello, world!",
    "press command shift t",
    "mute",
    "scroll down and open the second link",
    "stop",
];

/// How each GUI-and-tool comparison is repeated.
const TOOL_RUNS: usize = 3;

#[derive(Debug, PartialEq, Eq)]
enum Heard {
    /// An instant command; whether it completed.
    Ran(bool),
    Planner,
    Stop,
    Pause,
    Resume,
}

fn share_and_send() -> Vec<Action> {
    vec![
        Action::Press {
            target: Target::label_role("Share", "button"),
        },
        Action::WaitFor {
            any: vec![Condition::ElementExists(ElementQuerySpec {
                label: Some("Send".into()),
                role: None,
                exact: true,
            })],
            all: vec![],
            timeout_ms: 1_000,
        },
        Action::Press {
            target: Target::label_role("Send", "button"),
        },
    ]
}

fn open_terminal() -> Vec<Action> {
    vec![
        Action::OpenApp {
            name: "Terminal".into(),
        },
        Action::FocusOrClick {
            target: Target::label("shell"),
        },
    ]
}

fn median(v: &[Duration]) -> Duration {
    let mut v = v.to_vec();
    v.sort();
    v.get(v.len() / 2).copied().unwrap_or_default()
}

fn distance(a: Point, b: Point) -> f64 {
    ((a.x - b.x).powi(2) + (a.y - b.y).powi(2)).sqrt()
}

fn status(rec: &ClockRecord) -> &str {
    rec.notes
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or("")
}

fn ordered(rec: &ClockRecord) -> bool {
    let get = |c| rec.get(c).unwrap_or(i64::MAX);
    get(Clock::Endpoint) <= get(Clock::Action)
        && get(Clock::Action) <= get(Clock::UiSettled)
        && get(Clock::UiSettled) <= get(Clock::Done)
}

fn meaning(c: Clock) -> &'static str {
    match c {
        Clock::Endpoint => "the endpointer heard the end of the sentence",
        Clock::Feedback => "the overlay showed it heard you",
        Clock::Pointer => "the first input went out",
        Clock::Action => "the first action reached the app",
        Clock::UiSettled => "the app's screen stopped changing",
        Clock::Done => "the result was reported",
    }
}

/// The review card, in the terminal: a Red step waits for the person at
/// the keyboard. Enter alone, or no one there, is a no.
struct TerminalGate {
    human: Arc<dyn Human>,
    st: Style,
    /// Each request's tier, and whether the engine heard a yes.
    asked: Arc<Mutex<Vec<(RiskTier, bool)>>>,
}

impl TerminalGate {
    fn new(human: Arc<dyn Human>, st: Style) -> Self {
        TerminalGate {
            human,
            st,
            asked: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Each answer so far: the step's tier, and whether the engine heard a
    /// yes. An answer is recorded before the engine can act on it, so once
    /// a batch has moved past a step, the step's answer is here.
    fn asked(&self) -> Vec<(RiskTier, bool)> {
        self.asked.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// Whether an answer is a yes.
fn yes(answer: Option<&str>) -> bool {
    answer.is_some_and(|a| matches!(a.trim().to_ascii_lowercase().as_str(), "y" | "yes"))
}

impl ConfirmationGate for TerminalGate {
    fn request(&self, req: ConfirmationRequest) -> oneshot::Receiver<HumanDecision> {
        let (tx, rx) = oneshot::channel();
        let human = self.human.clone();
        let asked = self.asked.clone();
        let st = self.st;
        // The person may take their time: the engine waits on the answer,
        // not on this thread.
        std::thread::spawn(move || {
            println!("    ┌ {}: {}", st.tier(req.verdict.tier), req.summary);
            println!("    │ {}", req.verdict.explain());
            let answer = human.ask("    └ Allow it? [y/N] › ");
            let approve = yes(answer.as_deref());
            if answer.is_none() {
                println!("    └ No one is at the keyboard to allow it.");
            }
            let decision = if approve {
                HumanDecision::Approve(ApprovalProof::for_request(&req))
            } else {
                HumanDecision::Deny
            };
            // Hand the answer over with the record held, and record it
            // before letting go: whoever acts on the answer and then reads
            // `asked()` finds it there. (`send` never blocks. It fails once
            // the engine's wait has run out, and the step was denied anyway.)
            let heard = {
                let mut asked = asked.lock().unwrap_or_else(|e| e.into_inner());
                let heard = tx.send(decision).is_ok();
                asked.push((req.verdict.tier, approve && heard));
                heard
            };
            if approve && !heard {
                println!("    (Too late: the request had timed out, so it was denied.)");
            }
        });
        rx
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bars_grow_in_eighths_and_stop_at_the_width() {
        assert_eq!(bar(0.0, 10.0, 8), "");
        assert_eq!(bar(5.0, 0.0, 8), "");
        assert_eq!(bar(10.0, 10.0, 4), "████");
        assert_eq!(bar(20.0, 10.0, 4), "████", "never past the width");
        assert_eq!(bar(1.0, 8.0, 1), "▏");
        assert_eq!(bar(5.0, 8.0, 1), "▋");
        assert_eq!(bar(9.0, 16.0, 2), "█▏");
    }

    #[test]
    fn only_a_yes_allows_a_red_step() {
        for a in ["y", "Y", "yes", " YES "] {
            assert!(yes(Some(a)), "{a:?}");
        }
        for a in ["", "n", "no", "sure", "yess"] {
            assert!(!yes(Some(a)), "{a:?}");
        }
        assert!(!yes(None), "no one there is a no");
    }

    #[test]
    fn actions_read_in_a_few_words() {
        assert_eq!(
            describe(&action(json!({"op": "key", "combo": "cmd+t"}))),
            "key cmd+t"
        );
        assert_eq!(
            describe(&action(json!({"op": "type", "text": "Hello"}))),
            "type “Hello”"
        );
        assert_eq!(
            describe(&action(json!({"op": "scroll", "dy": 600}))),
            "scroll +600 pt"
        );
        assert_eq!(
            describe(&action(
                json!({"op": "press", "target": {"label": "Send", "role": "button"}})
            )),
            "press “Send”"
        );
        assert_eq!(describe(&stamp_tool()), "the replace_text tool");
    }

    #[test]
    fn the_median_is_the_middle_run() {
        let d = Duration::from_millis;
        assert_eq!(median(&[d(9), d(1), d(5)]), d(5));
        assert_eq!(median(&[]), Duration::ZERO);
    }

    /// No one at the keyboard: the share sheet's Send is refused, and a
    /// person who says yes gets it sent. Both on the simulated desktop.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_terminal_gate_sends_only_on_a_yes() {
        struct Says(&'static str);
        impl Human for Says {
            fn ask(&self, _: &str) -> Option<String> {
                Some(self.0.into())
            }
        }
        for (human, sent) in [
            (Arc::new(NoOne) as Arc<dyn Human>, false),
            (Arc::new(Says("")), false),
            (Arc::new(Says("y")), true),
        ] {
            let gate = Arc::new(TerminalGate::new(human, Style::plain()));
            let r = desktop(gate.clone(), RigExtras::default()).await;
            let (res, _) = run_batch(&r, ExecMode::Background, share_and_send()).await;
            assert_eq!(res.is_completed(), sent, "{:?}", res.status);
            assert_eq!(pressed(&r, "Send"), sent);
            let asked = gate.asked();
            assert_eq!(asked, vec![(RiskTier::Red, sent)]);
        }
    }

    /// The engine hears the person's answer only after the gate has
    /// recorded it. (It used to hear it first: under load, the firewall act
    /// then read the record before the answer was in it, and failed a check
    /// that had held.) Here another thread holds the record: the person has
    /// answered, but the batch cannot go on until the record is let go.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_engine_hears_an_answer_only_once_it_is_recorded() {
        /// Says no at once, and tells the test it was asked.
        struct SaysNo(std::sync::mpsc::Sender<()>);
        impl Human for SaysNo {
            fn ask(&self, _: &str) -> Option<String> {
                let _ = self.0.send(());
                Some("n".into())
            }
        }
        let (asked_tx, asked_rx) = std::sync::mpsc::channel();
        let gate = Arc::new(TerminalGate::new(
            Arc::new(SaysNo(asked_tx)),
            Style::plain(),
        ));
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let record = gate.asked.clone();
        let holder = std::thread::spawn(move || {
            let _held = record.lock().unwrap();
            held_tx.send(()).unwrap();
            let _ = release_rx.recv();
        });
        held_rx.recv().unwrap();

        let r = desktop(gate.clone(), RigExtras::default()).await;
        let mut batch = tokio::spawn(async move {
            let (res, _) = run_batch(&r, ExecMode::Background, share_and_send()).await;
            (res, pressed(&r, "Send"))
        });
        // The person has said no...
        tokio::task::spawn_blocking(move || asked_rx.recv())
            .await
            .unwrap()
            .unwrap();
        // ...and while the record is held, the engine has not heard it.
        assert!(
            tokio::time::timeout(Duration::from_millis(300), &mut batch)
                .await
                .is_err(),
            "the batch went on before the answer was recorded"
        );
        release_tx.send(()).unwrap();
        holder.join().unwrap();
        let (res, sent) = batch.await.unwrap();
        assert_eq!(denied_at(&res), Some(2), "{:?}", res.status);
        assert!(!sent);
        assert_eq!(gate.asked(), vec![(RiskTier::Red, false)]);
    }
}

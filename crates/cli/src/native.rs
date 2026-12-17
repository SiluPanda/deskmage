//! The engine on this Mac.
//!
//! Real accessibility, input, overlay and (unless turned off) screen
//! capture, with the kill switch armed before any work starts. AppKit runs
//! on the process's main thread, as it must, and the engine on a tokio
//! runtime beside it. The overlay shell is wired up as follows:
//! * the menu-bar item's Stop Now panics the engine, as Esc×2 does;
//! * after a stop, a panic or a yield to the user's mouse, the item
//!   offers Resume, which re-arms;
//! * the ⌃⌥Space command bar runs Tier 0 commands.
//!
//! A browser joins only if the user opts in (`--cdp`): opendive attaches
//! to its remote-debugging endpoint, never to a profile on its own.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use opendive_brain::instant::{Grammar, KeyStyle, Route, Tier0};
use opendive_brain::task::{Task, TaskConfig, TaskOutcome};
use opendive_cdp::browser::Browser;
use opendive_cdp::discovery;
use opendive_cdp::tabs::BrowserTabs;
use opendive_core::action::{Batch, ExecMode};
use opendive_core::decide::DecisionGate;
use opendive_core::firewall::Firewall;
use opendive_core::gate::OverlayGate;
use opendive_core::ground::Grounder;
use opendive_core::platform::{
    CaptureConfig, OverlayCommand, PillMode, PlatformAccessibility, PlatformCapture,
    PlatformOverlay, StreamHandle,
};
use opendive_core::playbook::PlaybookStore;
use opendive_core::runner::{Engine, EngineConfig, EngineParts};
use opendive_core::shadow::ShadowTools;
use opendive_core::snapshot::{AppContext, ElementSource};
use opendive_core::sovereignty::{AbortCause, SovereigntySignal};
use opendive_platform_macos::ax::MacAccessibility;
use opendive_platform_macos::capture::MacCapture;
use opendive_platform_macos::input::MacInput;
use opendive_platform_macos::overlay::{
    self, MacOverlay, OverlayEvent, OverlayFeatures, run_main_loop,
};
use opendive_platform_macos::system::{self, Permissions};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// Which browser to attach to over DevTools.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrowserChoice {
    /// The first of the usual Chromium browsers found with remote
    /// debugging on.
    Auto,
    /// The browser running on this user-data directory.
    Profile(PathBuf),
}

#[derive(Clone)]
pub struct NativeOptions {
    /// Frames for frame-diff waits and `ui_settled` (Screen Recording).
    pub capture: bool,
    pub browser: Option<BrowserChoice>,
    /// Observe and act only in this process (tests; "work in this app").
    /// Capture, if on, still covers the display.
    pub scope_pid: Option<i32>,
    /// The menu-bar item and the ⌃⌥Space command bar.
    pub shell: bool,
    /// Started as OpenDive.app: ask macOS for missing permissions (it shows
    /// its prompts and lists the app in System Settings) before failing.
    pub ask: bool,
    /// The workspace folder's shadow tools (`tool` steps).
    pub tools: Option<Arc<ShadowTools>>,
    /// The grounding model for described targets (`vla_hint`).
    pub grounder: Option<Arc<dyn Grounder>>,
    /// The decision gate: a semantic risk check on Yellow steps.
    pub decisions: Option<DecisionGate>,
}

impl std::fmt::Debug for NativeOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeOptions")
            .field("capture", &self.capture)
            .field("browser", &self.browser)
            .field("scope_pid", &self.scope_pid)
            .field("shell", &self.shell)
            .field("ask", &self.ask)
            .field("tools", &self.tools)
            .field("grounder", &self.grounder.as_ref().map(|g| g.model()))
            .field("decisions", &self.decisions.as_ref().map(|d| d.model()))
            .finish()
    }
}

impl Default for NativeOptions {
    fn default() -> Self {
        Self {
            capture: true,
            browser: None,
            scope_pid: None,
            shell: true,
            ask: false,
            tools: None,
            grounder: None,
            decisions: None,
        }
    }
}

/// What the work is given.
pub struct Native {
    pub engine: Arc<Engine>,
    pub overlay: Arc<MacOverlay>,
    /// Cancelled when the user chooses Quit in the menu.
    pub quit: CancellationToken,
    /// The browser attached over DevTools, if any.
    pub browser: Option<AppContext>,
    /// What a single Esc silences: work that speaks puts its hush here.
    pub hush: HushSlot,
}

type HushFn = Box<dyn Fn() + Send>;

/// What a single Esc silences. It is called on the event tap's thread the
/// moment the Esc is seen, before any task hears of it, so it must be
/// quick and must not block (a voice session's flush is an atomic store).
#[derive(Clone, Default)]
pub struct HushSlot(Arc<Mutex<Option<HushFn>>>);

impl HushSlot {
    pub fn set(&self, hush: impl Fn() + Send + 'static) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(hush));
    }

    pub fn clear(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    pub fn hush(&self) {
        if let Some(f) = self.0.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            f();
        }
    }
}

pub type WorkFuture<T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send>>;
pub type Work<T> = Box<dyn FnOnce(Native) -> WorkFuture<T> + Send>;

/// Permissions this configuration cannot run without, with where to grant
/// each.
pub fn missing_permissions(
    p: &Permissions,
    opts: &NativeOptions,
) -> Vec<(&'static str, &'static str)> {
    p.missing()
        .into_iter()
        .filter(|(name, _)| *name != "Screen Recording" || opts.capture)
        .collect()
}

/// Run `work` against the native engine. AppKit takes this thread (which
/// must be the main thread) until the work finishes or the user quits.
pub fn run<T: Send + 'static>(opts: NativeOptions, work: Work<T>) -> Result<T, String> {
    let granted = Permissions::current();
    let missing = missing_permissions(&granted, &opts);
    if !missing.is_empty() && opts.ask {
        Permissions::request(&Permissions {
            accessibility: !granted.accessibility,
            screen_recording: opts.capture && !granted.screen_recording,
            input_monitoring: !granted.input_monitoring,
            post_events: !granted.post_events,
        });
        let list: Vec<&str> = missing.iter().map(|(_, pane)| *pane).collect();
        return Err(format!(
            "OpenDive needs your permission. In System Settings, turn on OpenDive under:\n\n{}\n\n\
             Then open OpenDive again. (Input Monitoring arms the Esc Esc kill switch; \
             OpenDive does not run without it.)",
            list.join("\n")
        ));
    }
    if !missing.is_empty() {
        let list: Vec<String> = missing
            .iter()
            .map(|(name, pane)| format!("  {name}: System Settings › {pane}"))
            .collect();
        return Err(format!(
            "missing permissions (granted to the app that runs opendive, e.g. your terminal):\n{}\n\
             The kill switch needs Input Monitoring; opendive does not run without it.{}",
            list.join("\n"),
            if opts.capture {
                " Pass --no-capture to run without Screen Recording."
            } else {
                ""
            }
        ));
    }
    let overlay = MacOverlay::shared();
    let (tx, events) = mpsc::unbounded_channel();
    overlay.subscribe(move |e| {
        let _ = tx.send(e.clone());
    });
    let features = OverlayFeatures {
        status_item: opts.shell,
        hotkey: opts.shell,
        regular_app: false,
    };
    let worker = std::thread::Builder::new()
        .name("opendive-engine".into())
        .spawn(move || {
            // However the work ends (even by panic), AppKit stops with it.
            let _stop = QuitOnDrop;
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?;
            rt.block_on(session(opts, events, work))
        })
        .map_err(|e| e.to_string())?;
    if !run_main_loop(features) {
        return Err("the overlay must run on the main thread".into());
    }
    worker
        .join()
        .map_err(|_| "the engine thread panicked".to_string())?
}

struct QuitOnDrop;

impl Drop for QuitOnDrop {
    fn drop(&mut self) {
        overlay::quit();
    }
}

async fn session<T>(
    opts: NativeOptions,
    mut events: mpsc::UnboundedReceiver<OverlayEvent>,
    work: Work<T>,
) -> Result<T, String> {
    loop {
        match events.recv().await {
            Some(OverlayEvent::Ready) => break,
            Some(_) => {}
            None => return Err("the overlay stopped before it was ready".into()),
        }
    }
    let overlay = MacOverlay::shared();
    let screen = system::displays()
        .map_err(|e| e.to_string())?
        .first()
        .map(|d| d.frame)
        .ok_or("no display")?;
    let (ax, input) = match opts.scope_pid {
        Some(pid) => (MacAccessibility::scoped_to(pid), MacInput::scoped_to(pid)),
        None => (MacAccessibility::new(), MacInput::new()),
    };
    let ax = Arc::new(ax);
    let tabs = match &opts.browser {
        Some(choice) => Some(attach_browser(choice).await?),
        None => None,
    };
    let extra: Vec<(ElementSource, Arc<dyn PlatformAccessibility>)> = tabs
        .iter()
        .map(|t| {
            (
                ElementSource::Cdp,
                t.clone() as Arc<dyn PlatformAccessibility>,
            )
        })
        .collect();
    let gate = OverlayGate::new(overlay.as_ref()).map_err(|e| e.to_string())?;
    let engine = Engine::new(EngineParts {
        primary: ax.clone(),
        primary_source: ElementSource::Ax,
        extra,
        input: Arc::new(input),
        overlay: Some(overlay.clone()),
        audio: Some(Arc::new(opendive_platform_macos::audio::MacAudio::new())),
        // Text recognition needs Screen Recording, like the frame stream.
        capture: opts
            .capture
            .then(|| Arc::new(MacCapture::new()) as Arc<dyn PlatformCapture>),
        tools: opts.tools.clone(),
        grounder: opts.grounder.clone(),
        decisions: opts.decisions.clone(),
        gate: Arc::new(gate),
        firewall: Firewall::default(),
        config: EngineConfig {
            screen,
            ..Default::default()
        },
    });
    ax.attach(engine.router().clone());
    if let Some(t) = &tabs {
        t.attach(engine.router().clone());
    }
    let _frames: Option<StreamHandle> = if opts.capture {
        Some(
            MacCapture::new()
                .start_frames(CaptureConfig::default(), engine.router().clone())
                .map_err(|e| format!("screen capture: {e}"))?,
        )
    } else {
        None
    };
    let (signal_tx, signals) = mpsc::unbounded_channel();
    let hush = HushSlot::default();
    let on_tap = hush.clone();
    let _tap = engine
        .guard_physical_input_with(move |s| {
            if matches!(s, SovereigntySignal::Hush) {
                on_tap.hush();
            }
            let _ = signal_tx.send(s.clone());
        })
        .map_err(|e| format!("the kill switch could not be armed: {e}"))?;
    let quit = CancellationToken::new();
    let shell = tokio::spawn(shell(
        Shell::new(engine.clone(), overlay.clone(), quit.clone())
            .with_playbooks(PlaybookStore::default_dir().map(PlaybookStore::new)),
        events,
        signals,
    ));
    let out = work(Native {
        engine: engine.clone(),
        overlay,
        quit,
        browser: tabs.as_ref().map(|t| t.app().clone()),
        hush: hush.clone(),
    })
    .await;
    hush.clear();
    shell.abort();
    // Nothing the work started outlives it.
    engine.kill_switch().cancel_current(AbortCause::Shutdown);
    out
}

/// The usual Chromium user-data directories, for `--cdp auto`.
pub fn known_browser_profiles(home: &std::path::Path) -> Vec<PathBuf> {
    let support = home.join("Library/Application Support");
    [
        "Google/Chrome",
        "Google/Chrome Beta",
        "Google/Chrome Canary",
        "Chromium",
        "Arc/User Data",
        "Microsoft Edge",
        "BraveSoftware/Brave-Browser",
    ]
    .iter()
    .map(|d| support.join(d))
    .collect()
}

async fn attach_browser(choice: &BrowserChoice) -> Result<Arc<BrowserTabs>, String> {
    const TIMEOUT: Duration = Duration::from_secs(2);
    let endpoint = match choice {
        BrowserChoice::Profile(dir) => discovery::discover(dir, TIMEOUT)
            .await
            .map_err(|e| format!("--cdp {}: {e}", dir.display()))?,
        BrowserChoice::Auto => {
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .ok_or("HOME is not set")?;
            let mut found = None;
            for dir in known_browser_profiles(&home) {
                if let Ok(ep) = discovery::discover(&dir, TIMEOUT).await {
                    found = Some(ep);
                    break;
                }
            }
            found.ok_or(
                "--cdp auto: no Chromium browser has remote debugging on. Turn it on for the \
                 browser you want opendive to use, or name its user-data directory with --cdp",
            )?
        }
    };
    let browser = Browser::connect(&endpoint)
        .await
        .map_err(|e| format!("DevTools: {e}"))?;
    let pid = browser.pid().await.map_err(|e| format!("DevTools: {e}"))?;
    let pid = i32::try_from(pid).map_err(|_| format!("browser pid {pid} is out of range"))?;
    let app = MacAccessibility::scoped_to(pid)
        .frontmost()
        .await
        .map_err(|e| format!("the browser's app (pid {pid}): {e}"))?;
    eprintln!(
        "opendive: attached to {} (pid {pid}) at {}",
        app.name, endpoint.addr
    );
    Ok(Arc::new(BrowserTabs::new(browser, endpoint, app)))
}

fn pill(overlay: &MacOverlay, mode: PillMode, text: impl Into<String>) {
    let _ = overlay.apply(OverlayCommand::Pill {
        mode,
        text: text.into(),
    });
}

/// The menu, the command bar and the watchdog's signals.
async fn shell(
    mut sh: Shell,
    mut events: mpsc::UnboundedReceiver<OverlayEvent>,
    mut signals: mpsc::UnboundedReceiver<SovereigntySignal>,
) {
    loop {
        tokio::select! {
            e = events.recv() => match e {
                Some(e) => {
                    sh.on_event(e);
                }
                None => return,
            },
            Some(s) = signals.recv() => sh.on_signal(&s),
        }
    }
}

/// What the overlay shell does with each event.
pub struct Shell {
    engine: Arc<Engine>,
    overlay: Arc<MacOverlay>,
    tier0: Arc<Mutex<Tier0>>,
    quit: CancellationToken,
    /// A command runs once the bar is gone and the user's app has the
    /// keys again: `Command` arrives just before `CommandBarHidden`.
    submitted: Option<String>,
    /// Where a command no instant one covers finds a playbook.
    playbooks: Option<Arc<PlaybookStore>>,
}

impl Shell {
    pub fn new(engine: Arc<Engine>, overlay: Arc<MacOverlay>, quit: CancellationToken) -> Self {
        Self {
            engine,
            overlay,
            tier0: Arc::new(Mutex::new(Tier0::new(Grammar::new(KeyStyle::Mac)))),
            quit,
            submitted: None,
            playbooks: None,
        }
    }

    /// Commands no instant one covers replay a playbook from `store` that
    /// matches them (with no model: the bar has no planner).
    pub fn with_playbooks(mut self, store: Option<PlaybookStore>) -> Self {
        self.playbooks = store.map(Arc::new);
        self
    }

    /// Handle one overlay event. A command that starts running is
    /// returned.
    pub fn on_event(&mut self, e: OverlayEvent) -> Option<tokio::task::JoinHandle<()>> {
        match e {
            OverlayEvent::MenuStop => {
                self.engine.kill_switch().panic(AbortCause::PanicHotkey);
                pill(
                    &self.overlay,
                    PillMode::Stopped,
                    "Stopped. Choose Resume in the menu bar to continue.",
                );
            }
            OverlayEvent::MenuPause => {
                self.engine.yield_control().request_yield();
                pill(&self.overlay, PillMode::Paused, "Paused");
            }
            OverlayEvent::MenuResume => resume(&self.engine, &self.overlay),
            OverlayEvent::MenuQuit => self.quit.cancel(),
            OverlayEvent::Command(text) => self.submitted = Some(text),
            OverlayEvent::CommandBarShown => pill(&self.overlay, PillMode::Idle, ""),
            OverlayEvent::CommandBarHidden => {
                let text = self.submitted.take()?;
                return Some(tokio::spawn(run_command(
                    self.engine.clone(),
                    self.overlay.clone(),
                    self.tier0.clone(),
                    self.playbooks.clone(),
                    text,
                )));
            }
            _ => {}
        }
        None
    }

    pub fn on_signal(&mut self, s: &SovereigntySignal) {
        if matches!(s, SovereigntySignal::Hush) {
            // One Esc only silences speech (done on the tap thread, through
            // the work's `HushSlot`); it neither pauses nor stops the agent.
            return;
        }
        self.overlay.set_paused(true);
        match s {
            SovereigntySignal::Abort(_) => pill(
                &self.overlay,
                PillMode::Stopped,
                "Stopped by Esc Esc. Choose Resume in the menu bar to continue.",
            ),
            SovereigntySignal::Yield => pill(
                &self.overlay,
                PillMode::Paused,
                "You took the mouse, so I let go. Choose Resume to continue.",
            ),
            SovereigntySignal::Hush => {}
        }
    }
}

fn resume(engine: &Engine, overlay: &MacOverlay) {
    if engine.kill_switch().is_latched() {
        engine.kill_switch().rearm();
    }
    engine.yield_control().resume();
    overlay.set_paused(false);
    pill(overlay, PillMode::Idle, "");
}

async fn run_command(
    engine: Arc<Engine>,
    overlay: Arc<MacOverlay>,
    tier0: Arc<Mutex<Tier0>>,
    playbooks: Option<Arc<PlaybookStore>>,
    text: String,
) {
    let route = tier0.lock().unwrap_or_else(|e| e.into_inner()).route(&text);
    match route {
        Route::Run { rule, actions } => {
            let batch = Batch {
                id: Some(format!("bar-{rule}")),
                mode: ExecMode::Background,
                actions: actions.clone(),
            };
            let result = engine.run_batch(batch, None, None).await;
            if result.is_completed() {
                tier0
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remember(&actions);
            } else if !engine.kill_switch().is_latched() {
                let why = serde_json::to_value(&result)
                    .ok()
                    .and_then(|v| {
                        v["error"]["message"]
                            .as_str()
                            .or(v["reason"].as_str())
                            .map(str::to_string)
                    })
                    .unwrap_or_else(|| "it did not complete".into());
                pill(&overlay, PillMode::Stopped, format!("“{text}”: {why}"));
            }
        }
        Route::Stop => {
            engine
                .kill_switch()
                .cancel_current(AbortCause::ClientRequest);
        }
        Route::Pause => {
            engine.yield_control().request_yield();
            overlay.set_paused(true);
            pill(&overlay, PillMode::Paused, "Paused");
        }
        Route::Resume => resume(&engine, &overlay),
        Route::Planner => {
            let replayed = match playbooks {
                Some(store) => replay_playbook(&engine, &store, &text).await,
                None => BarReplay::NoPlaybook,
            };
            match replayed {
                BarReplay::Show(mode, line) => pill(&overlay, mode, line),
                // A stop shows its own pill.
                BarReplay::Stopped => {}
                BarReplay::NoPlaybook => pill(
                    &overlay,
                    PillMode::Idle,
                    format!(
                        "No instant command or playbook does “{text}” yet: teach it once with \
                         `opendive task --planner … --record`. Try “scroll down”, “new tab” or \
                         “open github.com”."
                    ),
                ),
            }
        }
    }
}

/// How a command bar request went with the playbooks.
#[derive(Debug, PartialEq)]
enum BarReplay {
    NoPlaybook,
    Show(PillMode, String),
    Stopped,
}

/// Replay the playbook `text` asks for, if one does: what to show then.
async fn replay_playbook(engine: &Engine, store: &PlaybookStore, text: &str) -> BarReplay {
    let cfg = TaskConfig {
        screenshots: None,
        ..TaskConfig::default()
    };
    let secrets = crate::task::secrets_from(std::env::vars());
    let report = Task {
        store: Some(store),
        ..Task::new(engine, &cfg, &secrets)
    }
    .run(text)
    .await;
    let Some(run) = &report.playbook else {
        return BarReplay::NoPlaybook;
    };
    let name = &run.name;
    match &report.outcome {
        TaskOutcome::Done { .. } => {
            BarReplay::Show(PillMode::Idle, format!("“{text}”: done by playbook {name}"))
        }
        TaskOutcome::Stopped { .. } => BarReplay::Stopped,
        TaskOutcome::Denied { .. } => BarReplay::Show(
            PillMode::Idle,
            format!("“{text}”: stopped where you declined a step"),
        ),
        TaskOutcome::GaveUp { reason }
        | TaskOutcome::Stuck { reason }
        | TaskOutcome::Failed { error: reason } => {
            BarReplay::Show(PillMode::Stopped, format!("“{text}”: {reason}"))
        }
        other => BarReplay::Show(PillMode::Stopped, format!("“{text}”: {other:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_recording_is_needed_only_with_capture() {
        let p = Permissions {
            accessibility: true,
            screen_recording: false,
            input_monitoring: true,
            post_events: true,
        };
        let with = NativeOptions::default();
        assert_eq!(missing_permissions(&p, &with).len(), 1);
        let without = NativeOptions {
            capture: false,
            ..Default::default()
        };
        assert!(missing_permissions(&p, &without).is_empty());
        let no_tap = Permissions {
            input_monitoring: false,
            ..p
        };
        assert_eq!(
            missing_permissions(&no_tap, &without),
            [("Input Monitoring", "Privacy & Security › Input Monitoring")]
        );
    }

    /// The shell on a simulated desktop. The overlay is inert here (no
    /// AppKit loop runs): pills and menu state go nowhere.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_command_bar_runs_tier0_once_the_bar_is_gone() {
        use opendive_bench::rig::Rig;
        use opendive_bench::sim::{ID_SHARE, SimConfig};
        use opendive_core::platform::ElementOp;
        use opendive_core::snapshot::NativeHandle;

        let mut rig = Rig::basic(SimConfig::default());
        rig.start_frames();
        let quit = CancellationToken::new();
        let mut sh = Shell::new(rig.engine.clone(), MacOverlay::shared(), quit.clone());
        rig.sim
            .perform(NativeHandle(ID_SHARE), ElementOp::Press)
            .await
            .unwrap();
        rig.wait_frames(3).await;
        assert!(rig.sim.sheet_open());

        // Submitted while the bar still has the keys: nothing runs yet.
        assert!(
            sh.on_event(OverlayEvent::Command("press escape".into()))
                .is_none()
        );
        let job = sh
            .on_event(OverlayEvent::CommandBarHidden)
            .expect("runs now");
        job.await.unwrap();
        assert!(!rig.sim.sheet_open(), "Esc reached the app");
        assert!(
            sh.on_event(OverlayEvent::CommandBarHidden).is_none(),
            "once"
        );

        // "again" repeats the last command that completed.
        rig.sim
            .perform(NativeHandle(ID_SHARE), ElementOp::Press)
            .await
            .unwrap();
        rig.wait_frames(3).await;
        sh.on_event(OverlayEvent::Command("again".into()));
        sh.on_event(OverlayEvent::CommandBarHidden)
            .unwrap()
            .await
            .unwrap();
        assert!(!rig.sim.sheet_open());

        // Anything bigger, with no playbook for it: nothing is done.
        sh.on_event(OverlayEvent::Command("share the note with Ada".into()));
        sh.on_event(OverlayEvent::CommandBarHidden)
            .unwrap()
            .await
            .unwrap();
        assert!(!rig.sim.sheet_open());

        // Stop latches until Resume; Pause yields until Resume.
        let kill = rig.engine.kill_switch().clone();
        sh.on_event(OverlayEvent::MenuStop);
        assert!(kill.is_latched());
        sh.on_event(OverlayEvent::MenuResume);
        assert!(!kill.is_latched());
        sh.on_event(OverlayEvent::MenuPause);
        assert!(rig.engine.yield_control().is_yielded());
        sh.on_event(OverlayEvent::MenuResume);
        assert!(!rig.engine.yield_control().is_yielded());

        // A latched engine refuses the bar's commands too, until Resume.
        rig.sim
            .perform(NativeHandle(ID_SHARE), ElementOp::Press)
            .await
            .unwrap();
        rig.wait_frames(3).await;
        sh.on_event(OverlayEvent::MenuStop);
        sh.on_event(OverlayEvent::Command("press escape".into()));
        sh.on_event(OverlayEvent::CommandBarHidden)
            .unwrap()
            .await
            .unwrap();
        assert!(rig.sim.sheet_open(), "no input while stopped");
        sh.on_event(OverlayEvent::MenuResume);
        sh.on_event(OverlayEvent::Command("press escape".into()));
        sh.on_event(OverlayEvent::CommandBarHidden)
            .unwrap()
            .await
            .unwrap();
        assert!(!rig.sim.sheet_open());

        sh.on_event(OverlayEvent::MenuQuit);
        assert!(quit.is_cancelled());
    }

    #[test]
    fn auto_looks_only_in_the_usual_browser_directories() {
        let dirs = known_browser_profiles(std::path::Path::new("/Users/x"));
        assert!(dirs.contains(&PathBuf::from(
            "/Users/x/Library/Application Support/Google/Chrome"
        )));
        assert!(
            dirs.iter()
                .all(|d| d.starts_with("/Users/x/Library/Application Support"))
        );
    }

    /// A command no instant one covers replays the playbook it matches,
    /// with no model.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_command_bar_replays_a_playbook_for_what_it_does_not_know() {
        use opendive_bench::rig::Rig;
        use opendive_bench::sim::SimConfig;
        use opendive_core::action::Target;
        use opendive_core::playbook::Recorder;

        let mut rig = Rig::basic(SimConfig::default());
        rig.start_frames();
        rig.wait_frames(2).await;
        let dir = tempfile::tempdir().unwrap();
        let store = PlaybookStore::new(dir.path());
        let mut rec = Recorder::new("open my trip ideas");
        let b = Batch {
            id: None,
            mode: ExecMode::Background,
            actions: vec![opendive_core::action::Action::Press {
                target: Target::label_role("Trip ideas", "row"),
            }],
        };
        let before = rig.engine.observe().await.unwrap();
        let res = rig.engine.run_batch(b.clone(), None, None).await;
        assert!(res.is_completed(), "{:?}", res.status);
        let after = rig.engine.observe().await.unwrap();
        rec.batch(&b, &res, Some(before), Some(after));
        store.save(&rec.finish("trip").unwrap()).unwrap();

        // Another note is selected; the bar asks for the trip ideas.
        let groceries = Batch {
            id: None,
            mode: ExecMode::Background,
            actions: vec![opendive_core::action::Action::Press {
                target: Target::label_role("Groceries", "row"),
            }],
        };
        assert!(
            rig.engine
                .run_batch(groceries, None, None)
                .await
                .is_completed()
        );
        assert_eq!(rig.sim.selected_title().as_deref(), Some("Groceries"));
        assert_eq!(
            replay_playbook(&rig.engine, &store, "open my trip ideas").await,
            BarReplay::Show(
                PillMode::Idle,
                "“open my trip ideas”: done by playbook trip".into()
            )
        );
        assert_eq!(rig.sim.selected_title().as_deref(), Some("Trip ideas"));
        assert_eq!(
            replay_playbook(&rig.engine, &store, "share the note with Ada").await,
            BarReplay::NoPlaybook
        );

        // Through the bar itself.
        let quit = CancellationToken::new();
        let mut sh = Shell::new(rig.engine.clone(), MacOverlay::shared(), quit)
            .with_playbooks(Some(PlaybookStore::new(dir.path())));
        assert!(
            rig.engine
                .run_batch(
                    Batch {
                        id: None,
                        mode: ExecMode::Background,
                        actions: vec![opendive_core::action::Action::Press {
                            target: Target::label_role("Groceries", "row"),
                        }],
                    },
                    None,
                    None
                )
                .await
                .is_completed()
        );
        sh.on_event(OverlayEvent::Command("Open my trip ideas".into()));
        sh.on_event(OverlayEvent::CommandBarHidden)
            .unwrap()
            .await
            .unwrap();
        assert_eq!(rig.sim.selected_title().as_deref(), Some("Trip ideas"));
        assert_eq!(store.load("trip").unwrap().stats.completed, 2);
    }
}

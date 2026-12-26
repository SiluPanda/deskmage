//! The engine on this Mac.
//!
//! Real accessibility, input, overlay and (unless turned off) screen
//! capture, with the kill switch armed before any work starts. AppKit runs
//! on the process's main thread, as it must, and the engine on a tokio
//! runtime beside it. The overlay shell is wired up as follows:
//! * the menu-bar item's Stop Now panics the engine, as Esc×2 does;
//! * after a stop, a panic or a yield to the user's mouse, the item
//!   offers Resume, which re-arms, and a click on the pill does the same;
//!   a run that ends by itself (`deskmage task`, `deskmage run`) has no
//!   such item, and only the yield can be taken back in it;
//! * the ⌃⌥Space command bar runs instant commands, and carries out
//!   requests in words ([`crate::bar`]).
//!
//! A browser joins only if the user opts in (`--cdp`): deskmage attaches
//! to its remote-debugging endpoint, never to a profile on its own.

use std::path::PathBuf;
use std::sync::Arc;

use deskmage_brain::instant::Route;
use deskmage_brain::task::TaskStop;
use deskmage_cdp::tabs::BrowserTabs;
use deskmage_core::decide::DecisionGate;
use deskmage_core::firewall::Firewall;
use deskmage_core::gate::OverlayGate;
use deskmage_core::ground::Grounder;
use deskmage_core::platform::{
    CaptureConfig, OverlayCommand, PillMode, PlatformAccessibility, PlatformCapture,
    PlatformOverlay, StreamHandle,
};
use deskmage_core::playbook::PlaybookStore;
use deskmage_core::runner::{Engine, EngineConfig, EngineParts};
use deskmage_core::shadow::ShadowTools;
use deskmage_core::snapshot::{AppContext, ElementSource};
use deskmage_core::sovereignty::{AbortCause, SovereigntySignal};
use deskmage_platform_macos::ax::MacAccessibility;
use deskmage_platform_macos::capture::MacCapture;
use deskmage_platform_macos::input::MacInput;
use deskmage_platform_macos::overlay::{
    self, MacOverlay, OverlayEvent, OverlayFeatures, run_main_loop,
};
use deskmage_platform_macos::system::{self, Asked, Permissions};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::bar::{Bar, Planning, STOPPED, Typed, View};
pub use crate::session::{BrowserChoice, HushSlot, WorkFuture};
use crate::session::{PAUSED, go_on, stopped_text};

#[derive(Clone)]
pub struct NativeOptions {
    /// Frames for frame-diff waits and `ui_settled` (Screen Recording).
    pub capture: bool,
    pub browser: Option<BrowserChoice>,
    /// Observe and act only in this process (tests; "work in this app").
    /// Capture, if on, still covers the display.
    pub scope_pid: Option<i32>,
    /// The menu-bar item and the ⌃⌥Space command bar. It stays for more than
    /// one run then: after Esc Esc, the user can let it act again.
    pub shell: bool,
    /// Started as Deskmage.app: nothing else tells the user that it runs.
    pub app: bool,
    /// The workspace folder's shadow tools (`tool` steps).
    pub tools: Option<Arc<ShadowTools>>,
    /// The grounding model for described targets (`vla_hint`).
    pub grounder: Option<Arc<dyn Grounder>>,
    /// The decision gate: a semantic risk check on Yellow steps, and the
    /// check of a planner's "done".
    pub decisions: Option<DecisionGate>,
    /// What carries out the command bar's requests (if there is a bar).
    pub planning: Arc<Planning>,
}

impl std::fmt::Debug for NativeOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeOptions")
            .field("capture", &self.capture)
            .field("browser", &self.browser)
            .field("scope_pid", &self.scope_pid)
            .field("shell", &self.shell)
            .field("app", &self.app)
            .field("tools", &self.tools)
            .field("grounder", &self.grounder.as_ref().map(|g| g.model()))
            .field("decisions", &self.decisions.as_ref().map(|d| d.model()))
            .field("planning", &self.planning)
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
            app: false,
            tools: None,
            grounder: None,
            decisions: None,
            planning: Arc::new(Planning::installed(None)),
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

/// Whether the app may run: it has the permissions it needs. If not, it asks
/// the user for them in a window; this process is done then, as the app is
/// started anew once they are granted. On the main thread.
pub fn may_run(opts: &NativeOptions) -> Result<bool, String> {
    if missing_permissions(&Permissions::current(), opts).is_empty() {
        return Ok(true);
    }
    let wanted = Permissions {
        accessibility: true,
        screen_recording: opts.capture,
        input_monitoring: true,
        post_events: true,
        some_apps_only: false,
    };
    match system::ask_permissions(&wanted).map_err(|e| e.to_string())? {
        Asked::Restarted | Asked::Declined => Ok(false),
        Asked::Granted => Err("it has every permission now: start it again".into()),
    }
}

/// What to do about missing permissions, for a person at a terminal: where
/// to grant each, or the app, which asks for its own. `None`: none is missing.
fn explain_missing(has: &Permissions, opts: &NativeOptions) -> Option<String> {
    let missing = missing_permissions(has, opts);
    if missing.is_empty() {
        return None;
    }
    let mut text = String::from(
        "missing permissions. macOS gives them to the app that runs deskmage, such as your \
         terminal:\n",
    );
    for (name, pane) in missing {
        text.push_str(&format!("  {name}: System Settings › {pane}\n"));
    }
    if let Some(advice) = has.advice() {
        text.push_str(advice);
        text.push('\n');
    }
    text.push_str(
        "If it is not in a list there, add it with \"+\". The kill switch needs Input Monitoring; \
         deskmage does not run without it.",
    );
    if opts.capture {
        text.push_str(" Pass --no-capture to run without Screen Recording.");
    }
    text.push_str(
        "\nThe Deskmage app is easier: it asks for permissions of its own, and ⌃⌥Space takes your \
         requests anywhere.",
    );
    Some(text)
}

/// Run `work` against the native engine. AppKit takes this thread (which
/// must be the main thread) until the work finishes or the user quits.
pub fn run<T: Send + 'static>(opts: NativeOptions, work: Work<T>) -> Result<T, String> {
    if let Some(why) = explain_missing(&Permissions::current(), &opts) {
        return Err(why);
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
        .name("deskmage-engine".into())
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
        audio: Some(Arc::new(deskmage_platform_macos::audio::MacAudio::new())),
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
            paused_text: PAUSED.into(),
            ..Default::default()
        },
    });
    // Ending at once (a second Ctrl-C) leaves no input held, and none can
    // follow.
    let _held = crate::signals::on_force({
        let engine = engine.clone();
        move || {
            let _ = engine.kill_switch().panic(AbortCause::Shutdown);
        }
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
    let shell_done = CancellationToken::new();
    let bar = Bar::new(engine.clone(), overlay.clone())
        .with_playbooks(PlaybookStore::default_dir().map(PlaybookStore::new))
        .with_planning(opts.planning.clone())
        .with_gate(opts.decisions.clone());
    let shell = tokio::spawn(shell(
        Shell::new(
            engine.clone(),
            overlay.clone(),
            bar,
            quit.clone(),
            opts.shell,
        ),
        events,
        signals,
        shell_done.clone(),
    ));
    if opts.app {
        pill(&overlay, PillMode::Idle, READY);
    }
    let out = work(Native {
        engine: engine.clone(),
        overlay,
        quit,
        browser: tabs.as_ref().map(|t| t.app().clone()),
        hush: hush.clone(),
    })
    .await;
    hush.clear();
    // The bar's command is stopped, and has ended, before the end.
    shell_done.cancel();
    let _ = shell.await;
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
    crate::session::attach_browser(choice, known_browser_profiles, async |pid| {
        MacAccessibility::scoped_to(pid)
            .frontmost()
            .await
            .map_err(|e| e.to_string())
    })
    .await
    .map(Arc::new)
}

fn pill(overlay: &MacOverlay, mode: PillMode, text: impl Into<String>) {
    let _ = overlay.apply(OverlayCommand::Pill {
        mode,
        text: text.into(),
    });
}

/// The menu, the command bar and the watchdog's signals, until `done` (or
/// the overlay is gone): then the bar's command is stopped, and the shell
/// ends once it has.
async fn shell(
    mut sh: Shell,
    mut events: mpsc::UnboundedReceiver<OverlayEvent>,
    mut signals: mpsc::UnboundedReceiver<SovereigntySignal>,
    done: CancellationToken,
) {
    loop {
        tokio::select! {
            () = done.cancelled() => break,
            e = events.recv() => match e {
                Some(e) => {
                    sh.on_event(e);
                }
                None => break,
            },
            Some(s) = signals.recv() => sh.on_signal(&s),
        }
    }
    sh.finish().await;
}

impl View for MacOverlay {
    fn pill(&self, mode: PillMode, text: &str) {
        pill(self, mode, text);
    }

    fn answering(&self, yes: bool) {
        self.set_answering(yes);
    }
}

/// What the overlay shell does with each event.
pub struct Shell {
    engine: Arc<Engine>,
    overlay: Arc<MacOverlay>,
    bar: Arc<Bar>,
    quit: CancellationToken,
    /// Whether there is anything to go on with after Esc Esc.
    stays: bool,
    /// A command runs once the bar is gone and the user's app has the
    /// keys again: `Command` arrives just before `CommandBarHidden`.
    submitted: Option<String>,
    /// The bar's latest command, running or ended: one runs at a time.
    running: Option<Running>,
}

/// A command from the bar, and its stop.
struct Running {
    stop: TaskStop,
    task: tokio::task::JoinHandle<()>,
}

impl Shell {
    /// `bar` runs the command bar's commands, on `engine`. `stays`: for more
    /// than one run.
    pub fn new(
        engine: Arc<Engine>,
        overlay: Arc<MacOverlay>,
        bar: Bar,
        quit: CancellationToken,
        stays: bool,
    ) -> Self {
        Self {
            engine,
            overlay,
            bar: Arc::new(bar),
            quit,
            stays,
            submitted: None,
            running: None,
        }
    }

    /// Handle one overlay event; whether a command started running (see
    /// [`settle`](Self::settle)).
    pub fn on_event(&mut self, e: OverlayEvent) -> bool {
        match e {
            OverlayEvent::MenuStop => {
                self.engine.kill_switch().panic(AbortCause::PanicHotkey);
                pill(&self.overlay, PillMode::Stopped, STOPPED);
            }
            OverlayEvent::MenuPause => {
                self.engine.yield_control().request_yield();
                pill(&self.overlay, PillMode::Paused, ASKED_TO_PAUSE);
            }
            OverlayEvent::MenuResume => self.resume(),
            OverlayEvent::MenuQuit => self.quit.cancel(),
            OverlayEvent::Command(text) => self.submitted = Some(text),
            OverlayEvent::CommandBarShown => {
                self.bar.opened();
                // A question stays in sight while it is answered, and so
                // does what still runs.
                if !self.bar.is_asking() && !self.is_running() {
                    pill(&self.overlay, PillMode::Idle, "");
                }
            }
            OverlayEvent::CommandBarHidden => {
                let Some(text) = self.submitted.take() else {
                    self.bar.dismissed();
                    return false;
                };
                let Some(typed) = self.bar.read(text) else {
                    return false;
                };
                match typed.route {
                    // Control words act at once, whatever is running.
                    Route::Stop => {
                        self.bar.dismissed();
                        self.stop_running(AbortCause::ClientRequest);
                        self.bar.stop_download();
                        self.engine
                            .kill_switch()
                            .cancel_current(AbortCause::ClientRequest);
                    }
                    Route::Pause => {
                        self.engine.yield_control().request_yield();
                        self.overlay.set_paused(true);
                        pill(&self.overlay, PillMode::Paused, ASKED_TO_PAUSE);
                    }
                    Route::Resume => self.resume(),
                    Route::Run { .. } | Route::Planner => {
                        self.start(typed);
                        return true;
                    }
                }
            }
            _ => {}
        }
        false
    }

    /// Run what was typed in the bar, once the command before it has
    /// ended: that one is stopped now if it still runs (the newest command
    /// takes over), so that two never overlap.
    fn start(&mut self, typed: Typed) {
        let before = self.running.take().map(|r| {
            r.stop.stop(AbortCause::ClientRequest);
            r.task
        });
        let stop = TaskStop::new();
        let (bar, stopped) = (self.bar.clone(), stop.clone());
        let task = tokio::spawn(async move {
            if let Some(before) = before {
                let _ = before.await;
            }
            bar.run(typed, stopped).await;
        });
        self.running = Some(Running { stop, task });
    }

    /// The user clicked the pill, or chose Resume.
    fn resume(&self) {
        if go_on(&self.engine, self.stays) {
            self.overlay.set_paused(false);
            pill(&self.overlay, PillMode::Idle, "");
        }
    }

    fn is_running(&self) -> bool {
        self.running.as_ref().is_some_and(|r| !r.task.is_finished())
    }

    /// Stop the bar's command, if one runs.
    fn stop_running(&self, cause: AbortCause) {
        if let Some(r) = &self.running {
            r.stop.stop(cause);
        }
    }

    /// Wait for the bar's command, if one ran, to end.
    pub async fn settle(&mut self) {
        if let Some(r) = self.running.take() {
            let _ = r.task.await;
        }
    }

    /// Stop the bar's command, if one runs, and wait for it to end: none
    /// outlives the shell.
    pub async fn finish(&mut self) {
        self.stop_running(AbortCause::Shutdown);
        self.settle().await;
    }

    pub fn on_signal(&mut self, s: &SovereigntySignal) {
        if matches!(s, SovereigntySignal::Hush) {
            // One Esc only silences speech (done on the tap thread, through
            // the work's `HushSlot`); it neither pauses nor stops the agent.
            return;
        }
        self.overlay.set_paused(true);
        match s {
            SovereigntySignal::Abort(_) => {
                pill(&self.overlay, PillMode::Stopped, stopped_text(self.stays));
            }
            SovereigntySignal::Yield => pill(&self.overlay, PillMode::Paused, PAUSED),
            SovereigntySignal::Hush => {}
        }
    }
}

/// What the app says once it runs: it has no window.
const READY: &str = "Deskmage is ready. Press ⌃⌥Space and type what you want.";

/// What the pill says after the user paused it.
const ASKED_TO_PAUSE: &str = "Paused. Click here to go on.";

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
            some_apps_only: false,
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

    #[test]
    fn a_terminal_without_permissions_is_told_where_and_what_is_easier() {
        let all = Permissions {
            accessibility: true,
            screen_recording: true,
            input_monitoring: true,
            post_events: true,
            some_apps_only: false,
        };
        let opts = NativeOptions::default();
        assert_eq!(explain_missing(&all, &opts), None);
        let no_screen = Permissions {
            screen_recording: false,
            ..all
        };
        let said = explain_missing(&no_screen, &opts).unwrap();
        for part in [
            "Screen Recording: System Settings › Privacy & Security › Screen & System Audio",
            "--no-capture",
            "The Deskmage app is easier",
        ] {
            assert!(said.contains(part), "{part}: {said}");
        }
        assert!(!said.contains("Accessibility:"), "{said}");
        // As on macOS 27.3 after "Choose Apps".
        let some = Permissions {
            accessibility: false,
            post_events: false,
            some_apps_only: true,
            ..all
        };
        let said = explain_missing(&some, &opts).unwrap();
        assert!(said.contains("Override System Protections"), "{said}");
    }

    /// The shell on a simulated desktop. The overlay is inert here (no
    /// AppKit loop runs): pills and menu state go nowhere.
    fn shell_on(
        rig: &deskmage_bench::rig::Rig,
        playbooks: Option<PlaybookStore>,
        quit: &CancellationToken,
    ) -> Shell {
        let overlay = MacOverlay::shared();
        let bar = Bar::new(rig.engine.clone(), overlay.clone()).with_playbooks(playbooks);
        Shell::new(rig.engine.clone(), overlay, bar, quit.clone(), true)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_command_bar_runs_tier0_once_the_bar_is_gone() {
        use deskmage_bench::rig::Rig;
        use deskmage_bench::sim::{ID_SHARE, SimConfig};
        use deskmage_core::platform::ElementOp;
        use deskmage_core::snapshot::NativeHandle;

        let mut rig = Rig::basic(SimConfig::default());
        rig.start_frames();
        let quit = CancellationToken::new();
        let mut sh = shell_on(&rig, None, &quit);
        rig.sim
            .perform(NativeHandle(ID_SHARE), ElementOp::Press)
            .await
            .unwrap();
        rig.wait_frames(3).await;
        assert!(rig.sim.sheet_open());

        // Submitted while the bar still has the keys: nothing runs yet.
        assert!(!sh.on_event(OverlayEvent::Command("press escape".into())));
        assert!(sh.on_event(OverlayEvent::CommandBarHidden), "runs now");
        sh.settle().await;
        assert!(!rig.sim.sheet_open(), "Esc reached the app");
        assert!(!sh.on_event(OverlayEvent::CommandBarHidden), "once");

        // "again" repeats the last command that completed.
        rig.sim
            .perform(NativeHandle(ID_SHARE), ElementOp::Press)
            .await
            .unwrap();
        rig.wait_frames(3).await;
        sh.on_event(OverlayEvent::Command("again".into()));
        assert!(sh.on_event(OverlayEvent::CommandBarHidden));
        sh.settle().await;
        assert!(!rig.sim.sheet_open());

        // Anything bigger, with no playbook for it: nothing is done.
        sh.on_event(OverlayEvent::Command("share the note with Ada".into()));
        assert!(sh.on_event(OverlayEvent::CommandBarHidden));
        sh.settle().await;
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
        assert!(sh.on_event(OverlayEvent::CommandBarHidden));
        sh.settle().await;
        assert!(rig.sim.sheet_open(), "no input while stopped");
        sh.on_event(OverlayEvent::MenuResume);
        sh.on_event(OverlayEvent::Command("press escape".into()));
        assert!(sh.on_event(OverlayEvent::CommandBarHidden));
        sh.settle().await;
        assert!(!rig.sim.sheet_open());

        sh.on_event(OverlayEvent::MenuQuit);
        assert!(quit.is_cancelled());
    }

    /// The bar's commands run one at a time: a new one takes over from one
    /// still running, "stop" acts at once, and none outlives the shell.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_new_command_takes_over_and_none_outlives_the_shell() {
        use std::time::Duration;

        use deskmage_bench::rig::Rig;
        use deskmage_bench::sim::{SimConfig, SimLog};
        use deskmage_core::action::{Action, Batch, ExecMode, Target};
        use deskmage_core::playbook::{FORMAT, PlayStep, Playbook};

        const WAIT: Duration = Duration::from_secs(10);
        let mut rig = Rig::basic(SimConfig::default());
        rig.start_frames();
        rig.wait_frames(2).await;
        // A playbook that selects a note, then waits for what never comes
        // (one batch: once the note is pressed, it waits).
        let dir = tempfile::tempdir().unwrap();
        let wait_for_never: Action = serde_json::from_value(serde_json::json!({
            "op": "wait_for",
            "any": [{ "element_exists": { "label": "Never" } }],
            "timeout_ms": 60_000,
        }))
        .unwrap();
        PlaybookStore::new(dir.path())
            .save(&Playbook {
                format: FORMAT,
                name: "never".into(),
                goal: "check the never list".into(),
                triggers: vec!["check the never list".into()],
                params: Vec::new(),
                starts_in: None,
                mode: ExecMode::Background,
                steps: vec![
                    PlayStep::new(Action::Press {
                        target: Target::label_role("Groceries", "row"),
                    }),
                    PlayStep::new(wait_for_never),
                ],
                version: 1,
                stats: Default::default(),
            })
            .unwrap();
        let new_shell = || {
            shell_on(
                &rig,
                Some(PlaybookStore::new(dir.path())),
                &CancellationToken::new(),
            )
        };
        let count =
            |pick: &dyn Fn(&SimLog) -> bool| rig.sim.log().iter().filter(|l| pick(l)).count();
        let presses =
            || count(&|l| matches!(l, SimLog::Pressed { label, .. } if label == "Groceries"));
        let scrolls = || count(&|l| matches!(l, SimLog::Scroll { .. }));
        // Frame by frame, until the playbook has pressed the note `n` times.
        let waiting = async |n: usize| {
            tokio::time::timeout(WAIT, async {
                while presses() < n {
                    rig.wait_frames(1).await;
                }
            })
            .await
            .expect("the playbook runs");
        };

        // A new command takes over from the one waiting: that one stops,
        // then this one runs.
        let mut sh = new_shell();
        sh.on_event(OverlayEvent::Command("check the never list".into()));
        assert!(sh.on_event(OverlayEvent::CommandBarHidden));
        waiting(1).await;
        sh.on_event(OverlayEvent::Command("scroll down".into()));
        assert!(sh.on_event(OverlayEvent::CommandBarHidden), "takes over");
        tokio::time::timeout(WAIT, sh.settle())
            .await
            .expect("the first stopped and the second ran");
        assert_eq!(scrolls(), 1);

        // "stop" from the bar acts at once.
        sh.on_event(OverlayEvent::Command("check the never list".into()));
        assert!(sh.on_event(OverlayEvent::CommandBarHidden));
        waiting(2).await;
        sh.on_event(OverlayEvent::Command("stop".into()));
        assert!(
            !sh.on_event(OverlayEvent::CommandBarHidden),
            "no command of its own"
        );
        tokio::time::timeout(WAIT, sh.settle())
            .await
            .expect("stopped");
        assert!(!rig.engine.kill_switch().is_latched());

        // The shell ends with its command ended.
        let (events, events_rx) = mpsc::unbounded_channel();
        let (_signals, signals_rx) = mpsc::unbounded_channel();
        let done = CancellationToken::new();
        let shell_task = tokio::spawn(shell(new_shell(), events_rx, signals_rx, done.clone()));
        events
            .send(OverlayEvent::Command("check the never list".into()))
            .unwrap();
        events.send(OverlayEvent::CommandBarHidden).unwrap();
        waiting(3).await;
        done.cancel();
        tokio::time::timeout(WAIT, shell_task)
            .await
            .expect("the shell ended")
            .unwrap();
        let free = rig
            .engine
            .run_batch(
                Batch {
                    id: None,
                    mode: ExecMode::Background,
                    actions: vec![Action::Press {
                        target: Target::label_role("Trip ideas", "row"),
                    }],
                },
                None,
                None,
            )
            .await;
        assert!(free.is_completed(), "the engine is free: {:?}", free.status);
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
}

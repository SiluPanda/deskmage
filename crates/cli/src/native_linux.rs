//! The engine on this Linux desktop.
//!
//! Real accessibility (AT-SPI2), input, overlay, sound and (unless turned
//! off) screen capture, with the kill switch armed before any work starts:
//!
//! * on X11, the X server throughout: XTEST input, XInput2 for the user's
//!   own keys and mouse, XRender-scaled frames;
//! * on Wayland, the desktop portal, which asks the user for remote
//!   control and remembers the answer if they let it, and the kernel's
//!   input devices for the kill switch and for the review card, whose
//!   clicks count only with a physical press (the `input` group). There
//!   are no live frames on Wayland: waits rest on accessibility events.
//!
//! There is no menu bar: after Esc Esc or a yield to the user's mouse,
//! the pill says so, and a click on it (the user's own, never synthetic
//! input's) resumes. A run that ends by itself (`deskmage task`,
//! `deskmage run`) stays ended after Esc Esc. A browser joins only if the
//! user opts in (`--cdp`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use deskmage_brain::task::TaskStop;
use deskmage_core::decide::DecisionGate;
use deskmage_core::firewall::Firewall;
use deskmage_core::gate::{ConfirmationGate, DenyAllGate, OverlayGate};
use deskmage_core::geometry::DisplayInfo;
use deskmage_core::ground::Grounder;
use deskmage_core::platform::{
    CaptureConfig, OverlayCommand, PillMode, PlatformAccessibility, PlatformCapture, PlatformInput,
    PlatformOverlay, StreamHandle,
};
use deskmage_core::runner::{Engine, EngineConfig, EngineParts};
use deskmage_core::shadow::ShadowTools;
use deskmage_core::snapshot::{AppContext, ElementSource};
use deskmage_core::sovereignty::{AbortCause, SovereigntySignal};
use deskmage_platform_linux::a11y::LinuxAccessibility;
use deskmage_platform_linux::audio::PulseAudio;
use deskmage_platform_linux::capture::{PortalCapture, X11Capture, stream_displays};
use deskmage_platform_linux::doctor::{accessibility_is_on, turn_accessibility_on};
use deskmage_platform_linux::input::watch::hears_keyboard;
use deskmage_platform_linux::input::{ActivePid, PortalInput, X11Input};
use deskmage_platform_linux::overlay::X11Overlay;
use deskmage_platform_linux::portal::Remembered;
use deskmage_platform_linux::session::{DisplayKind, Session};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::bar::agrees;
pub use crate::session::{BrowserChoice, HushSlot, WorkFuture};
use crate::session::{PAUSED, go_on, stopped_text};
use crate::task;

#[derive(Clone)]
pub struct NativeOptions {
    /// Frames for frame-diff waits and `ui_settled` (X11 only), and
    /// screenshots.
    pub capture: bool,
    pub browser: Option<BrowserChoice>,
    /// Observe and act only in this process (tests; "work in this app").
    pub scope_pid: Option<i32>,
    /// It stays for more than one run: after Esc Esc, a click on the pill
    /// lets it act again (macOS: the menu bar and the command bar, too).
    pub shell: bool,
    /// Started as an app (macOS only): no effect here.
    pub app: bool,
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
            app: false,
            tools: None,
            grounder: None,
            decisions: None,
        }
    }
}

/// What the work is given.
pub struct Native {
    pub engine: Arc<Engine>,
    pub overlay: Arc<dyn PlatformOverlay>,
    /// Never cancelled on Linux (no Quit menu); kept for the same work as
    /// on macOS.
    pub quit: CancellationToken,
    /// The browser attached over DevTools, if any.
    pub browser: Option<AppContext>,
    /// What a single Esc silences: work that speaks puts its hush here.
    pub hush: HushSlot,
}

pub type Work<T> = Box<dyn FnOnce(Native) -> WorkFuture<T> + Send>;

/// The usual Chromium user-data directories, for `--cdp auto`.
pub fn known_browser_profiles(home: &Path) -> Vec<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    [
        "google-chrome",
        "google-chrome-beta",
        "google-chrome-unstable",
        "chromium",
        "microsoft-edge",
        "BraveSoftware/Brave-Browser",
        "vivaldi",
    ]
    .iter()
    .map(|d| config.join(d))
    .collect()
}

/// Run `work` against the engine on this desktop.
pub fn run<T: Send + 'static>(opts: NativeOptions, work: Work<T>) -> Result<T, String> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    rt.block_on(session(opts, work))
}

/// This desktop's input and capture.
struct Parts {
    input: Arc<dyn PlatformInput>,
    capture: Option<Arc<dyn PlatformCapture>>,
    /// Live frames (X11 only).
    frames: Option<Arc<X11Capture>>,
    screens: Vec<DisplayInfo>,
}

fn parts(
    session: &Session,
    ax: &Arc<LinuxAccessibility>,
    opts: &NativeOptions,
) -> Result<Parts, String> {
    match session.display {
        DisplayKind::X11 => {
            let input = X11Input::new(opts.scope_pid).map_err(|e| format!("X11 input: {e}"))?;
            let capture =
                Arc::new(X11Capture::new(ax.clone()).map_err(|e| format!("X11 capture: {e}"))?);
            let screens = capture
                .displays()
                .map_err(|e| format!("X11 displays: {e}"))?;
            Ok(Parts {
                input: Arc::new(input),
                capture: opts
                    .capture
                    .then(|| capture.clone() as Arc<dyn PlatformCapture>),
                frames: opts.capture.then_some(capture),
                screens,
            })
        }
        DisplayKind::Wayland => {
            // Before the desktop asks for anything that would be in vain.
            hears_keyboard().map_err(|e| format!("the kill switch could not be armed: {e}"))?;
            let a = ax.clone();
            let active: ActivePid = Arc::new(move || a.active_pid_blocking());
            let remembered = deskmage_core::dirs::data_dir("remote-desktop").map(Remembered::at);
            let input = PortalInput::start(opts.scope_pid, active, remembered, || {
                eprintln!("deskmage: {ASKING}");
            })
            .map_err(|e| format!("the desktop portal's remote control: {e}"))?;
            let screens = stream_displays(&input.streams());
            if screens.is_empty() {
                return Err(NO_SCREEN.into());
            }
            let capture = if opts.capture {
                Some(Arc::new(
                    PortalCapture::new(ax.clone(), screens.clone(), || {
                        eprintln!("deskmage: {LOOKING}");
                    })
                    .map_err(|e| format!("portal capture: {e}"))?,
                ) as Arc<dyn PlatformCapture>)
            } else {
                None
            };
            Ok(Parts {
                input: Arc::new(input),
                capture,
                frames: None,
                screens,
            })
        }
        DisplayKind::None => Err(NO_DESKTOP.into()),
    }
}

const NO_DESKTOP: &str = "no graphical session: neither WAYLAND_DISPLAY nor DISPLAY is set";
/// While the desktop's own dialog waits.
const ASKING: &str = "your desktop asks now whether deskmage may use your keyboard and mouse. \
     In KDE, click “Approve”. In GNOME, turn on “Allow Remote Interaction”, then click “Share”. \
     If you have more than one screen there, first choose all that deskmage may use.";
/// While it asks about pictures, which only a model that looks at them needs.
const LOOKING: &str = "your desktop asks now whether apps may take screenshots. The model you chose \
     wants to see the screen: click “Allow”, or “Deny” to let it work without pictures.";
/// While the desktop's accessibility is off, as Ubuntu has it.
const UNTOLD: &str = "what browsers and many other apps show cannot be read, because your \
     desktop's accessibility is off.";
const TURN_ON: &str = "Turn it on? It stays on until you turn it off. [y/N]";
const TURNED_ON: &str = "it is on. Restart the browsers and other apps that are open now, so \
     that they notice.";
const HOW_TO: &str = "To turn it on, run `gsettings set org.gnome.desktop.interface \
     toolkit-accessibility true`, and restart the apps that are open.";
/// What the file says that keeps a no.
const STAYS_OFF: &str = "You told deskmage not to turn on your desktop's accessibility. Delete \
     this file to be asked again.\n";
const NO_SCREEN: &str = "the desktop's dialog shared no screen. Try again, and choose your screen \
     there before “Share”";

/// While the desktop's accessibility is off, say so, or offer to turn it on
/// if someone is at the terminal of a run.
async fn hear_all_apps(opts: &NativeOptions) {
    if accessibility_is_on().await != Ok(false) {
        return;
    }
    let ask = async |question: &str| task::ask(question, &TaskStop::new()).await;
    let asks = !opts.shell && opts.scope_pid.is_none() && task::can_ask();
    let stays_off = deskmage_core::dirs::data_dir("accessibility-stays-off");
    let ask = asks.then_some(ask);
    let line = offer(stays_off.as_deref(), ask, turn_accessibility_on).await;
    eprintln!("deskmage: {line}");
}

/// What to tell the user about it, after they were asked whether to `turn`
/// it `on`. A no is kept in the file `stays_off`: they are asked once.
async fn offer(
    stays_off: Option<&Path>,
    ask: Option<impl AsyncFnOnce(&str) -> Option<String>>,
    turn_on: impl AsyncFnOnce() -> Result<(), String>,
) -> String {
    let Some(ask) = ask.filter(|_| !stays_off.is_some_and(Path::exists)) else {
        return format!("{UNTOLD} {HOW_TO}");
    };
    let answer = ask(&format!("{UNTOLD} {TURN_ON}")).await;
    if answer.is_some_and(|a| agrees(&a) == Some(true)) {
        return match turn_on().await {
            Ok(()) => TURNED_ON.into(),
            Err(e) => format!("it could not be turned on: {e}. {HOW_TO}"),
        };
    }
    if let Some(file) = stays_off {
        let folder = file.parent().unwrap_or(file);
        let _ = std::fs::create_dir_all(folder).and_then(|()| std::fs::write(file, STAYS_OFF));
    }
    format!("it stays off. {HOW_TO}")
}

fn pill(overlay: &dyn PlatformOverlay, mode: PillMode, text: &str) {
    let _ = overlay.apply(OverlayCommand::Pill {
        mode,
        text: text.into(),
    });
}

async fn session<T>(opts: NativeOptions, work: Work<T>) -> Result<T, String> {
    let desktop = Session::current();
    // Before any connection: there is nothing to drive.
    if matches!(desktop.display, DisplayKind::None) {
        return Err(NO_DESKTOP.into());
    }
    let ax = Arc::new(
        match opts.scope_pid {
            Some(pid) => LinuxAccessibility::scoped_to(pid),
            None => LinuxAccessibility::new(),
        }
        .map_err(|e| format!("accessibility: {e}"))?,
    );
    hear_all_apps(&opts).await;
    let parts = parts(&desktop, &ax, &opts)?;
    let screen = parts.screens.first().map(|d| d.frame).ok_or("no display")?;
    let tabs = match &opts.browser {
        Some(choice) => {
            let tabs =
                crate::session::attach_browser(choice, known_browser_profiles, async |pid| {
                    let ax = LinuxAccessibility::scoped_to(pid).map_err(|e| e.to_string())?;
                    ax.frontmost().await.map_err(|e| e.to_string())
                })
                .await?;
            Some(Arc::new(match desktop.display {
                DisplayKind::Wayland => tabs.without_places(),
                _ => tabs.in_pixels(),
            }))
        }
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
    // Without an overlay no review card can be shown, so nothing that
    // needs the user's confirmation can run: those steps are refused. On
    // Wayland the card needs the kernel's pointing devices too, to tell
    // the user's clicks from the portal's.
    let made = match desktop.display {
        DisplayKind::Wayland => {
            let logical: Vec<_> = parts.screens.iter().map(|d| d.frame).collect();
            X11Overlay::on_xwayland(&logical)
        }
        _ => X11Overlay::new(),
    };
    let overlay = match made {
        Ok(o) => Some(Arc::new(o)),
        Err(e) => {
            eprintln!(
                "deskmage: no overlay ({e}): steps that need your confirmation will be refused"
            );
            None
        }
    };
    // Its own drawing is not the desktop changing (X11 frames would take
    // it in: no window can be left out of them there).
    if let (Some(frames), Some(o)) = (&parts.frames, &overlay) {
        let o = Arc::downgrade(o);
        frames.ignore_overlay(Arc::new(move || {
            o.upgrade().map(|o| o.drawn()).unwrap_or_default()
        }));
    }
    let gate: Arc<dyn ConfirmationGate> = match &overlay {
        Some(o) => Arc::new(OverlayGate::new(o.as_ref()).map_err(|e| e.to_string())?),
        None => Arc::new(DenyAllGate),
    };
    let engine = Engine::new(EngineParts {
        primary: ax.clone(),
        primary_source: ElementSource::Ax,
        extra,
        input: parts.input.clone(),
        overlay: overlay.clone().map(|o| o as Arc<dyn PlatformOverlay>),
        audio: Some(Arc::new(PulseAudio::new())),
        capture: parts.capture.clone(),
        tools: opts.tools.clone(),
        grounder: opts.grounder.clone(),
        decisions: opts.decisions.clone(),
        gate,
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
    let _frames: Option<StreamHandle> = match &parts.frames {
        Some(c) => Some(
            c.start_frames(CaptureConfig::default(), engine.router().clone())
                .map_err(|e| format!("screen capture: {e}"))?,
        ),
        None => None,
    };
    let (signal_tx, mut signals) = mpsc::unbounded_channel();
    let hush = HushSlot::default();
    let on_watch = hush.clone();
    let _watch = engine
        .guard_physical_input_with(move |s| {
            if matches!(s, SovereigntySignal::Hush) {
                on_watch.hush();
            }
            let _ = signal_tx.send(s.clone());
        })
        .map_err(|e| format!("the kill switch could not be armed: {e}"))?;
    let stays = opts.shell;
    if let Some(o) = &overlay {
        // Weak: the overlay keeps its handlers, and the engine its overlay.
        let (e, ov) = (Arc::downgrade(&engine), Arc::downgrade(o));
        o.on_resume(move || {
            if let (Some(e), Some(ov)) = (e.upgrade(), ov.upgrade())
                && go_on(&e, stays)
            {
                pill(ov.as_ref(), PillMode::Idle, "");
            }
        });
    }
    let (shown, e) = (overlay.clone(), engine.clone());
    let watcher = tokio::spawn(async move {
        while let Some(s) = signals.recv().await {
            match (s, &shown) {
                // One Esc only silences speech.
                (SovereigntySignal::Hush, _) | (SovereigntySignal::Abort(_), None) => {}
                (SovereigntySignal::Abort(_), Some(o)) => {
                    pill(o.as_ref(), PillMode::Stopped, stopped_text(stays));
                }
                (SovereigntySignal::Yield, Some(o)) => {
                    pill(o.as_ref(), PillMode::Paused, PAUSED);
                }
                // Nothing shows that could be clicked to go on.
                (SovereigntySignal::Yield, None) => {
                    e.kill_switch().cancel_current(AbortCause::UserTookControl);
                    e.yield_control().resume();
                }
            }
        }
    });
    let overlay_dyn: Arc<dyn PlatformOverlay> = match &overlay {
        Some(o) => o.clone(),
        None => Arc::new(NoOverlay),
    };
    let out = work(Native {
        engine: engine.clone(),
        overlay: overlay_dyn,
        quit: CancellationToken::new(),
        browser: tabs.as_ref().map(|t| t.app().clone()),
        hush: hush.clone(),
    })
    .await;
    hush.clear();
    watcher.abort();
    // Nothing the work started outlives it.
    engine.kill_switch().cancel_current(AbortCause::Shutdown);
    out
}

/// No overlay: what would be shown goes nowhere, and no card can be.
struct NoOverlay;

impl PlatformOverlay for NoOverlay {
    fn apply(&self, cmd: OverlayCommand) -> deskmage_core::platform::PlatformResult<()> {
        match cmd {
            OverlayCommand::Review { card: Some(_) } => {
                Err(deskmage_core::platform::PlatformError::Unsupported(
                    "no overlay to show the review card".into(),
                ))
            }
            _ => Ok(()),
        }
    }

    fn guard_rects(&self) -> Vec<deskmage_core::geometry::Rect> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn browsers_are_looked_for_in_the_config_folder() {
        let p = known_browser_profiles(Path::new("/home/u"));
        assert!(p.iter().all(|p| p.is_absolute()));
        assert!(p.iter().any(|p| p.ends_with("google-chrome")));
        assert!(p.iter().any(|p| p.ends_with("BraveSoftware/Brave-Browser")));
    }

    #[tokio::test]
    async fn accessibility_is_turned_on_after_a_yes_and_asked_about_once() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("deskmage/stays-off");
        // What the user is told, whether they were asked, and whether it is
        // on now.
        let run = async |answer: Option<&str>| {
            let (asked, on) = (Cell::new(false), Cell::new(false));
            let ask = async |question: &str| {
                assert!(question.starts_with(UNTOLD) && question.ends_with(TURN_ON));
                asked.set(true);
                answer.map(str::to_string)
            };
            let turn_on = async || {
                on.set(true);
                Ok(())
            };
            let told = offer(Some(&file), Some(ask), turn_on).await;
            (told, asked.get(), on.get())
        };
        let turned_on = || (TURNED_ON.to_string(), true, true);
        assert_eq!(run(Some("y")).await, turned_on());
        assert_eq!(run(Some("Yes, please")).await, turned_on());
        assert!(!file.exists());
        // Whatever is no yes is a no, and stands.
        let left_off = (format!("it stays off. {HOW_TO}"), true, false);
        for no in [None, Some("n"), Some("why?")] {
            assert_eq!(run(no).await, left_off);
            assert_eq!(std::fs::read_to_string(&file).unwrap(), STAYS_OFF);
            let as_it_is = (format!("{UNTOLD} {HOW_TO}"), false, false);
            assert_eq!(run(Some("y")).await, as_it_is);
            std::fs::remove_file(&file).unwrap();
        }
    }

    #[tokio::test]
    async fn accessibility_that_cannot_be_turned_on_is_no_surprise() {
        let ask = async |_: &str| Some("y".to_string());
        let told = offer(None, Some(ask), async || Err("no such service".into())).await;
        assert!(told.starts_with("it could not be turned on: no such service. To turn"));
        // Nobody to ask.
        let never = async || panic!("nobody was asked");
        let told = offer(None, false.then_some(ask), never).await;
        assert_eq!(told, format!("{UNTOLD} {HOW_TO}"));
    }

    #[test]
    fn without_an_overlay_no_card_can_be_shown() {
        use deskmage_core::platform::ReviewCard;
        let card = ReviewCard {
            request_id: 1,
            title: "t".into(),
            detail: "d".into(),
            target: None,
        };
        assert!(
            NoOverlay
                .apply(OverlayCommand::Review { card: Some(card) })
                .is_err()
        );
        assert!(NoOverlay.apply(OverlayCommand::ClearHighlights).is_ok());
    }
}

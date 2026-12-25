//! The overlay (`Overlay.swift`) as [`PlatformOverlay`]: the mode pill, the
//! companion pointer, Guide-mode rings / labels / arrows, the Red-tier
//! review card with its spotlight, the menu-bar item and the floating
//! command bar.
//!
//! AppKit needs the process's main thread: call [`run_main_loop`] there
//! (it returns after [`quit`]) and drive the overlay from any other thread.
//! Review decisions reach [`PlatformOverlay::on_review`] only from clicks
//! without deskmage's synthetic tag, on a card that has been visible for a
//! short dwell; [`deskmage_core::gate::OverlayGate`] turns them into
//! approvals.

use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use deskmage_core::geometry::Rect;
use deskmage_core::platform::{
    OverlayCommand, PlatformError, PlatformOverlay, PlatformResult, ReviewDecision, ReviewHandler,
};

use crate::ffi;

/// Something that happened in the overlay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OverlayEvent {
    /// The review card's Continue / Cancel, clicked physically.
    ReviewContinue(u64),
    ReviewCancel(u64),
    /// The card for this request is on screen…
    ReviewShown(u64),
    /// …and, after its dwell, accepts decisions.
    ReviewArmed(u64),
    /// A click carrying deskmage's synthetic tag hit the card and was ignored.
    SyntheticClickRejected(u64),
    /// Text submitted from the command bar.
    Command(String),
    MenuPause,
    /// Resume in the menu, or a physical click on the pill while it says
    /// that deskmage is paused or stopped.
    MenuResume,
    /// "Stop Now" from the menu-bar item.
    MenuStop,
    MenuQuit,
    /// The companion pointer reached its target.
    CursorSettled,
    Ready,
    CommandBarShown,
    CommandBarHidden,
}

impl OverlayEvent {
    fn from_raw(kind: i32, id: u64, text: Option<&str>) -> Option<Self> {
        Some(match kind {
            0 => Self::ReviewContinue(id),
            1 => Self::ReviewCancel(id),
            2 => Self::ReviewArmed(id),
            3 => Self::SyntheticClickRejected(id),
            4 => Self::Command(text?.to_string()),
            5 => Self::MenuPause,
            6 => Self::MenuResume,
            7 => Self::MenuStop,
            8 => Self::MenuQuit,
            9 => Self::CursorSettled,
            10 => Self::Ready,
            11 => Self::CommandBarShown,
            12 => Self::CommandBarHidden,
            13 => Self::ReviewShown(id),
            _ => return None,
        })
    }
}

/// Frame pacing and cost, as measured by the overlay's display link.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OverlayStats {
    pub frames: u64,
    /// Frames whose interval exceeded 1.5 display periods.
    pub dropped: u64,
    pub rejected_synthetic_clicks: u64,
    /// The refresh rate the display link was granted.
    pub refresh_hz: f64,
    /// The highest rate it asked for (ProMotion).
    pub max_requested_hz: f64,
    pub interval_p50_ms: f64,
    pub interval_p95_ms: f64,
    pub interval_max_ms: f64,
    /// Main-thread time spent per frame (layout + commit).
    pub work_p50_ms: f64,
    pub work_p95_ms: f64,
    pub work_max_ms: f64,
}

/// Which parts of the shell to run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverlayFeatures {
    /// The menu-bar item (command bar, pause, stop, quit).
    pub status_item: bool,
    /// ⌃⌥Space opens the command bar from anywhere.
    pub hotkey: bool,
    /// A regular app with a Dock icon instead of an accessory.
    pub regular_app: bool,
}

impl Default for OverlayFeatures {
    fn default() -> Self {
        Self {
            status_item: true,
            hotkey: true,
            regular_app: false,
        }
    }
}

type Listener = Arc<dyn Fn(&OverlayEvent) + Send + Sync>;

/// The process's overlay.
pub struct MacOverlay {
    listeners: Mutex<Vec<Listener>>,
}

impl std::fmt::Debug for MacOverlay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MacOverlay").finish_non_exhaustive()
    }
}

static SHARED: OnceLock<Arc<MacOverlay>> = OnceLock::new();

impl MacOverlay {
    /// The overlay of this process (there is one NSApplication).
    pub fn shared() -> Arc<MacOverlay> {
        SHARED
            .get_or_init(|| {
                let o = Arc::new(MacOverlay {
                    listeners: Mutex::new(Vec::new()),
                });
                let weak = Arc::downgrade(&o);
                ffi::overlay_set_handler(Arc::new(move |kind, id, text| {
                    let (Some(o), Some(ev)) =
                        (weak.upgrade(), OverlayEvent::from_raw(kind, id, text))
                    else {
                        return;
                    };
                    let listeners = o
                        .listeners
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    for l in listeners {
                        l(&ev);
                    }
                }));
                o
            })
            .clone()
    }

    /// Call `f` for every event (on the main thread: keep it short).
    pub fn subscribe(&self, f: impl Fn(&OverlayEvent) + Send + Sync + 'static) {
        self.listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Arc::new(f));
    }

    /// Every event from now on, as a channel.
    pub fn events(&self) -> Receiver<OverlayEvent> {
        let (tx, rx) = channel();
        let tx = Mutex::new(tx);
        self.subscribe(move |e| {
            let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send(e.clone());
        });
        rx
    }

    pub fn show_command_bar(&self, show: bool) {
        ffi::overlay_command_bar(show);
    }

    /// Whether what is typed in the command bar answers a question: its
    /// field then asks for the answer.
    pub fn set_answering(&self, yes: bool) {
        ffi::overlay_set_answering(yes);
    }

    /// Set the menu-bar item's Pause / Resume entry: `true` offers Resume
    /// (after a stop, a panic or a yield to the user's mouse).
    pub fn set_paused(&self, paused: bool) {
        ffi::overlay_set_paused(paused);
    }

    pub fn status_item_present(&self) -> bool {
        ffi::overlay_status_item_present()
    }

    /// Frame statistics since the last reset.
    pub fn stats(&self, reset: bool) -> OverlayStats {
        let v = ffi::overlay_stats(reset);
        OverlayStats {
            frames: v[0] as u64,
            dropped: v[1] as u64,
            rejected_synthetic_clicks: v[2] as u64,
            refresh_hz: v[3],
            max_requested_hz: v[4],
            interval_p50_ms: v[5],
            interval_p95_ms: v[6],
            interval_max_ms: v[7],
            work_p50_ms: v[8],
            work_p95_ms: v[9],
            work_max_ms: v[10],
        }
    }

    /// Process CPU use (% of one core) over a measurement window; blocks
    /// the calling thread for `window`.
    pub fn measure_idle_cpu(&self, window: Duration) -> f64 {
        ffi::overlay_measure_idle_cpu(i32::try_from(window.as_millis()).unwrap_or(i32::MAX))
    }
}

/// Run the overlay's AppKit loop. Must be called on the process's main
/// thread; returns after [`quit`] (false if not on the main thread).
pub fn run_main_loop(features: OverlayFeatures) -> bool {
    let flags = u32::from(features.status_item)
        | u32::from(features.hotkey) << 1
        | u32::from(features.regular_app) << 2;
    ffi::overlay_run(flags)
}

/// Stop the overlay's loop (from any thread).
pub fn quit() {
    ffi::overlay_quit();
}

/// Test support: click the review card's Continue (`continue_ = true`) or
/// Cancel button with real CGEvents posted to this process, tagged as
/// deskmage's own input or not. False if no card is shown.
#[doc(hidden)]
pub fn test_click_review(continue_: bool, tagged: bool) -> bool {
    ffi::overlay_test_click(if continue_ { 0 } else { 1 }, tagged)
}

/// Test support: the same on the pill. False if it is not shown.
#[doc(hidden)]
pub fn test_click_pill(tagged: bool) -> bool {
    ffi::overlay_test_click(2, tagged)
}

/// Test support: the main screen's canvas window (0 before the overlay runs).
#[doc(hidden)]
pub fn test_canvas_window() -> u32 {
    ffi::overlay_canvas_window()
}

/// Test support: tell the overlay the screens changed, as AppKit does when
/// a display comes or goes or changes resolution.
#[doc(hidden)]
pub fn test_screen_change() {
    ffi::overlay_test_screen_change();
}

/// Test support: the observers and handlers the overlay has registered and
/// not removed (0 once it has stopped).
#[doc(hidden)]
pub fn test_registrations() -> i32 {
    ffi::overlay_test_registrations()
}

/// Test support: choose item `index` of the menu-bar item's menu.
#[doc(hidden)]
pub fn test_menu(index: i32) {
    ffi::overlay_test_menu(index);
}

/// Test support: the command bar's shortcut goes down, or up.
#[doc(hidden)]
pub fn test_shortcut(down: bool) {
    ffi::overlay_test_shortcut(down);
}

impl PlatformOverlay for MacOverlay {
    /// Review cards are on screen (or gone) when this returns, so
    /// [`guard_rects`](PlatformOverlay::guard_rects) right after is exact;
    /// everything else is applied on the next main-loop turn.
    fn apply(&self, cmd: OverlayCommand) -> PlatformResult<()> {
        let json = serde_json::to_string(&cmd)
            .map_err(|e| PlatformError::Backend(format!("overlay command: {e}")))?;
        match ffi::overlay_apply(&json) {
            0 => Ok(()),
            -2 => Err(PlatformError::Timeout(
                "the overlay's main loop did not apply the review card".into(),
            )),
            _ => Err(PlatformError::Backend(
                "the overlay rejected a command".into(),
            )),
        }
    }

    fn guard_rects(&self) -> Vec<Rect> {
        ffi::overlay_guard_rects()
            .into_iter()
            .map(|r| Rect::new(r[0], r[1], r[2], r[3]))
            .collect()
    }

    fn on_review(&self, handler: ReviewHandler) -> PlatformResult<()> {
        self.subscribe(move |e| match e {
            OverlayEvent::ReviewContinue(id) => handler(ReviewDecision::Continue(*id)),
            OverlayEvent::ReviewCancel(id) => handler(ReviewDecision::Cancel(*id)),
            _ => {}
        });
        Ok(())
    }
}

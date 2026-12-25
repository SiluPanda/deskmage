//! Human sovereignty: the physical-input watchdog and the kill switch.
//!
//! The platform event tap (a `CGEventTap` on macOS) forwards every raw
//! keyboard/mouse event here, tagged with whether *we* synthesized it. Pure,
//! deterministic state machines decide:
//!
//! * **Double-Esc** (two physical, non-autorepeat Esc presses within the
//!   window, nothing in between) → [`KillSwitch::panic`]: input is fused and
//!   every held key/button is released *synchronously on the tap thread*, the
//!   running batch is cancelled, and agent-originated work stays refused until
//!   a human re-arms.
//! * **Physical mouse movement** beyond a displacement threshold within a
//!   short window, or a physical click, while the agent drives the pointer →
//!   yield: the runner pauses before its next pointer action. Desk nudges
//!   (small or back-and-forth jitter) do not trigger it. When the user says
//!   to go on, the runner waits for the mouse to come to rest first.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::geometry::Point;
use crate::input::{ReleaseReport, SafeInput};
use crate::keys::{Key, NamedKey};

/// Raw input as seen by the event tap.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RawInputKind {
    KeyDown { key: Key, autorepeat: bool },
    KeyUp { key: Key },
    FlagsChanged,
    MouseMoved { at: Point },
    MouseDown { at: Point },
    MouseUp { at: Point },
    Scroll,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RawInputEvent {
    pub kind: RawInputKind,
    /// Monotonic event timestamp in nanoseconds (from the event itself).
    pub at_ns: u64,
    /// True when the event carries our synthetic-event tag.
    pub synthetic: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SovereigntyConfig {
    pub esc_window_ms: u64,
    pub yield_threshold_pt: f64,
    pub yield_window_ms: u64,
    pub yield_on_click: bool,
}

impl Default for SovereigntyConfig {
    fn default() -> Self {
        Self {
            esc_window_ms: 450,
            yield_threshold_pt: 25.0,
            yield_window_ms: 150,
            yield_on_click: true,
        }
    }
}

/// Two physical Esc presses within the window, with no other key pressed in
/// between. Autorepeat (holding Esc) does not count.
#[derive(Clone, Debug)]
pub struct EscDetector {
    window_ns: u64,
    last_press: Option<u64>,
}

impl EscDetector {
    pub fn new(window_ms: u64) -> Self {
        Self {
            // Saturating: a huge window means "any interval", not a wrapped small one.
            window_ns: window_ms.saturating_mul(1_000_000),
            last_press: None,
        }
    }

    pub fn on_event(&mut self, ev: &RawInputEvent) -> bool {
        if ev.synthetic {
            return false;
        }
        match ev.kind {
            RawInputKind::KeyDown {
                key: Key::Named(NamedKey::Escape),
                autorepeat: false,
            } => {
                if let Some(prev) = self.last_press
                    && ev.at_ns.saturating_sub(prev) <= self.window_ns
                {
                    self.last_press = None;
                    return true;
                }
                self.last_press = Some(ev.at_ns);
                false
            }
            RawInputKind::KeyDown {
                key: Key::Named(NamedKey::Escape),
                autorepeat: true,
            } => false,
            RawInputKind::KeyDown { .. } => {
                self.last_press = None;
                false
            }
            _ => false,
        }
    }
}

/// Net pointer displacement over a sliding window. Using net displacement
/// (not path length) makes back-and-forth jitter from a bumped desk harmless.
#[derive(Clone, Debug)]
pub struct MouseYieldDetector {
    threshold: f64,
    window_ns: u64,
    samples: VecDeque<(u64, Point)>,
}

impl MouseYieldDetector {
    pub fn new(threshold_pt: f64, window_ms: u64) -> Self {
        Self {
            threshold: threshold_pt,
            // Saturating: a huge window means "any interval", not a wrapped small one.
            window_ns: window_ms.saturating_mul(1_000_000),
            samples: VecDeque::new(),
        }
    }

    pub fn on_event(&mut self, ev: &RawInputEvent) -> bool {
        if ev.synthetic {
            return false;
        }
        let RawInputKind::MouseMoved { at } = ev.kind else {
            return false;
        };
        self.samples.push_back((ev.at_ns, at));
        while let Some((t, _)) = self.samples.front() {
            if ev.at_ns.saturating_sub(*t) > self.window_ns {
                self.samples.pop_front();
            } else {
                break;
            }
        }
        let max = self
            .samples
            .iter()
            .map(|(_, p)| p.distance(at))
            .fold(0.0, f64::max);
        if max > self.threshold {
            self.samples.clear();
            return true;
        }
        false
    }
}

/// Why execution stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbortCause {
    DoubleEscape,
    PanicHotkey,
    /// A protocol client asked to stop its batch.
    ClientRequest,
    /// The human took the pointer mid-drag; the agent let go.
    UserTookControl,
    /// The user spoke over the agent: a voice session stopped its batch
    /// to listen.
    BargeIn,
    Shutdown,
}

#[derive(Clone, Debug)]
pub struct KillRecord {
    pub cause: AbortCause,
    pub latching: bool,
    pub release: ReleaseReport,
    pub triggered_at: Instant,
}

/// Cancels running work and releases held input.
///
/// * [`KillSwitch::panic`] (human panic: Esc×2 / hotkey) **latches**: input
///   stays fused and agent-originated batches are refused until a human
///   re-arms via [`KillSwitch::rearm`].
/// * [`KillSwitch::cancel_current`] (a client stopping its own batch)
///   releases held input and cancels the batch but does not latch.
///
/// Either way the switch names its [`cause`](KillSwitch::cause) first,
/// before anything it does can be seen: whoever notices the latch, the
/// fuse, the release or the cancellation can ask why.
pub struct KillSwitch {
    input: Arc<SafeInput>,
    token: Mutex<CancellationToken>,
    /// Also serializes latching (fusing input) with re-arming: the switch is
    /// latched exactly while input is fused, one state that no interleaving
    /// of a stop and a re-arm can split.
    cause: Mutex<Option<AbortCause>>,
    last: Mutex<Option<KillRecord>>,
}

impl std::fmt::Debug for KillSwitch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KillSwitch")
            .field("latched", &self.is_latched())
            .finish_non_exhaustive()
    }
}

impl KillSwitch {
    pub fn new(input: Arc<SafeInput>) -> Arc<Self> {
        Arc::new(Self {
            input,
            token: Mutex::new(CancellationToken::new()),
            cause: Mutex::new(None),
            last: Mutex::new(None),
        })
    }

    /// Token for the batch about to run (a fresh one after each trigger).
    pub fn token(&self) -> CancellationToken {
        self.token.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Stopped by a human until a human re-arms: input is fused.
    pub fn is_latched(&self) -> bool {
        self.input.is_fused()
    }

    fn trigger(&self, cause: AbortCause, latching: bool) -> KillRecord {
        let triggered_at = Instant::now();
        // Why, before anything a runner can notice. A runner whose next
        // input meets the fuse stops there and then, and reports the cause
        // without waiting for the release below or the cancellation.
        {
            let mut why = self.cause.lock().unwrap_or_else(|e| e.into_inner());
            // A human's stop keeps its name until a human re-arms: a
            // client's abort landing on it does not rename it.
            if latching || !self.is_latched() {
                *why = Some(cause);
            }
            // Latch by fusing, under the lock a re-arm takes: a re-arm
            // lands wholly before this or wholly after.
            if latching {
                self.input.fuse();
            }
        }
        // Release next: physical safety does not wait for the runner. A
        // re-arm during the release finds the switch latched and input
        // fused, and leaves both clear.
        let release = self.input.release_held();
        // The whole record before the cancellation: whoever waits on the
        // token reads what was released.
        let record = KillRecord {
            cause,
            latching,
            release,
            triggered_at,
        };
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Some(record.clone());
        {
            let mut tok = self.token.lock().unwrap_or_else(|e| e.into_inner());
            tok.cancel();
            *tok = CancellationToken::new();
        }
        record
    }

    /// Human panic (Esc×2, panic hotkey): fuse input, release, cancel, latch.
    pub fn panic(&self, cause: AbortCause) -> KillRecord {
        self.trigger(cause, true)
    }

    /// Stop the current batch without latching.
    pub fn cancel_current(&self, cause: AbortCause) -> KillRecord {
        self.trigger(cause, false)
    }

    /// Human re-arm after a panic: input works again and the stop's cause
    /// is spent.
    pub fn rearm(&self) {
        let mut why = self.cause.lock().unwrap_or_else(|e| e.into_inner());
        self.input.rearm();
        *why = None;
    }

    /// What the latest trigger did: its own cause, and what it released.
    /// Complete before that trigger's cancellation.
    pub fn last_record(&self) -> Option<KillRecord> {
        self.last.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Why work was stopped. Named before the switch latches, fuses input,
    /// releases it or cancels anything, so whoever notices one of those
    /// can ask. A human's stop stays the cause until a human re-arms.
    pub fn cause(&self) -> Option<AbortCause> {
        *self.cause.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// After the user says to go on, the mouse has to be left alone for this
/// long first. The click that said so can be seen after it took effect
/// (X11), and the hand has yet to leave what it clicked.
const REST: Duration = Duration::from_millis(300);

/// Pause/resume handshake between the watchdog and the runner.
#[derive(Debug, Default)]
pub struct YieldControl {
    yielded: AtomicBool,
    resumed: Notify,
    /// When the user last used the mouse: before the agent took it, or
    /// since they said to go on.
    hand: Mutex<Option<tokio::time::Instant>>,
    uses: AtomicU64,
}

impl YieldControl {
    /// How often the user was seen to use the mouse. Where that is not what
    /// it was, they may have changed anything on the screen since.
    pub fn uses(&self) -> u64 {
        self.uses.load(Ordering::SeqCst)
    }

    fn count(&self) {
        self.uses.fetch_add(1, Ordering::SeqCst);
    }

    pub fn request_yield(&self) {
        self.count();
        *self.hand() = None;
        self.yielded.store(true, Ordering::SeqCst);
    }

    pub fn resume(&self) {
        self.count();
        *self.hand() = Some(tokio::time::Instant::now());
        self.yielded.store(false, Ordering::SeqCst);
        self.resumed.notify_waiters();
    }

    pub fn is_yielded(&self) -> bool {
        self.yielded.load(Ordering::SeqCst)
    }

    fn hand(&self) -> std::sync::MutexGuard<'_, Option<tokio::time::Instant>> {
        self.hand.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The user uses the mouse, which is not the agent's now, or has just
    /// answered a card with it.
    pub fn used(&self) {
        self.count();
        *self.hand() = Some(tokio::time::Instant::now());
    }

    /// When the user's hand will have rested, if not yet.
    fn rests_at(&self) -> Option<tokio::time::Instant> {
        let at = (*self.hand())? + REST;
        (at > tokio::time::Instant::now()).then_some(at)
    }

    /// The user uses the mouse, which the agent is about to use: is it a
    /// hand that had it before, or that just said to go on? Then it has yet
    /// to rest from now on.
    fn still_leaving(&self) -> bool {
        self.count();
        let leaving = self.rests_at().is_some();
        *self.hand() = leaving.then(tokio::time::Instant::now);
        leaving
    }

    /// Whether the mouse is the agent's to use now.
    pub fn is_free(&self) -> bool {
        !self.is_yielded() && self.rests_at().is_none()
    }

    /// Resolves once the mouse is free (immediately if it is now).
    pub async fn wait_resumed(&self) {
        loop {
            let notified = self.resumed.notified();
            if self.is_yielded() {
                notified.await;
                continue;
            }
            let Some(at) = self.rests_at() else { return };
            tokio::select! {
                _ = tokio::time::sleep_until(at) => {}
                _ = notified => {}
            }
        }
    }
}

/// What the watchdog decided for one event.
#[derive(Clone, Debug)]
pub enum SovereigntySignal {
    Abort(KillRecord),
    Yield,
    /// A single physical Esc: stop speaking now (barge-in). The second Esc
    /// of a pair is an [`Abort`](Self::Abort) instead, which hushes too.
    Hush,
}

/// The watchdog: owns the detectors; the platform tap calls
/// [`HumanSovereignty::on_event`] for every raw event.
pub struct HumanSovereignty {
    esc: EscDetector,
    mouse: MouseYieldDetector,
    cfg: SovereigntyConfig,
    kill: Arc<KillSwitch>,
    yield_ctl: Arc<YieldControl>,
    pointer_active: Arc<AtomicBool>,
}

impl HumanSovereignty {
    pub fn new(
        cfg: SovereigntyConfig,
        kill: Arc<KillSwitch>,
        yield_ctl: Arc<YieldControl>,
        pointer_active: Arc<AtomicBool>,
    ) -> Self {
        Self {
            esc: EscDetector::new(cfg.esc_window_ms),
            mouse: MouseYieldDetector::new(cfg.yield_threshold_pt, cfg.yield_window_ms),
            cfg,
            kill,
            yield_ctl,
            pointer_active,
        }
    }

    pub fn on_event(&mut self, ev: &RawInputEvent) -> Option<SovereigntySignal> {
        if self.esc.on_event(ev) {
            return Some(SovereigntySignal::Abort(
                self.kill.panic(AbortCause::DoubleEscape),
            ));
        }
        if !ev.synthetic
            && matches!(
                ev.kind,
                RawInputKind::KeyDown {
                    key: Key::Named(NamedKey::Escape),
                    autorepeat: false,
                }
            )
        {
            return Some(SovereigntySignal::Hush);
        }
        if !self.pointer_active.load(Ordering::SeqCst) || ev.synthetic {
            // Keep the detector warm but never yield when we are not driving
            // the pointer (background mode needs no handover).
            self.mouse.on_event(ev);
            let key = matches!(
                ev.kind,
                RawInputKind::KeyDown { .. }
                    | RawInputKind::KeyUp { .. }
                    | RawInputKind::FlagsChanged
            );
            if !ev.synthetic && !key {
                self.yield_ctl.used();
            }
            return None;
        }
        let clicked = self.cfg.yield_on_click && matches!(ev.kind, RawInputKind::MouseDown { .. });
        if (self.mouse.on_event(ev) || clicked)
            && !self.yield_ctl.is_yielded()
            && !self.yield_ctl.still_leaving()
        {
            self.yield_ctl.request_yield();
            return Some(SovereigntySignal::Yield);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::MouseButton;
    use crate::input::recording::RecordingInput;
    use crate::keys::{Modifier, Modifiers};
    use crate::platform::{KeyDest, MouseEvent, MouseEventKind, PlatformInput, PlatformResult};
    use proptest::prelude::*;

    fn key(k: Key, t_ms: u64, synthetic: bool) -> RawInputEvent {
        RawInputEvent {
            kind: RawInputKind::KeyDown {
                key: k,
                autorepeat: false,
            },
            at_ns: t_ms * 1_000_000,
            synthetic,
        }
    }
    const ESC: Key = Key::Named(NamedKey::Escape);

    #[test]
    fn a_single_physical_esc_hushes_and_the_second_aborts() {
        let (_rec, _input, kill, yield_ctl, pointer) = rig();
        let mut hs = HumanSovereignty::new(SovereigntyConfig::default(), kill, yield_ctl, pointer);
        assert!(matches!(
            hs.on_event(&key(ESC, 0, false)),
            Some(SovereigntySignal::Hush)
        ));
        assert!(matches!(
            hs.on_event(&key(ESC, 100, false)),
            Some(SovereigntySignal::Abort(_))
        ));
        // The agent's own Escs and autorepeat never hush.
        assert!(hs.on_event(&key(ESC, 5_000, true)).is_none());
        let held = RawInputEvent {
            kind: RawInputKind::KeyDown {
                key: ESC,
                autorepeat: true,
            },
            at_ns: 6_000_000_000,
            synthetic: false,
        };
        assert!(hs.on_event(&held).is_none());
    }

    #[test]
    fn double_escape_rules() {
        let mut d = EscDetector::new(450);
        assert!(!d.on_event(&key(ESC, 0, false)));
        assert!(d.on_event(&key(ESC, 300, false)));
        // Too slow.
        let mut d = EscDetector::new(450);
        d.on_event(&key(ESC, 0, false));
        assert!(!d.on_event(&key(ESC, 600, false)));
        // Synthetic Escs never count (the agent cannot abort itself nor be
        // aborted by its own key presses).
        let mut d = EscDetector::new(450);
        d.on_event(&key(ESC, 0, true));
        assert!(!d.on_event(&key(ESC, 10, true)));
        // Another key in between resets.
        let mut d = EscDetector::new(450);
        d.on_event(&key(ESC, 0, false));
        d.on_event(&key(Key::Char('a'), 50, false));
        assert!(!d.on_event(&key(ESC, 100, false)));
        // Holding Esc (autorepeat) is not a double press.
        let mut d = EscDetector::new(450);
        d.on_event(&key(ESC, 0, false));
        let rep = RawInputEvent {
            kind: RawInputKind::KeyDown {
                key: ESC,
                autorepeat: true,
            },
            at_ns: 50_000_000,
            synthetic: false,
        };
        assert!(!d.on_event(&rep));
    }

    fn mv(x: f64, y: f64, t_ms: u64) -> RawInputEvent {
        RawInputEvent {
            kind: RawInputKind::MouseMoved {
                at: Point::new(x, y),
            },
            at_ns: t_ms * 1_000_000,
            synthetic: false,
        }
    }

    #[test]
    fn mouse_yield_ignores_nudges() {
        let mut d = MouseYieldDetector::new(25.0, 150);
        // Jitter back and forth by 10 pt for a second: never yields.
        for i in 0..100 {
            let x = if i % 2 == 0 { 100.0 } else { 110.0 };
            assert!(!d.on_event(&mv(x, 100.0, i * 10)));
        }
        // A slow drift of 30 pt over 3 s (well outside the window): no yield.
        let mut d = MouseYieldDetector::new(25.0, 150);
        for i in 0..300 {
            assert!(!d.on_event(&mv(
                100.0 + f64::from(i) * 0.1,
                100.0,
                10_000 + u64::from(i as u32) * 10
            )));
        }
        // A deliberate 40 pt move within 80 ms yields.
        let mut d = MouseYieldDetector::new(25.0, 150);
        d.on_event(&mv(0.0, 0.0, 0));
        d.on_event(&mv(20.0, 0.0, 40));
        assert!(d.on_event(&mv(40.0, 0.0, 80)));
    }

    #[test]
    fn a_huge_window_saturates_instead_of_wrapping() {
        // 2^64 / 1e6 ms: the product wrapped to a few nanoseconds, so a
        // second press 100 ms later fell outside a "forever" window.
        let window_ms = u64::MAX / 1_000_000 + 1;
        let mut esc = EscDetector::new(window_ms);
        assert!(!esc.on_event(&key(ESC, 0, false)));
        assert!(esc.on_event(&key(ESC, 100, false)));
        let mut d = MouseYieldDetector::new(25.0, window_ms);
        d.on_event(&mv(0.0, 0.0, 0));
        assert!(d.on_event(&mv(40.0, 0.0, 10_000)));
    }

    type Rig = (
        Arc<RecordingInput>,
        Arc<SafeInput>,
        Arc<KillSwitch>,
        Arc<YieldControl>,
        Arc<AtomicBool>,
    );

    #[test]
    fn the_guarded_tap_kills_synchronously_and_ignores_synthetic_input() {
        use crate::firewall::Firewall;
        use crate::gate::DenyAllGate;
        use crate::platform::UnsupportedPlatform;
        use crate::runner::{Engine, EngineConfig, EngineParts};
        use crate::snapshot::ElementSource;

        let rec = Arc::new(RecordingInput::default());
        let engine = Engine::new(EngineParts {
            primary: Arc::new(UnsupportedPlatform { platform: "test" }),
            primary_source: ElementSource::Ax,
            extra: Vec::new(),
            input: rec.clone(),
            overlay: None,
            audio: None,
            capture: None,
            tools: None,
            grounder: None,
            decisions: None,
            gate: Arc::new(DenyAllGate),
            firewall: Firewall::default(),
            config: EngineConfig::default(),
        });
        let guard = engine.guard_physical_input().unwrap();
        let alt = Key::Modifier(Modifier::Alt);
        engine.input().key_down(alt, KeyDest::Hid).unwrap();

        // The agent's own Escs (tagged synthetic) never trip the switch.
        assert!(rec.inject(&key(ESC, 0, true)));
        assert!(rec.inject(&key(ESC, 100, true)));
        assert!(!engine.kill_switch().is_latched());
        assert_eq!(rec.os_held_keys(), vec![alt]);

        // The human's Esc×2: by the time the tap callback for the second
        // Esc returns, everything is released, input is fused and the
        // switch is latched.
        assert!(rec.inject(&key(ESC, 1_000, false)));
        assert!(rec.inject(&key(ESC, 1_200, false)));
        assert!(rec.os_held_keys().is_empty());
        assert!(engine.input().is_fused());
        assert!(engine.kill_switch().is_latched());
        assert_eq!(
            engine.kill_switch().last_record().map(|r| r.cause),
            Some(AbortCause::DoubleEscape)
        );
        // Dropping the guard removes the tap.
        drop(guard);
        assert!(!rec.inject(&key(ESC, 2_000, false)));
    }

    #[test]
    fn a_cancelled_runner_always_finds_the_cause() {
        // Whoever observes the cancellation must already be able to read
        // why it happened (the runner reports it as the abort cause).
        for _ in 0..2_000 {
            let (_, _, kill, _, _) = rig();
            let token = kill.token();
            let k = kill.clone();
            let observer = std::thread::spawn(move || {
                while !token.is_cancelled() {
                    std::hint::spin_loop();
                }
                k.last_record().map(|r| r.cause)
            });
            kill.panic(AbortCause::DoubleEscape);
            assert_eq!(observer.join().unwrap(), Some(AbortCause::DoubleEscape));
        }
    }

    /// Input whose release of a held button waits at a gate: it stops the
    /// kill switch part-way through firing, with the fuse out.
    struct GatedRelease {
        rec: RecordingInput,
        releasing: std::sync::mpsc::Sender<()>,
        gate: Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl PlatformInput for GatedRelease {
        fn post_key(&self, key: Key, down: bool, dest: KeyDest) -> PlatformResult<()> {
            self.rec.post_key(key, down, dest)
        }
        fn post_text(&self, text: &str, dest: KeyDest) -> PlatformResult<()> {
            self.rec.post_text(text, dest)
        }
        fn post_mouse(&self, ev: MouseEvent) -> PlatformResult<()> {
            if matches!(ev.kind, MouseEventKind::Up(_)) {
                let _ = self.releasing.send(());
                let _ = self.gate.lock().unwrap().recv();
            }
            self.rec.post_mouse(ev)
        }
        fn post_scroll(&self, at: Point, dx: i32, dy: i32) -> PlatformResult<()> {
            self.rec.post_scroll(at, dx, dy)
        }
        fn cursor_position(&self) -> PlatformResult<Point> {
            self.rec.cursor_position()
        }
    }

    #[test]
    fn whoever_meets_the_fuse_finds_the_cause() {
        // The switch fuses input before it releases what is held, and a
        // runner whose next input meets the fuse reports the cause there
        // and then, without waiting for the release or the cancellation.
        // So the cause is known from the moment the fuse is out.
        let (releasing, began) = std::sync::mpsc::channel();
        let (open, gate) = std::sync::mpsc::channel();
        let input = Arc::new(SafeInput::new(Arc::new(GatedRelease {
            rec: RecordingInput::default(),
            releasing,
            gate: Mutex::new(gate),
        })));
        let kill = KillSwitch::new(input.clone());
        input
            .mouse_down(
                MouseButton::Left,
                Point::new(10.0, 10.0),
                1,
                Modifiers::NONE,
            )
            .unwrap();
        let token = kill.token();
        let k = kill.clone();
        let firing = std::thread::spawn(move || k.panic(AbortCause::DoubleEscape));
        began
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the switch began to release the button");
        // Part-way: fused and latched, nothing cancelled yet, cause known.
        assert!(input.is_fused() && kill.is_latched());
        assert!(!token.is_cancelled());
        assert_eq!(kill.cause(), Some(AbortCause::DoubleEscape));
        open.send(()).unwrap();
        let record = firing.join().unwrap();
        assert_eq!(record.cause, AbortCause::DoubleEscape);
        assert_eq!(record.release.buttons.len(), 1);
        assert!(token.is_cancelled());
    }

    #[test]
    fn a_rearm_during_a_stops_release_leaves_one_consistent_state() {
        // Before, the switch latched and then fused input in two steps: a
        // re-arm between them left it unlatched with input fused, a wedge
        // that the UI's "re-arm if latched" never cleared. Now the latch is
        // the fuse, set and cleared under one lock.
        let (releasing, began) = std::sync::mpsc::channel();
        let (open, gate) = std::sync::mpsc::channel();
        let input = Arc::new(SafeInput::new(Arc::new(GatedRelease {
            rec: RecordingInput::default(),
            releasing,
            gate: Mutex::new(gate),
        })));
        let kill = KillSwitch::new(input.clone());
        input
            .mouse_down(MouseButton::Left, Point::new(1.0, 1.0), 1, Modifiers::NONE)
            .unwrap();
        let k = kill.clone();
        let firing = std::thread::spawn(move || k.panic(AbortCause::DoubleEscape));
        began
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the switch began to release the button");
        assert!(kill.is_latched() && input.is_fused());
        // The human re-arms while the release is still under way: it does
        // not wait for the release, and it takes effect.
        kill.rearm();
        assert!(!kill.is_latched() && !input.is_fused());
        assert_eq!(kill.cause(), None, "the stop's cause is spent");
        open.send(()).unwrap();
        let record = firing.join().unwrap();
        assert_eq!(record.release.buttons.len(), 1);
        // The finished release did not fuse input again behind the re-arm.
        assert!(!kill.is_latched() && !input.is_fused());
        assert!(input.key_down(Key::Char('x'), KeyDest::Hid).is_ok());
        // And whatever fuses input latches the switch: one state.
        input.emergency_release();
        assert!(kill.is_latched());
        kill.rearm();
        assert!(!input.is_fused());
    }

    #[test]
    fn a_clients_abort_does_not_rename_a_humans_stop() {
        let (_, _, kill, _, _) = rig();
        assert_eq!(kill.cause(), None);
        kill.panic(AbortCause::DoubleEscape);
        kill.cancel_current(AbortCause::ClientRequest);
        assert_eq!(kill.cause(), Some(AbortCause::DoubleEscape));
        // The record is the latest trigger's own.
        assert_eq!(
            kill.last_record().map(|r| r.cause),
            Some(AbortCause::ClientRequest)
        );
        // Once a human has re-armed, a client's abort is its own cause.
        kill.rearm();
        kill.cancel_current(AbortCause::ClientRequest);
        assert_eq!(kill.cause(), Some(AbortCause::ClientRequest));
        kill.panic(AbortCause::PanicHotkey);
        assert_eq!(kill.cause(), Some(AbortCause::PanicHotkey));
    }

    fn rig() -> Rig {
        let rec = Arc::new(RecordingInput::default());
        let input = Arc::new(SafeInput::new(rec.clone()));
        let kill = KillSwitch::new(input.clone());
        (
            rec,
            input,
            kill,
            Arc::new(YieldControl::default()),
            Arc::new(AtomicBool::new(true)),
        )
    }

    /// Is this a shared CI runner (`CI` set, as GitHub Actions does)? Its
    /// virtual machines can take a thread off its core for milliseconds at
    /// a time, so a wall-clock budget is held only on a real machine.
    fn on_shared_runner() -> bool {
        std::env::var("CI").is_ok_and(|v| !matches!(v.trim(), "" | "0" | "false"))
    }

    #[test]
    fn double_escape_releases_modifiers_within_budget() {
        let (rec, input, kill, y, p) = rig();
        input
            .key_down(Key::Modifier(Modifier::Command), KeyDest::Hid)
            .unwrap();
        input
            .key_down(Key::Modifier(Modifier::Alt), KeyDest::Hid)
            .unwrap();
        let token = kill.token();
        let mut hs = HumanSovereignty::new(SovereigntyConfig::default(), kill.clone(), y, p);
        // The first Esc only hushes speech; nothing is released yet.
        assert!(matches!(
            hs.on_event(&key(ESC, 0, false)),
            Some(SovereigntySignal::Hush)
        ));
        assert!(!kill.is_latched());
        let t0 = Instant::now();
        let Some(SovereigntySignal::Abort(rec_)) = hs.on_event(&key(ESC, 120, false)) else {
            panic!("no abort")
        };
        let elapsed = t0.elapsed();
        // Released by the time the Esc's handling returns, on every machine
        // (checked below); in under 5 ms on a real one.
        if on_shared_runner() {
            println!(
                "  (released in {elapsed:?}: the 5 ms budget is held on a real machine, not on a \
                 shared CI runner)"
            );
        } else {
            assert!(elapsed.as_micros() < 5_000, "kill switch took {elapsed:?}");
        }
        assert_eq!(rec_.release.keys.len(), 2);
        assert!(rec.os_held_keys().is_empty());
        assert!(token.is_cancelled());
        assert!(kill.is_latched());
        assert!(input.key_down(Key::Char('x'), KeyDest::Hid).is_err());
        kill.rearm();
        assert!(!kill.is_latched());
        assert!(
            !kill.token().is_cancelled(),
            "a fresh token after the trigger"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn yield_only_while_driving_the_pointer() {
        let (_rec, _input, kill, y, p) = rig();
        let mut hs =
            HumanSovereignty::new(SovereigntyConfig::default(), kill, y.clone(), p.clone());
        p.store(false, Ordering::SeqCst);
        hs.on_event(&mv(0.0, 0.0, 0));
        assert!(hs.on_event(&mv(100.0, 0.0, 20)).is_none());
        assert!(!y.is_yielded());
        tokio::time::advance(REST).await;
        p.store(true, Ordering::SeqCst);
        hs.on_event(&mv(0.0, 0.0, 1000));
        assert!(matches!(
            hs.on_event(&mv(100.0, 0.0, 1020)),
            Some(SovereigntySignal::Yield)
        ));
        assert!(y.is_yielded());
        y.resume();
        assert!(!y.is_yielded());
        tokio::time::advance(REST).await;
        // A physical click also yields.
        let click = RawInputEvent {
            kind: RawInputKind::MouseDown {
                at: Point::new(1.0, 1.0),
            },
            at_ns: 2_000_000_000,
            synthetic: false,
        };
        assert!(matches!(
            hs.on_event(&click),
            Some(SovereigntySignal::Yield)
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn wait_resumed_wakes_on_resume() {
        let y = Arc::new(YieldControl::default());
        assert!(y.is_free());
        y.request_yield();
        let y2 = y.clone();
        let h = tokio::spawn(async move { y2.wait_resumed().await });
        tokio::task::yield_now().await;
        assert!(!h.is_finished());
        y.resume();
        h.await.unwrap();
        assert!(y.is_free());
    }

    /// The click that says to go on, and the hand's way off the button, are
    /// no reason to pause again; the agent waits for them to be over.
    #[tokio::test(start_paused = true)]
    async fn the_hand_that_says_to_go_on_may_leave_the_mouse() {
        let (_rec, _input, kill, y, p) = rig();
        p.store(true, Ordering::SeqCst);
        let mut hs = HumanSovereignty::new(SovereigntyConfig::default(), kill, y.clone(), p);
        hs.on_event(&mv(0.0, 0.0, 0));
        assert!(hs.on_event(&mv(100.0, 0.0, 20)).is_some());
        let y2 = y.clone();
        let gone_on = tokio::spawn(async move { y2.wait_resumed().await });
        y.resume();
        let click = RawInputEvent {
            kind: RawInputKind::MouseDown {
                at: Point::new(100.0, 0.0),
            },
            at_ns: 1_000_000_000,
            synthetic: false,
        };
        assert!(hs.on_event(&click).is_none());
        for i in 1..=8u32 {
            tokio::time::advance(Duration::from_millis(100)).await;
            let at = 1_000 + u64::from(i) * 100;
            assert!(hs.on_event(&mv(f64::from(i) * 60.0, 0.0, at)).is_none());
            tokio::task::yield_now().await;
            assert!(!y.is_yielded() && !y.is_free() && !gone_on.is_finished());
        }
        tokio::time::advance(REST).await;
        gone_on.await.unwrap();
        assert!(y.is_free());
        // The next time it is the user who wants the mouse.
        hs.on_event(&mv(0.0, 0.0, 9_000));
        assert!(hs.on_event(&mv(100.0, 0.0, 9_020)).is_some());
        assert!(y.is_yielded());
    }

    /// The agent does not take the mouse out of a moving hand: it waits
    /// until the mouse has been left alone.
    #[tokio::test(start_paused = true)]
    async fn the_mouse_is_taken_only_once_it_rests() {
        let (_rec, _input, kill, y, p) = rig();
        p.store(false, Ordering::SeqCst);
        let mut hs =
            HumanSovereignty::new(SovereigntyConfig::default(), kill, y.clone(), p.clone());
        // Keys are not the mouse.
        hs.on_event(&key(Key::Char('a'), 0, false));
        assert!(y.is_free());
        hs.on_event(&mv(0.0, 0.0, 0));
        assert!(!y.is_free());
        // The agent needs it now, and the user goes on.
        p.store(true, Ordering::SeqCst);
        let y2 = y.clone();
        let taken = tokio::spawn(async move { y2.wait_resumed().await });
        for i in 1..=5u32 {
            tokio::time::advance(Duration::from_millis(100)).await;
            let at = u64::from(i) * 100;
            assert!(hs.on_event(&mv(f64::from(i) * 60.0, 0.0, at)).is_none());
            tokio::task::yield_now().await;
            assert!(!y.is_yielded() && !taken.is_finished());
        }
        tokio::time::advance(REST).await;
        taken.await.unwrap();
        assert!(y.is_free());
    }

    proptest! {
        /// No sequence of synthetic events can trigger the kill switch or a
        /// yield, and a physical Esc pair always does (within the window).
        #[test]
        fn synthetic_events_never_trigger(
            events in proptest::collection::vec((0u8..4, 0u64..2_000, -500.0f64..500.0, -500.0f64..500.0), 0..200),
        ) {
            let (_rec, _input, kill, y, p) = rig();
            let mut hs = HumanSovereignty::new(SovereigntyConfig::default(), kill.clone(), y.clone(), p);
            let mut t = 0u64;
            for (k, dt, x, yy) in events {
                t += dt;
                let kind = match k {
                    0 => RawInputKind::KeyDown { key: ESC, autorepeat: false },
                    1 => RawInputKind::MouseMoved { at: Point::new(x, yy) },
                    2 => RawInputKind::MouseDown { at: Point::new(x, yy) },
                    _ => RawInputKind::KeyUp { key: ESC },
                };
                let ev = RawInputEvent { kind, at_ns: t * 1_000_000, synthetic: true };
                prop_assert!(hs.on_event(&ev).is_none());
            }
            prop_assert!(!kill.is_latched());
            prop_assert!(!y.is_yielded());
            let t0 = t + 10_000;
            prop_assert!(matches!(hs.on_event(&key(ESC, t0, false)), Some(SovereigntySignal::Hush)));
            prop_assert!(!kill.is_latched());
            prop_assert!(matches!(hs.on_event(&key(ESC, t0 + 200, false)), Some(SovereigntySignal::Abort(_))));
        }
    }
}

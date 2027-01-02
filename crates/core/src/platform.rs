//! Cross-OS platform traits.
//!
//! The core never calls an OS API directly. Each backend crate
//! (`deskmage-platform-macos`, `-win`, `-linux`) and the browser bridge
//! (`deskmage-cdp`) implements these traits; the offline benchmark implements
//! them over a simulated desktop. A capability a backend does not have is
//! reported as [`PlatformError::Unsupported`], never faked.
//!
//! * [`PlatformAccessibility`] — semantic element trees (AX / UIA / AT-SPI2,
//!   or a browser's DOM/a11y tree over CDP), background element actions,
//!   live re-reads for dispatch-time validation, and workspace operations.
//! * [`PlatformInput`] — synthetic keyboard/mouse posting (system-wide or to
//!   one process) and the physical-input watchdog tap.
//! * [`PlatformCapture`] — low-res luma frame stream for dirty-rect gating,
//!   masked screenshots, on-device OCR.
//! * [`PlatformAudio`] — echo-cancelled microphone capture, the model's
//!   speech played through the same voice-processing unit, output mute.
//! * [`PlatformOverlay`] — click-through overlay (pill, companion cursor,
//!   highlights, review card).

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::action::MouseButton;
use crate::audio::PlaybackReader;
use crate::events::EventRouter;
use crate::geometry::{DisplayInfo, Point, Rect};
use crate::keys::{Key, KeyCombo, Modifier, Modifiers};
use crate::menus::MenuLook;
use crate::privacy::{MaskedFrame, SecureFieldMask};
use crate::snapshot::{AppContext, NativeHandle, RawSnapshot, Role};
use crate::sovereignty::RawInputEvent;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PlatformError {
    #[error("permission missing: {0}")]
    PermissionDenied(String),
    #[error("not supported by this backend: {0}")]
    Unsupported(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("element is gone")]
    ElementGone,
    #[error("operation timed out: {0}")]
    Timeout(String),
    /// This app was opened only a moment ago, and answers nothing yet. It is
    /// worth another look soon.
    #[error("{0} is still starting")]
    Starting(String),
    /// By this app. Another window can be in front and still get no keys.
    #[error("{0} keeps the keyboard, as an app with an open menu does: close it first (Escape)")]
    KeyboardHeld(String),
    #[error("the screen is locked: unlock it first")]
    Locked,
    /// Wayland tells no app where a window is, nor what covers it: a click
    /// there would be blind.
    #[error("nobody can tell what is at that place of the screen")]
    Blind,
    /// The pointer cannot go there: at the nearest edge, where the system would
    /// put it instead, is something else.
    #[error("({x}, {y}) is on none of the screens")]
    OffScreen { x: i32, y: i32 },
    /// A field takes no such value: what it does take. Small models are told
    /// it word for word, so nothing that an app says belongs in it.
    #[error("{0}")]
    NotTaken(String),
    /// A list has no entry of that name. The error names those that it has.
    #[error("no entry of the list is called {value:?}{}", it_has(.choices))]
    NoSuchChoice { value: String, choices: Vec<String> },
    /// It has yet to read keys that were pressed before. Nothing was pressed
    /// now: try again after [`PlatformInput::caught_up`].
    #[error("the app in front does not keep up with what is typed")]
    Behind,
    #[error("backend error: {0}")]
    Backend(String),
}

fn it_has(choices: &[String]) -> String {
    /// Of a list of all countries, not each one.
    const NAMED: usize = 40;
    let named: Vec<String> = choices
        .iter()
        .take(NAMED)
        .map(|c| format!("{c:?}"))
        .collect();
    match choices.len() {
        0 => String::new(),
        n if n > NAMED => format!("; it has {} and {} more", named.join(", "), n - NAMED),
        _ => format!("; it has {}", named.join(", ")),
    }
}

impl PlatformError {
    pub fn unsupported(what: impl Into<String>) -> Self {
        PlatformError::Unsupported(what.into())
    }

    #[allow(clippy::cast_possible_truncation)]
    pub fn off_screen(at: Point) -> Self {
        PlatformError::OffScreen {
            x: at.x.round() as i32,
            y: at.y.round() as i32,
        }
    }
}

/// Is `at` on one of the `screens`, for [`PlatformInput::reaches`]? Where nobody
/// knows of any, that is no reason to refuse it.
pub fn on_a_screen(screens: &[Rect], at: Point) -> PlatformResult<()> {
    match screens.is_empty() || screens.iter().any(|s| s.contains(at)) {
        true => Ok(()),
        false => Err(PlatformError::off_screen(at)),
    }
}

pub type PlatformResult<T> = Result<T, PlatformError>;
/// Boxed future returned by async platform methods (object-safe traits).
pub type PlatformFuture<'a, T> = Pin<Box<dyn Future<Output = PlatformResult<T>> + Send + 'a>>;

/// Where synthetic keyboard input goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyDest {
    /// System-wide HID stream (the frontmost app receives it).
    Hid,
    /// Directly to one process, without activating it (background mode).
    Pid(i32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseEventKind {
    Move,
    Down(MouseButton),
    Up(MouseButton),
    Drag(MouseButton),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MouseEvent {
    pub kind: MouseEventKind,
    pub at: Point,
    pub click_count: u8,
    pub modifiers: Modifiers,
}

/// Stops a stream/tap/observer when dropped.
pub struct StreamHandle(Option<Box<dyn FnOnce() + Send>>);

impl StreamHandle {
    pub fn new(stop: impl FnOnce() + Send + 'static) -> Self {
        Self(Some(Box::new(stop)))
    }

    /// A handle with nothing to stop.
    pub fn noop() -> Self {
        Self(None)
    }

    pub fn stop(mut self) {
        if let Some(f) = self.0.take() {
            f();
        }
    }
}

impl Drop for StreamHandle {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f();
        }
    }
}

impl fmt::Debug for StreamHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("StreamHandle")
    }
}

/// Live facts about one element, read at dispatch time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LiveElement {
    pub role: Role,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    pub frame: Rect,
    /// `frame` is a place on the screen. Not so where the desktop does not
    /// tell where a window is (Wayland): it is one in the window then. The
    /// engine sends the pointer to no such element.
    #[serde(default = "yes", skip_serializing_if = "Clone::clone")]
    pub placed: bool,
    pub enabled: bool,
    pub focused: bool,
    pub secure: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_label: Option<String>,
    /// Web only: `autocomplete` attribute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autocomplete: Option<String>,
    /// `<input type>`, as DevTools tells it. The other ways to a page tell only
    /// of "number", and Linux does of such a box in any app.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_type: Option<String>,
    /// Text has to be typed here. The pages of Safari and of Chromium on a
    /// Mac say that they took one that is put in at the cursor
    /// ([`ElementOp::InsertText`]), and drop it. Some editors of pages in
    /// Firefox lose their cursor once they are emptied for somebody.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_keys: bool,
    pub identity: u64,
    pub handle: NativeHandle,
    pub app: AppContext,
}

fn yes() -> bool {
    true
}

impl LiveElement {
    /// Does it take a number, and no other text?
    pub fn takes_a_number(&self) -> bool {
        let spins = matches!(&self.role, Role::Other(r) if r == "spinbutton");
        spins || self.role.is_number_box() || self.input_type.as_deref() == Some("number")
    }

    pub fn firewall_info(&self) -> crate::firewall::ElementInfo {
        crate::firewall::ElementInfo {
            role: self.role.clone(),
            label: self.label.clone(),
            secure: self.secure,
            parent_label: self.parent_label.clone(),
            autocomplete: self.autocomplete.clone(),
            input_type: self.input_type.clone(),
            recognized: None,
            described: None,
        }
    }
}

/// An element among those that hold each other
/// ([`PlatformAccessibility::holders`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Holder {
    pub handle: NativeHandle,
    pub identity: u64,
    pub role: Role,
}

/// Semantic element operations (no pointer, no focus stealing).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ElementOp {
    /// `AXPress` / DOM click. In a list: select.
    Press,
    /// Open it, as a double-click does.
    Open,
    /// Show its context menu, as a right-click does.
    ShowMenu,
    /// Give keyboard focus to the element.
    Focus,
    /// Replace the value (`AXValue` / DOM value + input events).
    SetValue(String),
    /// Insert text at the element's caret (`AXSelectedText` / `Input.insertText`).
    InsertText(String),
    /// Scroll the element's scroll container (`dy > 0` down, `dx > 0`
    /// right, as in the DOM).
    ScrollBy { dx: i32, dy: i32 },
    /// Bring the element's window to the front.
    Raise,
}

/// What to observe.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ObserveScope {
    /// Specific process; `None` = the frontmost application.
    pub pid: Option<i32>,
    /// Maximum tree depth to walk.
    pub max_depth: Option<u32>,
    /// Only on-screen (visible) elements.
    pub visible_only: bool,
    /// Also these commands of the app's closed menus, put last
    /// ([`crate::menus`]). A backend without such menus leaves it.
    pub menus: Option<MenuLook>,
    /// While a browser in front does not tell of its page yet, answer that
    /// it is [`PlatformError::Starting`]. A backend that cannot know leaves
    /// it.
    pub with_page: bool,
}

/// How far a slider goes, and where it stands, as numbers. Its value may say
/// that in words: "20 mg".
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SliderRange {
    /// The least and the most that it takes.
    pub from: f64,
    pub to: f64,
    /// `None`: it does not tell.
    pub at: Option<f64>,
}

/// What may have come of a text that an empty field took through
/// accessibility.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Taken {
    /// Its page has heard of it, or there is none.
    #[default]
    Heard,
    /// It shows the text, and its page knows nothing of it, if it is an
    /// editor. That can be told once there is a text in it.
    MayBeUnheard,
    /// Or it has put back what it did not do itself, as some editors do. (A
    /// box of one line that is empty again has given the text to its page.)
    MayBeUndone,
}

/// Semantic tree backend: OS accessibility, browser CDP, or the simulator.
pub trait PlatformAccessibility: Send + Sync {
    /// Human-readable backend name ("macos-ax", "cdp", "sim").
    fn name(&self) -> &'static str;

    /// Walk the element tree(s) in scope.
    fn snapshot<'a>(&'a self, scope: &'a ObserveScope) -> PlatformFuture<'a, Vec<RawSnapshot>>;

    /// Re-read one element now.
    fn read_live(&self, handle: NativeHandle) -> PlatformFuture<'_, LiveElement>;

    /// The same for a box that did not say whether it is on, and has to be
    /// known. A backend may have the app tell more for that, which takes a
    /// moment.
    fn read_box(&self, handle: NativeHandle) -> PlatformFuture<'_, LiveElement> {
        self.read_live(handle)
    }

    /// Perform a semantic operation on an element.
    fn perform(&self, handle: NativeHandle, op: ElementOp) -> PlatformFuture<'_, ()>;

    /// Whether the element offers `op`: asked before a step that could also
    /// be done with the pointer. A backend that cannot say so beforehand
    /// says yes, and [`Self::perform`] is `Unsupported` then.
    fn offers<'a>(&'a self, _handle: NativeHandle, _op: &'a ElementOp) -> PlatformFuture<'a, bool> {
        Box::pin(async { Ok(true) })
    }

    /// The names of what can be chosen in this list, if it tells that while
    /// it is closed.
    fn entries(&self, _handle: NativeHandle) -> PlatformFuture<'_, Option<Vec<String>>> {
        Box::pin(async { Ok(None) })
    }

    /// How far a slider goes, and where it stands. `None`: it does not tell.
    fn range(&self, _handle: NativeHandle) -> PlatformFuture<'_, Option<SliderRange>> {
        Box::pin(async { Ok(None) })
    }

    /// What may have come of a text that this field took through
    /// [`ElementOp::SetValue`] while it was empty.
    fn taken(&self, _handle: NativeHandle) -> PlatformFuture<'_, Taken> {
        Box::pin(async { Ok(Taken::Heard) })
    }

    /// How far the app that this is in goes for one click of the wheel, in
    /// pixels as it draws them. `None`: that is not known.
    fn wheel_goes(&self, _handle: NativeHandle) -> PlatformFuture<'_, Option<f64>> {
        Box::pin(async { Ok(None) })
    }

    /// Does this text field in a page show at once what a key does to it, as
    /// those of the browser do? An editor that the page made may draw a new
    /// line a moment later, and what is typed before that goes astray. `false`,
    /// also if nobody can tell.
    fn draws_at_once(&self, _handle: NativeHandle) -> PlatformFuture<'_, bool> {
        Box::pin(async { Ok(false) })
    }

    /// The entry that a list chooses for `value` without being opened, by its
    /// name: one in a page that is asked over DevTools, which may also have
    /// another word for it. `None`: it is no such list, or has none for that.
    fn entry_for<'a>(
        &'a self,
        _handle: NativeHandle,
        _value: &'a str,
    ) -> PlatformFuture<'a, Option<String>> {
        Box::pin(async { Ok(None) })
    }

    /// Whether the element's app may read a field only when the focus comes
    /// to it or leaves it, as GNOME's Calendar does with a date. Text that is
    /// put in through accessibility does not move the focus, and neither does
    /// a button that is pressed through it: the app would show the new text
    /// and go on with the old one. No, also where a click on the element would
    /// not move the focus, as it only closes a pop-over that is open elsewhere.
    fn reads_on_leaving(&self, _handle: NativeHandle) -> PlatformFuture<'_, bool> {
        Box::pin(async { Ok(false) })
    }

    /// Whether apps keep commands in menus that no window shows, for
    /// [`ObserveScope::menus`] to ask for. Pressed, they do their work and
    /// the menu stays closed; their frame is empty.
    fn has_closed_menus(&self) -> bool {
        false
    }

    /// How long an app is left alone after a text was changed in it, before a
    /// shortcut or a press. AppKit looks at the file of a document when that
    /// is changed for the first time, on macOS 26 and later for a moment longer
    /// than the change takes. A command to save that comes before it is done
    /// waits for it, and it for the command: the app stands still for good.
    fn change_rests(&self) -> std::time::Duration {
        std::time::Duration::ZERO
    }

    /// How long after a key the same one is lost to the app in front. KDE's
    /// calculator shows for a moment that the button of a digit is down.
    fn key_rests(&self) -> PlatformFuture<'_, std::time::Duration> {
        Box::pin(async { Ok(std::time::Duration::ZERO) })
    }

    /// Whether Alt and a letter press the button that has this letter
    /// underlined (Linux and Windows).
    fn has_access_keys(&self) -> bool {
        false
    }

    /// The focused element of the frontmost app, if any.
    fn focused(&self) -> PlatformFuture<'_, Option<LiveElement>>;

    /// The button that Return presses although the focus is elsewhere, on
    /// `near`: the default button of its dialog, or of its form on a page.
    /// With nothing in focus, that of the focused window of the app `pid`.
    /// `None` also where the app does not tell.
    fn default_button(
        &self,
        _near: Option<NativeHandle>,
        _pid: Option<i32>,
    ) -> PlatformFuture<'_, Option<LiveElement>> {
        Box::pin(async { Ok(None) })
    }

    /// The element under a point, a place as the frames of its elements
    /// are. `None`: none that is known. [`PlatformError::Blind`]: there may
    /// be one, and it cannot be told.
    fn hit_test(&self, at: Point) -> PlatformFuture<'_, Option<LiveElement>>;

    /// The element, then what holds it in its app's own tree, from the
    /// inside out, up to its window. A click with the pointer goes to what
    /// is on top at its place: this tells whether that is the target, or
    /// something of its app that lies over it ([`crate::under`]).
    fn holders(&self, _handle: NativeHandle) -> PlatformFuture<'_, Vec<Holder>> {
        Box::pin(async move {
            Err(PlatformError::unsupported(format!(
                "what holds an element on {}",
                self.name()
            )))
        })
    }

    /// Have its app bring the element into view, before a click in its middle is
    /// judged. Was anything done for that? The element may take a moment to get
    /// there. `clear`: also of what covers the edges of its page (DevTools sees
    /// to that always), so that it comes to the middle.
    fn bring_into_view(&self, _handle: NativeHandle, _clear: bool) -> PlatformFuture<'_, bool> {
        Box::pin(async { Ok(false) })
    }

    /// Does its app say that the element is out of sight, as it is once what it
    /// is in was scrolled? Not all that scrolls is told as such. `false`, also
    /// if it says nothing of it.
    fn out_of_sight(&self, _handle: NativeHandle) -> PlatformFuture<'_, bool> {
        Box::pin(async { Ok(false) })
    }

    /// What gets a click at `at` instead of the element, if its app knows all
    /// that it draws, and what lies over what: a page does, down to an empty
    /// box that no accessibility tells of. `None`: nothing, as far as is
    /// known ([`Self::hit_test`] and [`Self::holders`] tell the rest).
    fn clicked_instead(
        &self,
        _handle: NativeHandle,
        _at: Point,
    ) -> PlatformFuture<'_, Option<String>> {
        Box::pin(async { Ok(None) })
    }

    /// Whether the frames of the last snapshot are places on the screen.
    /// Not so where the desktop does not tell where a window is (Wayland):
    /// they are places in their windows then.
    fn sees_places(&self) -> PlatformFuture<'_, bool> {
        Box::pin(async { Ok(true) })
    }

    /// The frontmost application (and page, for browser backends).
    fn frontmost(&self) -> PlatformFuture<'_, AppContext>;

    /// Launch/activate an application by name or bundle id.
    fn open_app<'a>(&'a self, name: &'a str) -> PlatformFuture<'a, AppContext> {
        Box::pin(async move {
            Err(PlatformError::unsupported(format!(
                "open_app({name}) on {}",
                self.name()
            )))
        })
    }

    /// The names of the apps that are open, as the user knows them: those
    /// with windows or a place in the Dock or taskbar, not helpers.
    fn apps(&self) -> PlatformFuture<'_, Vec<String>> {
        Box::pin(async move {
            Err(PlatformError::unsupported(format!(
                "listing apps on {}",
                self.name()
            )))
        })
    }

    /// The names of the apps that [`Self::open_app`] could open, whether
    /// they are open or not, in alphabetical order.
    fn installed(&self) -> PlatformFuture<'_, Vec<String>> {
        Box::pin(async move {
            Err(PlatformError::unsupported(format!(
                "listing installed apps on {}",
                self.name()
            )))
        })
    }

    /// Today's date where the user is, as English writes it out:
    /// `Thursday, December 24, 2026`. `None` where it cannot say. macOS and
    /// Linux ask [`date_command`].
    fn today(&self) -> PlatformFuture<'_, Option<String>> {
        Box::pin(async { Ok(None) })
    }

    /// Navigate (browser backends) or open a URL with its default handler:
    /// then, where it can say, the app that takes it, which is not
    /// necessarily in front yet.
    fn navigate<'a>(&'a self, url: &'a str) -> PlatformFuture<'a, Option<AppContext>> {
        Box::pin(async move {
            Err(PlatformError::unsupported(format!(
                "navigate({url}) on {}",
                self.name()
            )))
        })
    }

    /// Press a key combo without OS input, where the backend has its own
    /// way in (a browser tab over DevTools): at `near`, focused first, or
    /// else wherever focus is. `Unsupported` means the caller uses OS
    /// input instead.
    fn press_key(&self, _near: Option<NativeHandle>, combo: KeyCombo) -> PlatformFuture<'_, ()> {
        Box::pin(async move {
            Err(PlatformError::unsupported(format!(
                "press_key({combo}) on {}",
                self.name()
            )))
        })
    }

    /// Start pushing change notifications for `pid` into the router.
    fn watch(&self, _pid: i32, _router: Arc<EventRouter>) -> PlatformResult<StreamHandle> {
        Err(PlatformError::unsupported(format!(
            "watch on {}",
            self.name()
        )))
    }
}

/// Is what is under the pointer a tooltip, which shows for a place the
/// pointer has left and goes by itself?
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TooltipHere {
    No,
    /// A pop-up of a kind that tooltips are too.
    Perhaps,
    Yes,
}

/// Handler for raw physical-input events. Called on the tap thread; must not
/// block.
pub type RawEventHandler = Box<dyn FnMut(&RawInputEvent) + Send>;

/// Synthetic input + the physical-input watchdog.
pub trait PlatformInput: Send + Sync {
    fn post_key(&self, key: Key, down: bool, dest: KeyDest) -> PlatformResult<()>;
    /// Type unicode text without key mapping (no modifiers involved).
    fn post_text(&self, text: &str, dest: KeyDest) -> PlatformResult<()>;
    fn post_mouse(&self, ev: MouseEvent) -> PlatformResult<()>;
    fn post_scroll(&self, at: Point, dx: i32, dy: i32) -> PlatformResult<()>;
    /// [`Self::post_scroll`] in an app that goes so far for one `click` of the
    /// wheel. Only where the wheel turns by clicks does that matter.
    fn post_wheel(&self, at: Point, dx: i32, dy: i32, _click: f64) -> PlatformResult<()> {
        self.post_scroll(at, dx, dy)
    }
    fn cursor_position(&self) -> PlatformResult<Point>;

    /// Wait until an app that is [`PlatformError::Behind`] has read what was
    /// typed. The same error: it does not come to it. One that keeps up is
    /// not waited for.
    fn caught_up(&self) -> PlatformFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }

    /// The batch is over: what was changed on the keyboard to type for it is
    /// put back, once the app has read the keys.
    fn put_back(&self) -> PlatformFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }

    /// The keys for "Select All". On a Mac they are others: Command and A.
    /// Elsewhere those belong to the desktop, which opens its own things.
    fn select_all(&self) -> KeyCombo {
        KeyCombo::new(Modifiers::from_list(&[Modifier::Control]), Key::Char('a'))
    }

    /// The keys that clear what is typed at a terminal's prompt.
    fn clear_command(&self) -> KeyCombo {
        KeyCombo::new(Modifiers::from_list(&[Modifier::Control]), Key::Char('u'))
    }

    /// Does a field get exactly the letters that are typed with keys? Not on
    /// Wayland, nor in the Notepad of Windows 11. There, text goes in through
    /// accessibility wherever a field takes it, in every mode.
    fn types_exactly(&self) -> bool {
        true
    }

    /// How long the keys of a shortcut have to be down for the app in front
    /// to see them together.
    fn shortcut_lasts(&self) -> Duration {
        Duration::ZERO
    }

    /// The first letter of `text` that no key types here, where that is
    /// known. It would be lost without a word.
    fn has_no_key_for(&self, _text: &str) -> Option<char> {
        None
    }

    /// How long a button has to be down for its press to count.
    fn press_lasts(&self) -> Duration {
        Duration::ZERO
    }

    /// Before something in the window of `dest` is pressed without a key or
    /// a click: some desktops let an app open a menu only in answer to one.
    /// There, a key that means nothing to anybody goes to the app, if it has
    /// the keyboard. The answer is how long that may take to arrive.
    fn knock(&self, _dest: KeyDest) -> PlatformResult<Duration> {
        Ok(Duration::ZERO)
    }

    /// Can the pointer go to `at`? Not where no screen is
    /// ([`PlatformError::OffScreen`]), and on Wayland not to each screen: only
    /// to those that the person shares. [`SafeInput`](crate::input::SafeInput)
    /// asks before it sends the pointer anywhere, and a drag asks for both its
    /// ends before it takes anything.
    fn reaches(&self, _at: Point) -> PlatformResult<()> {
        Ok(())
    }

    /// Would a click right where the pointer is now go to a tooltip? Never
    /// so where tooltips let clicks through, or where nothing tells.
    fn tooltip_here(&self) -> PlatformResult<TooltipHere> {
        Ok(TooltipHere::No)
    }

    /// Install the physical-input tap; every raw event is passed to
    /// `handler` (tagged synthetic or not).
    fn watch_physical_input(&self, _handler: RawEventHandler) -> PlatformResult<StreamHandle> {
        Err(PlatformError::unsupported("physical input tap"))
    }
}

/// Frame-stream configuration.
#[derive(Clone, Debug, PartialEq)]
pub struct CaptureConfig {
    pub display_id: Option<u32>,
    /// Restrict capture to one window (e.g. a fixture app in tests).
    pub window_id: Option<u32>,
    /// Long side of the analysis frame in pixels.
    pub analysis_width: u32,
    pub max_fps: u32,
    /// Bundle ids whose windows are excluded at the compositor.
    pub exclude_bundle_ids: Vec<String>,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            display_id: None,
            window_id: None,
            analysis_width: 256,
            max_fps: 30,
            exclude_bundle_ids: crate::firewall::CREDENTIAL_STORE_APPS
                .iter()
                .map(|s| s.to_string())
                .collect(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OcrText {
    pub text: String,
    pub confidence: f32,
    /// Global points.
    pub frame: Rect,
}

/// Screen capture and perception.
pub trait PlatformCapture: Send + Sync {
    fn displays(&self) -> PlatformResult<Vec<DisplayInfo>>;

    /// Stream low-res luma frames into `router.frame()` until the handle drops.
    fn start_frames(
        &self,
        cfg: CaptureConfig,
        router: Arc<EventRouter>,
    ) -> PlatformResult<StreamHandle>;

    /// Capture a region; the result is masked by construction.
    fn screenshot<'a>(
        &'a self,
        region: Rect,
        mask: &'a SecureFieldMask,
    ) -> PlatformFuture<'a, MaskedFrame>;

    /// Whether [`recognize_text`](Self::recognize_text) works here. Where it
    /// does not, no picture is taken for it: on Wayland the desktop may ask
    /// the user about each app that takes one, in the middle of a task.
    fn reads_text(&self) -> bool {
        false
    }

    /// On-device OCR over an already-masked frame.
    fn recognize_text<'a>(&'a self, _frame: &'a MaskedFrame) -> PlatformFuture<'a, Vec<OcrText>> {
        Box::pin(async { Err(PlatformError::unsupported("ocr")) })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioConfig {
    /// The rate the capture sink receives (resampled from the device's).
    pub sample_rate: u32,
    /// Hardware echo cancellation, noise suppression and gain control.
    pub voice_processing: bool,
    /// Let voice processing duck other apps' audio as much as the OS likes
    /// (by default deskmage asks for the least ducking).
    pub duck_others: bool,
    /// Device IO buffer to ask for, in frames (0: the device's default).
    /// It bounds how soon a flush is heard: one buffer of waiting plus the
    /// ~1.4 buffers rendered ahead. 128 frames is 2.7 ms at 48 kHz; the
    /// usual default, 512, is 10.7 ms. Per process on macOS.
    pub io_buffer_frames: u32,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            sample_rate: 16_000,
            voice_processing: true,
            duck_others: false,
            io_buffer_frames: 128,
        }
    }
}

/// Mono f32 sample sink at [`AudioConfig::sample_rate`]. Called on an
/// ordinary thread of the backend's, never the device's real-time one.
pub type AudioSink = Box<dyn FnMut(&[f32]) + Send>;

/// The microphone permission, as the OS reports it without asking.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MicAccess {
    Granted,
    Denied,
    /// Blocked by a device-management profile.
    Restricted,
    /// Never asked: starting capture would prompt, so it is refused.
    NotDetermined,
    Unknown,
}

/// A running voice stream's devices.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AudioStreamInfo {
    /// The microphone's rate before resampling (0 without capture).
    pub input_rate: u32,
    /// Channels the microphone delivers (only the first is used).
    pub input_channels: u32,
    /// The output device's rate.
    pub output_rate: u32,
    /// Echo cancellation is running.
    pub voice_processing: bool,
    /// From a sample leaving the render callback to it leaving the device;
    /// already included in the presentation times the playback reader is
    /// given.
    pub output_latency_ns: u64,
}

/// A running voice stream; dropping it (or its handle) stops it. Once
/// stopped, the sink is no longer called.
#[derive(Debug)]
pub struct AudioStream {
    pub info: AudioStreamInfo,
    pub handle: StreamHandle,
}

/// Voice I/O. The microphone and the model's speech go through one
/// voice-processing unit, so its echo canceller hears exactly what the
/// speakers play and the user can talk over the model.
pub trait PlatformAudio: Send + Sync {
    /// Start `capture` (microphone into the sink), `playback` (the reader
    /// rendered to the default output), or both. Never prompts for the
    /// microphone: without the permission, capture is refused.
    fn start_duplex(
        &self,
        cfg: AudioConfig,
        capture: Option<AudioSink>,
        playback: Option<PlaybackReader>,
    ) -> PlatformResult<AudioStream>;

    /// Microphone capture alone.
    fn start_capture(&self, cfg: AudioConfig, sink: AudioSink) -> PlatformResult<StreamHandle> {
        self.start_duplex(cfg, Some(sink), None).map(|s| s.handle)
    }

    /// The clock of render presentation times (ns). The input tap's event
    /// times use it too, so an Esc's own timestamp can start a flush.
    fn clock_ns(&self) -> u64;

    fn microphone_access(&self) -> MicAccess;

    /// Is the default output muted?
    fn output_muted(&self) -> PlatformResult<bool>;

    /// Mute or unmute the default output. Idempotent: returns whether
    /// anything changed.
    fn set_output_muted(&self, muted: bool) -> PlatformResult<bool>;
}

/// Overlay execution mode shown on the pill.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PillMode {
    Idle,
    Listening,
    Thinking,
    Guide,
    Act,
    Review,
    Paused,
    Stopped,
}

/// Red-tier review card contents.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReviewCard {
    pub request_id: u64,
    pub title: String,
    pub detail: String,
    /// Spotlight on the exact target.
    pub target: Option<Rect>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum OverlayCommand {
    Pill {
        mode: PillMode,
        text: String,
    },
    Cursor {
        at: Point,
        visible: bool,
    },
    Highlight {
        id: u32,
        rect: Rect,
        label: Option<String>,
    },
    ClearHighlights,
    Review {
        card: Option<ReviewCard>,
    },
}

/// Human decision on a review card, as reported by the overlay. Produced
/// only from physical (non-synthetic) clicks on the card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewDecision {
    Continue(u64),
    Cancel(u64),
}

pub type ReviewHandler = Box<dyn Fn(ReviewDecision) + Send + Sync>;

/// Click-through overlay.
pub trait PlatformOverlay: Send + Sync {
    fn apply(&self, cmd: OverlayCommand) -> PlatformResult<()>;

    /// Screen regions synthetic input must never click (the review card).
    fn guard_rects(&self) -> Vec<Rect>;

    /// Register for review-card decisions.
    fn on_review(&self, _handler: ReviewHandler) -> PlatformResult<()> {
        Err(PlatformError::unsupported("review card"))
    }
}

/// The backend for a platform whose implementation has not landed yet.
/// Every capability reports [`PlatformError::Unsupported`] naming the
/// platform, so an unfinished backend can never appear to act.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnsupportedPlatform {
    pub platform: &'static str,
}

impl UnsupportedPlatform {
    fn err(&self, what: &str) -> PlatformError {
        PlatformError::Unsupported(format!(
            "{what} is not implemented on {} yet",
            self.platform
        ))
    }
}

impl PlatformAccessibility for UnsupportedPlatform {
    fn name(&self) -> &'static str {
        self.platform
    }
    fn snapshot<'a>(&'a self, _scope: &'a ObserveScope) -> PlatformFuture<'a, Vec<RawSnapshot>> {
        Box::pin(async move { Err(self.err("accessibility snapshots")) })
    }
    fn read_live(&self, _handle: NativeHandle) -> PlatformFuture<'_, LiveElement> {
        Box::pin(async move { Err(self.err("accessibility reads")) })
    }
    fn perform(&self, _handle: NativeHandle, _op: ElementOp) -> PlatformFuture<'_, ()> {
        Box::pin(async move { Err(self.err("element actions")) })
    }
    fn focused(&self) -> PlatformFuture<'_, Option<LiveElement>> {
        Box::pin(async move { Err(self.err("focus queries")) })
    }
    fn hit_test(&self, _at: Point) -> PlatformFuture<'_, Option<LiveElement>> {
        Box::pin(async move { Err(self.err("hit testing")) })
    }
    fn frontmost(&self) -> PlatformFuture<'_, AppContext> {
        Box::pin(async move { Err(self.err("frontmost-app queries")) })
    }
    fn open_app<'a>(&'a self, _name: &'a str) -> PlatformFuture<'a, AppContext> {
        Box::pin(async move { Err(self.err("opening apps")) })
    }
    fn navigate<'a>(&'a self, _url: &'a str) -> PlatformFuture<'a, Option<AppContext>> {
        Box::pin(async move { Err(self.err("navigation")) })
    }
    fn watch(&self, _pid: i32, _router: Arc<EventRouter>) -> PlatformResult<StreamHandle> {
        Err(self.err("accessibility notifications"))
    }
}

impl PlatformInput for UnsupportedPlatform {
    fn post_key(&self, _key: Key, _down: bool, _dest: KeyDest) -> PlatformResult<()> {
        Err(self.err("keyboard input"))
    }
    fn post_text(&self, _text: &str, _dest: KeyDest) -> PlatformResult<()> {
        Err(self.err("text input"))
    }
    fn post_mouse(&self, _ev: MouseEvent) -> PlatformResult<()> {
        Err(self.err("mouse input"))
    }
    fn post_scroll(&self, _at: Point, _dx: i32, _dy: i32) -> PlatformResult<()> {
        Err(self.err("scrolling"))
    }
    fn cursor_position(&self) -> PlatformResult<Point> {
        Err(self.err("cursor queries"))
    }
    fn watch_physical_input(&self, _handler: RawEventHandler) -> PlatformResult<StreamHandle> {
        Err(self.err("the physical-input tap"))
    }
}

impl PlatformCapture for UnsupportedPlatform {
    fn displays(&self) -> PlatformResult<Vec<DisplayInfo>> {
        Err(self.err("display queries"))
    }
    fn start_frames(
        &self,
        _cfg: CaptureConfig,
        _router: Arc<EventRouter>,
    ) -> PlatformResult<StreamHandle> {
        Err(self.err("screen capture"))
    }
    fn screenshot<'a>(
        &'a self,
        _region: Rect,
        _mask: &'a SecureFieldMask,
    ) -> PlatformFuture<'a, MaskedFrame> {
        Box::pin(async move { Err(self.err("screenshots")) })
    }
    fn recognize_text<'a>(&'a self, _frame: &'a MaskedFrame) -> PlatformFuture<'a, Vec<OcrText>> {
        Box::pin(async move { Err(self.err("OCR")) })
    }
}

impl PlatformAudio for UnsupportedPlatform {
    fn start_duplex(
        &self,
        _cfg: AudioConfig,
        _capture: Option<AudioSink>,
        _playback: Option<PlaybackReader>,
    ) -> PlatformResult<AudioStream> {
        Err(self.err("audio"))
    }
    fn clock_ns(&self) -> u64 {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        START
            .get_or_init(std::time::Instant::now)
            .elapsed()
            .as_nanos() as u64
    }
    fn microphone_access(&self) -> MicAccess {
        MicAccess::Unknown
    }
    fn output_muted(&self) -> PlatformResult<bool> {
        Err(self.err("output mute"))
    }
    fn set_output_muted(&self, _muted: bool) -> PlatformResult<bool> {
        Err(self.err("output mute"))
    }
}

impl PlatformOverlay for UnsupportedPlatform {
    fn apply(&self, _cmd: OverlayCommand) -> PlatformResult<()> {
        Err(self.err("the overlay"))
    }
    fn guard_rects(&self) -> Vec<Rect> {
        Vec::new()
    }
    fn on_review(&self, _handler: ReviewHandler) -> PlatformResult<()> {
        Err(self.err("the review card"))
    }
}

/// Today's date from the system's `date`: in the user's time zone, and in
/// English whatever their language is.
#[cfg(unix)]
pub async fn date_command() -> PlatformResult<Option<String>> {
    let ran = tokio::task::spawn_blocking(|| {
        std::process::Command::new("date")
            .arg("+%A, %B %e, %Y")
            .env("LC_ALL", "C")
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
    });
    let out = ran
        .await
        .map_err(|e| PlatformError::Backend(format!("asking for the date: {e}")))?
        .map_err(|e| PlatformError::Backend(format!("date: {e}")))?;
    let text = String::from_utf8_lossy(&out.stdout);
    // `%e` puts a space before a day of one digit.
    let words: Vec<&str> = text.split_whitespace().collect();
    Ok((out.status.success() && words.len() == 4).then(|| words.join(" ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[cfg(unix)]
    #[tokio::test]
    async fn the_date_is_written_out_in_english() {
        let date = date_command()
            .await
            .unwrap()
            .expect("this system has a date");
        let (day, rest) = date.split_once(", ").expect("a weekday and a comma");
        assert!(day.ends_with("day"), "{date}");
        let (month_day, year) = rest.split_once(", ").expect("a year after a comma");
        let (month, number) = month_day.split_once(' ').expect("a month and a day");
        assert!(month.chars().all(|c| c.is_ascii_alphabetic()), "{date}");
        assert!((1..=31).contains(&number.parse::<u32>().unwrap()), "{date}");
        assert!(year.parse::<u32>().unwrap() >= 2026, "{date}");
    }

    /// Poll a future that must already be complete.
    fn ready<T>(mut f: PlatformFuture<'_, T>) -> PlatformResult<T> {
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        match f.as_mut().poll(&mut cx) {
            std::task::Poll::Ready(r) => r,
            std::task::Poll::Pending => panic!("an unsupported backend never waits"),
        }
    }

    #[test]
    fn unsupported_platform_reports_every_capability_as_unsupported() {
        use crate::events::EventRouter;
        use crate::frame::FramePipeline;
        use crate::privacy::{PixelFormat, RawFrame};
        use crate::snapshot::SnapshotRegistry;

        let p = UnsupportedPlatform { platform: "plan9" };
        let router = || {
            EventRouter::new(
                Arc::new(std::sync::Mutex::new(SnapshotRegistry::new())),
                FramePipeline::default(),
            )
        };
        let mask = SecureFieldMask::new();
        let frame = mask.apply(
            RawFrame::new(
                1,
                1,
                1,
                PixelFormat::Luma8,
                vec![0],
                Rect::new(0.0, 0.0, 1.0, 1.0),
            )
            .unwrap(),
        );
        let check = |r: PlatformResult<()>, what: &str| match r {
            Err(PlatformError::Unsupported(m)) => assert!(m.contains("plan9"), "{what}: {m}"),
            other => panic!("{what}: {other:?}"),
        };
        assert_eq!(PlatformAccessibility::name(&p), "plan9");
        check(
            ready(p.snapshot(&ObserveScope::default())).map(drop),
            "snapshot",
        );
        check(ready(p.read_live(NativeHandle(1))).map(drop), "read_live");
        check(
            ready(p.perform(NativeHandle(1), ElementOp::Press)),
            "perform",
        );
        check(ready(p.focused()).map(drop), "focused");
        check(
            ready(p.hit_test(Point::new(1.0, 1.0))).map(drop),
            "hit_test",
        );
        check(ready(p.frontmost()).map(drop), "frontmost");
        check(ready(p.open_app("Notes")).map(drop), "open_app");
        check(
            ready(p.navigate("https://example.com")).map(drop),
            "navigate",
        );
        check(
            ready(p.press_key(None, "Return".parse().unwrap())),
            "press_key",
        );
        check(p.watch(1, router()).map(drop), "watch");
        check(
            p.post_key(
                Key::Named(crate::keys::NamedKey::Return),
                true,
                KeyDest::Hid,
            ),
            "post_key",
        );
        check(p.post_text("x", KeyDest::Pid(1)), "post_text");
        let ev = MouseEvent {
            kind: MouseEventKind::Move,
            at: Point::new(0.0, 0.0),
            click_count: 1,
            modifiers: Modifiers::default(),
        };
        check(p.post_mouse(ev), "post_mouse");
        check(p.post_scroll(Point::new(0.0, 0.0), 0, 1), "post_scroll");
        check(p.cursor_position().map(drop), "cursor_position");
        check(
            p.watch_physical_input(Box::new(|_| {})).map(drop),
            "watch_physical_input",
        );
        check(p.displays().map(drop), "displays");
        check(
            p.start_frames(CaptureConfig::default(), router()).map(drop),
            "start_frames",
        );
        check(
            ready(p.screenshot(Rect::new(0.0, 0.0, 1.0, 1.0), &mask)).map(drop),
            "screenshot",
        );
        check(ready(p.recognize_text(&frame)).map(drop), "recognize_text");
        check(
            p.start_capture(AudioConfig::default(), Box::new(|_| {}))
                .map(drop),
            "start_capture",
        );
        let (_, reader, _) = crate::audio::playback(24_000, 1024);
        check(
            p.start_duplex(AudioConfig::default(), None, Some(reader))
                .map(drop),
            "start_duplex",
        );
        check(p.output_muted().map(drop), "output_muted");
        check(p.set_output_muted(true).map(drop), "set_output_muted");
        assert_eq!(p.microphone_access(), MicAccess::Unknown);
        check(p.apply(OverlayCommand::ClearHighlights), "apply");
        check(p.on_review(Box::new(|_| {})), "on_review");
        assert!(p.guard_rects().is_empty());
    }

    #[test]
    fn stream_handle_stops_once() {
        let stopped = Arc::new(AtomicBool::new(false));
        let s = stopped.clone();
        let h = StreamHandle::new(move || assert!(!s.swap(true, Ordering::SeqCst)));
        drop(h);
        assert!(stopped.load(Ordering::SeqCst));
        let s2 = Arc::new(AtomicBool::new(false));
        let s3 = s2.clone();
        StreamHandle::new(move || s3.store(true, Ordering::SeqCst)).stop();
        assert!(s2.load(Ordering::SeqCst));
    }

    #[test]
    fn overlay_commands_serialize_tagged() {
        let c = OverlayCommand::Pill {
            mode: PillMode::Act,
            text: "Clicking Send".into(),
        };
        let s = serde_json::to_string(&c).unwrap();
        assert_eq!(s, r#"{"cmd":"pill","mode":"act","text":"Clicking Send"}"#);
    }
}

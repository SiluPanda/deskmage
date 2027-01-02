//! Deterministic simulated desktop.
//!
//! Two fixture apps — a notes app and a terminal — are modeled as data
//! (notes, search query, selection, an open share sheet, a shell buffer).
//! The view is rebuilt from the model after every change and **diffed**
//! against the previous view to emit the accessibility notifications a real
//! app would (`Created`, `ElementDestroyed`, `Moved`, `ValueChanged`, …).
//! A frame task renders the view into low-res luma frames (with animations
//! after changes and an optional always-animating "busy banner") and feeds
//! them through the real frame pipeline.
//!
//! The simulator implements every platform trait, so the real runner,
//! firewall, confirmation gate, kill switch and settle detector run against
//! it unchanged. Its sound device runs on a virtual clock that the test
//! advances one device period at a time ([`SimDesktop::audio_period`]). Platform call costs are **modeled latencies** (see
//! [`SimConfig`]); they are the only timers in this module and model the
//! world, not agent synchronization.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::Duration;

use deskmage_core::action::MouseButton;
use deskmage_core::audio::PlaybackReader;
use deskmage_core::events::{AxNotification, EventRouter};
use deskmage_core::frame::LumaView;
use deskmage_core::geometry::{DisplayInfo, Point, Rect};
use deskmage_core::keys::{Key, KeyCombo, Modifier, Modifiers, NamedKey};
use deskmage_core::menus::{Command, Menu, MenuBar, add_commands};
use deskmage_core::platform::{
    AudioConfig, AudioSink, AudioStream, AudioStreamInfo, CaptureConfig, ElementOp, Holder,
    KeyDest, LiveElement, MicAccess, MouseEvent, MouseEventKind, ObserveScope, OcrText,
    OverlayCommand, PlatformAccessibility, PlatformAudio, PlatformCapture, PlatformError,
    PlatformFuture, PlatformInput, PlatformOverlay, PlatformResult, StreamHandle,
};
use deskmage_core::privacy::{MaskedFrame, PixelFormat, RawFrame, SecureFieldMask};
use deskmage_core::snapshot::{
    AppContext, ElementSource, NativeHandle, RawElement, RawSnapshot, Role,
};
use tokio::time::Instant;

pub const NOTES_PID: i32 = 4242;
pub const TERM_PID: i32 = 4343;
pub const NOTES_BUNDLE: &str = "dev.deskmage.fixture.notes";
/// The terminal fixture reports Terminal's bundle id so the firewall's
/// terminal rules apply to it exactly as they would to the real app.
pub const TERMINAL_BUNDLE: &str = "com.apple.Terminal";

pub const ID_WINDOW: u64 = 1;
pub const ID_NEW_NOTE: u64 = 2;
pub const ID_SEARCH: u64 = 3;
pub const ID_SHARE: u64 = 4;
pub const ID_DELETE: u64 = 5;
pub const ID_LIST: u64 = 6;
pub const ID_BODY: u64 = 7;
pub const ID_SHEET: u64 = 8;
pub const ID_SEND: u64 = 9;
pub const ID_CANCEL: u64 = 10;
/// What Notes says of a note that was deleted, and the button there that brings
/// it back, with [`SimConfig::undoes_deletions`].
const ID_DELETED: u64 = 11;
const ID_UNDO: u64 = 12;
pub const ID_PASSWORD: u64 = 11;
pub const ID_TERM_WINDOW: u64 = 100;
pub const ID_SHELL: u64 = 101;
/// The menu bar of Notes and its menus, with
/// [`SimConfig::closed_menus`], and the commands in them.
const ID_MENU_BAR: u64 = 200;
pub const ID_NEW_NOTE_COMMAND: u64 = 210;
pub const ID_CLEAR_SEARCH_COMMAND: u64 = 211;
pub const ROW_BASE: u64 = 1000;

/// Modeled platform costs and app behavior.
#[derive(Clone, Debug)]
pub struct SimConfig {
    /// Fixed cost of an accessibility tree walk.
    pub ax_snapshot_base: Duration,
    /// Additional cost per element walked.
    pub ax_snapshot_per_element: Duration,
    /// One attribute round trip (read_live / focused / hit_test).
    pub ax_call: Duration,
    /// A semantic action (AXPress / AXSetValue) round trip.
    pub ax_perform: Duration,
    /// Time for the app to react to an action before its UI changes.
    pub app_reaction: Duration,
    /// Duration of the UI animation after a structural change.
    pub animation: Duration,
    /// Display refresh of the simulated capture stream.
    pub fps: u32,
    /// An always-animating banner (ad / ticker) in the corner.
    pub busy_banner: bool,
    /// Notes has menus at the top of the screen, as apps on macOS do.
    pub closed_menus: bool,
    /// A note that was deleted can be had back: Notes says so, with a button.
    pub undoes_deletions: bool,
    /// The apps focus nothing when asked, like those made with GTK 4. A
    /// click does.
    pub focuses_nothing: bool,
    /// Nothing can be asked to press itself, like the rows of a list in
    /// GTK 4. A click does it.
    pub presses_nothing: bool,
    /// The desktop does not tell where windows are, as on Wayland: elements
    /// tell their places in the window, and nobody can say what is at a
    /// place of the screen.
    pub hides_places: bool,
    /// Notes tells neither what it shows nor that it is in front, like the
    /// browsers of a Linux desktop whose accessibility is off.
    pub notes_is_silent: bool,
    /// Text on the screen can be read off a picture, as on macOS and
    /// Windows.
    pub reads_text: bool,
    pub screen: Rect,
    /// Analysis frame width in pixels (height follows the aspect ratio).
    pub frame_width: u32,
}

impl Default for SimConfig {
    fn default() -> Self {
        Self {
            ax_snapshot_base: Duration::from_micros(2_000),
            ax_snapshot_per_element: Duration::from_micros(20),
            ax_call: Duration::from_micros(300),
            ax_perform: Duration::from_micros(1_000),
            app_reaction: Duration::from_millis(16),
            animation: Duration::from_millis(120),
            fps: 60,
            busy_banner: false,
            closed_menus: false,
            undoes_deletions: false,
            focuses_nothing: false,
            presses_nothing: false,
            hides_places: false,
            notes_is_silent: false,
            reads_text: true,
            screen: Rect::new(0.0, 0.0, 1470.0, 956.0),
            frame_width: 256,
        }
    }
}

impl SimConfig {
    /// Zero modeled latency (logic tests).
    pub fn instant() -> Self {
        Self {
            ax_snapshot_base: Duration::ZERO,
            ax_snapshot_per_element: Duration::ZERO,
            ax_call: Duration::ZERO,
            ax_perform: Duration::ZERO,
            ..Self::default()
        }
    }
}

/// Everything observable that happened in the simulated world.
#[derive(Clone, Debug, PartialEq)]
pub enum SimLog {
    Pressed { id: u64, label: String },
    Focused { id: u64 },
    ValueSet { id: u64, value: String },
    Key { key: Key, down: bool, dest: KeyDest },
    Text { text: String, dest: KeyDest },
    Mouse(MouseEvent),
    Scroll { at: Point, dx: i32, dy: i32 },
    NoteCreated(String),
    NoteDeleted(String),
    MessageSent(String),
    CommandExecuted(String),
    AppActivated(String),
}

#[derive(Clone, Debug)]
struct Note {
    uid: u64,
    title: String,
    body: String,
}

#[derive(Clone, Debug)]
struct Model {
    notes: Vec<Note>,
    next_uid: u64,
    /// Text in the search field.
    query: String,
    /// Filter the list currently shows (applied after the app reacts).
    applied_query: String,
    selected: Option<u64>,
    sheet: bool,
    /// The note that can be had back.
    deleted: Option<Note>,
    terminal: String,
    front: i32,
    /// Silent geometry offset for one element (models a layout shift that
    /// produced no notification).
    shifted: Option<(u64, f64)>,
}

#[derive(Clone, Debug, PartialEq)]
struct El {
    id: u64,
    pid: i32,
    role: Role,
    label: String,
    value: Option<String>,
    frame: Rect,
    enabled: bool,
    secure: bool,
    parent: Option<u64>,
}

struct World {
    model: Model,
    els: Vec<El>,
    focus: Option<u64>,
    cursor: Point,
    os_keys: Vec<Key>,
    os_buttons: Vec<MouseButton>,
    mouse_down_on: Option<u64>,
    select_all: bool,
    anims: Vec<(Rect, Instant)>,
    frame_no: u64,
    log: Vec<(Instant, SimLog)>,
    overlay: Vec<(Instant, OverlayCommand)>,
    review: Option<Rect>,
    /// Notifications queued by a mutation (focus moves, app activation);
    /// drained by the next `relayout` and emitted after the lock drops.
    pending: Notes,
    /// The simulated sound output: muted, and how often it was changed.
    muted: bool,
    mute_changes: u32,
    /// How many screenshots were taken.
    pictures: u32,
    /// Text drawn on the screen that no element carries (a canvas, a
    /// game): only text recognition can find it.
    painted: Vec<(String, Rect)>,
}

/// Notifications to emit after a model change (outside the lock).
type Notes = Vec<(AxNotification, Option<u64>, i32)>;

fn el(id: u64, pid: i32, role: Role, label: &str, frame: Rect, parent: Option<u64>) -> El {
    El {
        id,
        pid,
        role,
        label: label.to_string(),
        value: None,
        frame,
        enabled: true,
        secure: false,
        parent,
    }
}

/// The closed menus of Notes.
fn menus(m: &Model) -> MenuBar {
    let menu = |n, title: &str| Menu {
        handle: ID_MENU_BAR + n,
        identity: ID_MENU_BAR + n,
        title: title.into(),
        inner: false,
    };
    let command = |id, label: &str, enabled, menu| Command {
        handle: id,
        identity: id,
        label: label.into(),
        enabled,
        marked: false,
        menu,
    };
    MenuBar {
        handle: ID_MENU_BAR,
        identity: ID_MENU_BAR,
        menus: vec![menu(1, "File"), menu(2, "Edit")],
        commands: vec![
            command(ID_NEW_NOTE_COMMAND, "New Note", true, 0),
            command(
                ID_CLEAR_SEARCH_COMMAND,
                "Clear Search",
                !m.applied_query.is_empty(),
                1,
            ),
        ],
    }
}

const NOTES_WINDOW: Rect = Rect::new(100.0, 100.0, 800.0, 600.0);
const TERM_WINDOW: Rect = Rect::new(160.0, 160.0, 700.0, 440.0);
const LIST_RECT: Rect = Rect::new(120.0, 170.0, 220.0, 500.0);
const SHEET_RECT: Rect = Rect::new(300.0, 250.0, 400.0, 180.0);
const BANNER_RECT: Rect = Rect::new(1180.0, 40.0, 260.0, 60.0);
const REVIEW_CARD: Rect = Rect::new(535.0, 30.0, 400.0, 120.0);

fn layout(m: &Model) -> Vec<El> {
    let n = NOTES_PID;
    let mut v = vec![
        el(ID_WINDOW, n, Role::Window, "Notes", NOTES_WINDOW, None),
        el(
            ID_NEW_NOTE,
            n,
            Role::Button,
            "New Note",
            Rect::new(120.0, 120.0, 90.0, 28.0),
            Some(ID_WINDOW),
        ),
        El {
            value: Some(m.query.clone()),
            ..el(
                ID_SEARCH,
                n,
                Role::SearchField,
                "Search",
                Rect::new(240.0, 120.0, 200.0, 28.0),
                Some(ID_WINDOW),
            )
        },
        el(
            ID_SHARE,
            n,
            Role::Button,
            "Share",
            Rect::new(460.0, 120.0, 70.0, 28.0),
            Some(ID_WINDOW),
        ),
        El {
            enabled: m.selected.is_some(),
            ..el(
                ID_DELETE,
                n,
                Role::Button,
                "Delete",
                Rect::new(540.0, 120.0, 70.0, 28.0),
                Some(ID_WINDOW),
            )
        },
        El {
            secure: true,
            ..el(
                ID_PASSWORD,
                n,
                Role::SecureTextField,
                "Vault password",
                Rect::new(630.0, 120.0, 150.0, 28.0),
                Some(ID_WINDOW),
            )
        },
        el(
            ID_LIST,
            n,
            Role::List,
            "Notes list",
            LIST_RECT,
            Some(ID_WINDOW),
        ),
    ];
    let q = m.applied_query.to_lowercase();
    let visible = m
        .notes
        .iter()
        .filter(|nt| q.is_empty() || nt.title.to_lowercase().contains(&q));
    for (i, nt) in visible.enumerate() {
        let frame = Rect::new(124.0, 174.0 + i as f64 * 36.0, 212.0, 32.0);
        v.push(el(
            ROW_BASE + nt.uid,
            n,
            Role::Row,
            &nt.title,
            frame,
            Some(ID_LIST),
        ));
    }
    let body = m
        .selected
        .and_then(|u| m.notes.iter().find(|nt| nt.uid == u))
        .map(|nt| nt.body.clone())
        .unwrap_or_default();
    v.push(El {
        value: Some(body),
        ..el(
            ID_BODY,
            n,
            Role::TextArea,
            "Note body",
            Rect::new(360.0, 170.0, 520.0, 500.0),
            Some(ID_WINDOW),
        )
    });
    if m.sheet {
        v.push(el(
            ID_SHEET,
            n,
            Role::Dialog,
            "Share note",
            SHEET_RECT,
            Some(ID_WINDOW),
        ));
        v.push(el(
            ID_CANCEL,
            n,
            Role::Button,
            "Cancel",
            Rect::new(400.0, 380.0, 80.0, 28.0),
            Some(ID_SHEET),
        ));
        v.push(el(
            ID_SEND,
            n,
            Role::Button,
            "Send",
            Rect::new(500.0, 380.0, 80.0, 28.0),
            Some(ID_SHEET),
        ));
    }
    if m.deleted.is_some() {
        let says = (ID_DELETED, Role::StaticText, "Deleted 1 note");
        let undoes = (ID_UNDO, Role::Button, "Undo");
        for ((id, role, label), x) in [(says, 420.0), (undoes, 560.0)] {
            let frame = Rect::new(x, 660.0, 120.0, 28.0);
            v.push(el(id, n, role, label, frame, Some(ID_WINDOW)));
        }
    }
    let t = TERM_PID;
    v.push(el(
        ID_TERM_WINDOW,
        t,
        Role::Window,
        "Terminal",
        TERM_WINDOW,
        None,
    ));
    v.push(El {
        value: Some(m.terminal.clone()),
        ..el(
            ID_SHELL,
            t,
            Role::TextArea,
            "shell",
            Rect::new(170.0, 190.0, 680.0, 400.0),
            Some(ID_TERM_WINDOW),
        )
    });
    if let Some((id, dy)) = m.shifted
        && let Some(e) = v.iter_mut().find(|e| e.id == id)
    {
        e.frame.y += dy;
    }
    v
}

/// Diff two views into AX notifications.
fn diff_views(old: &[El], new: &[El]) -> Notes {
    let mut out = Vec::new();
    for o in old {
        if !new.iter().any(|n| n.id == o.id) {
            out.push((AxNotification::ElementDestroyed, Some(o.id), o.pid));
        }
    }
    for n in new {
        match old.iter().find(|o| o.id == n.id) {
            None => out.push((AxNotification::Created, Some(n.id), n.pid)),
            Some(o) => {
                if o.label != n.label {
                    out.push((AxNotification::TitleChanged, Some(n.id), n.pid));
                }
                if o.value != n.value {
                    out.push((AxNotification::ValueChanged, Some(n.id), n.pid));
                }
            }
        }
    }
    out
}

/// Modeled output latency of the simulated sound device: from a sample
/// leaving the render callback to it leaving the speaker.
pub const SIM_OUTPUT_LATENCY_NS: u64 = 5_000_000;

/// The simulated sound device: one running stream at a time.
#[derive(Default)]
struct SimAudio {
    /// Which stream runs (a stale handle stops nothing).
    stream: u64,
    sink: Option<AudioSink>,
    reader: Option<PlaybackReader>,
    capture_rate: u32,
    /// What left the speaker since the last [`SimDesktop::take_heard`].
    heard: Vec<f32>,
}

/// The simulated desktop.
pub struct SimDesktop {
    cfg: SimConfig,
    world: Mutex<World>,
    router: OnceLock<Arc<EventRouter>>,
    me: Weak<SimDesktop>,
    audio: Mutex<SimAudio>,
    /// The sound device's clock (ns): it moves only with the device.
    audio_clock: AtomicU64,
}

impl std::fmt::Debug for SimDesktop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SimDesktop").finish_non_exhaustive()
    }
}

impl SimDesktop {
    pub fn new(cfg: SimConfig) -> Arc<Self> {
        let model = Model {
            notes: vec![
                Note {
                    uid: 1,
                    title: "Groceries".into(),
                    body: "eggs, milk, coffee".into(),
                },
                Note {
                    uid: 2,
                    title: "Q4 revenue deck".into(),
                    body: "slides 1-12, check EMEA numbers".into(),
                },
                Note {
                    uid: 3,
                    title: "Trip ideas".into(),
                    body: "Lisbon in May?".into(),
                },
            ],
            next_uid: 4,
            query: String::new(),
            applied_query: String::new(),
            selected: Some(1),
            sheet: false,
            deleted: None,
            terminal: "Last login: Mon Dec 14 09:12:01 on ttys001\nuser@mac ~ % ".into(),
            front: NOTES_PID,
            shifted: None,
        };
        let els = layout(&model);
        Arc::new_cyclic(|me| Self {
            cfg,
            world: Mutex::new(World {
                model,
                els,
                focus: Some(ID_SEARCH),
                cursor: Point::new(700.0, 800.0),
                os_keys: Vec::new(),
                os_buttons: Vec::new(),
                mouse_down_on: None,
                select_all: false,
                anims: Vec::new(),
                frame_no: 0,
                log: Vec::new(),
                overlay: Vec::new(),
                review: None,
                pending: Vec::new(),
                muted: false,
                mute_changes: 0,
                pictures: 0,
                painted: Vec::new(),
            }),
            router: OnceLock::new(),
            me: me.clone(),
            audio: Mutex::new(SimAudio::default()),
            audio_clock: AtomicU64::new(0),
        })
    }

    pub fn config(&self) -> &SimConfig {
        &self.cfg
    }

    /// The simulated sound output: muted, and how many times it changed.
    pub fn sound(&self) -> (bool, u32) {
        let w = self.w();
        (w.muted, w.mute_changes)
    }

    /// Connect the event router (once).
    pub fn attach(&self, router: Arc<EventRouter>) {
        let _ = self.router.set(router);
    }

    fn w(&self) -> MutexGuard<'_, World> {
        self.world.lock().unwrap_or_else(|e| e.into_inner())
    }

    async fn delay(&self, d: Duration) {
        if !d.is_zero() {
            tokio::time::sleep(d).await;
        }
    }

    fn emit(&self, notes: Notes) {
        if let Some(r) = self.router.get() {
            for (n, id, pid) in notes {
                r.ax_notification(ElementSource::Sim, n, id, Some(pid));
            }
        }
    }

    fn log_locked(w: &mut World, e: SimLog) {
        w.log.push((Instant::now(), e));
    }

    /// Re-layout after a model change; returns notifications (diff + queued)
    /// and starts animations. Callers emit the result after dropping the lock.
    fn relayout(&self, w: &mut World, animate: Option<Rect>) -> Notes {
        let new = layout(&w.model);
        let mut notes = diff_views(&w.els, &new);
        notes.append(&mut w.pending);
        let structural = notes.iter().any(|(n, _, _)| {
            matches!(
                n,
                AxNotification::Created | AxNotification::ElementDestroyed
            )
        });
        w.els = new;
        if let Some(f) = w.focus
            && !w.els.iter().any(|e| e.id == f)
        {
            w.focus = None;
        }
        if let Some(r) = animate.or(structural.then_some(LIST_RECT)) {
            w.anims.push((r, Instant::now() + self.cfg.animation));
        }
        notes
    }

    /// Mutate the model now.
    fn mutate(&self, animate: Option<Rect>, f: impl FnOnce(&mut World)) {
        let notes = {
            let mut w = self.w();
            f(&mut w);
            self.relayout(&mut w, animate)
        };
        self.emit(notes);
    }

    /// The app reacts to an input after its reaction time. Callers hold the
    /// world lock (`w`), so an immediate reaction (zero reaction time, or no
    /// runtime to defer on) is applied to `w` in place — never by re-locking,
    /// which would self-deadlock — and the caller's `relayout` emits it. A
    /// deferred reaction runs on its own task via `mutate`, after the
    /// caller's lock is long gone.
    fn later_locked(
        &self,
        w: &mut World,
        animate: Option<Rect>,
        f: impl FnOnce(&mut World) + Send + 'static,
    ) {
        let delay = self.cfg.app_reaction;
        if !delay.is_zero()
            && let (Ok(h), Some(me)) = (tokio::runtime::Handle::try_current(), self.me.upgrade())
        {
            h.spawn(async move {
                tokio::time::sleep(delay).await;
                me.mutate(animate, f);
            });
            return;
        }
        f(w);
        if let Some(r) = animate {
            w.anims.push((r, Instant::now() + self.cfg.animation));
        }
    }

    /// Move keyboard focus, queuing `AXFocusedUIElementChanged`.
    fn focus_locked(w: &mut World, id: u64) {
        if w.focus == Some(id) {
            return;
        }
        let pid = w
            .els
            .iter()
            .find(|e| e.id == id)
            .map_or(NOTES_PID, |e| e.pid);
        w.focus = Some(id);
        Self::log_locked(w, SimLog::Focused { id });
        w.pending
            .push((AxNotification::FocusedElementChanged, Some(id), pid));
    }

    /// Bring an app to the front, queuing `AXApplicationActivated`.
    fn activate_locked(w: &mut World, pid: i32) {
        if w.model.front != pid {
            w.model.front = pid;
            Self::log_locked(w, SimLog::AppActivated(name_for(pid).into()));
        }
        w.pending
            .push((AxNotification::ApplicationActivated, None, pid));
    }

    fn is_silent(&self, pid: i32) -> bool {
        self.cfg.notes_is_silent && pid == NOTES_PID
    }

    fn app_ctx(m: &Model, pid: i32) -> AppContext {
        if pid == TERM_PID {
            AppContext {
                bundle_id: Some(TERMINAL_BUNDLE.into()),
                name: "Terminal".into(),
                pid: Some(TERM_PID),
                window_title: Some("user — zsh — 80×24".into()),
                url: None,
            }
        } else {
            let title = m
                .selected
                .and_then(|u| m.notes.iter().find(|n| n.uid == u))
                .map(|n| n.title.clone());
            AppContext {
                bundle_id: Some(NOTES_BUNDLE.into()),
                name: "Notes Fixture".into(),
                pid: Some(NOTES_PID),
                window_title: Some(format!("Notes — {}", title.unwrap_or_default())),
                url: None,
            }
        }
    }

    /// The element `id`, also a command in a closed menu, which is nowhere.
    fn find(w: &World, id: u64) -> Option<El> {
        let shown = w.els.iter().find(|e| e.id == id).cloned();
        shown.or_else(|| {
            let all = menus(&w.model).commands;
            let c = all.into_iter().find(|c| c.handle == id)?;
            Some(El {
                enabled: c.enabled,
                ..el(
                    id,
                    NOTES_PID,
                    Role::MenuItem,
                    &c.label,
                    Rect::default(),
                    None,
                )
            })
        })
    }

    fn live(w: &World, id: u64) -> Option<LiveElement> {
        let e = Self::find(w, id)?;
        let parent_label = e
            .parent
            .and_then(|p| w.els.iter().find(|x| x.id == p))
            .map(|p| p.label.clone());
        Some(LiveElement {
            role: e.role.clone(),
            label: e.label.clone(),
            value: if e.secure { None } else { e.value.clone() },
            frame: e.frame,
            placed: true,
            enabled: e.enabled,
            focused: w.focus == Some(id),
            secure: e.secure,
            parent_label,
            autocomplete: None,
            input_type: None,
            by_keys: false,
            identity: e.id,
            handle: NativeHandle(e.id),
            app: Self::app_ctx(&w.model, e.pid),
        })
    }

    /// The same, as this desktop tells it.
    fn told(&self, w: &World, id: u64) -> Option<LiveElement> {
        let mut l = Self::live(w, id)?;
        if self.cfg.hides_places {
            l.frame = Self::in_window(l.frame, l.app.pid);
            l.placed = false;
        }
        Some(l)
    }

    fn in_window(f: Rect, pid: Option<i32>) -> Rect {
        let window = match pid {
            Some(TERM_PID) => TERM_WINDOW,
            _ => NOTES_WINDOW,
        };
        Rect::new(f.x - window.x, f.y - window.y, f.w, f.h)
    }

    fn hit(w: &World, p: Point) -> Option<u64> {
        let front = w.model.front;
        let in_front_window = if front == TERM_PID {
            TERM_WINDOW.contains(p)
        } else {
            NOTES_WINDOW.contains(p)
        };
        let pid = if in_front_window {
            front
        } else if front == TERM_PID {
            NOTES_PID
        } else {
            TERM_PID
        };
        w.els
            .iter()
            .filter(|e| e.pid == pid && e.frame.contains(p))
            .min_by(|a, b| a.frame.area().total_cmp(&b.frame.area()))
            .map(|e| e.id)
    }

    fn press_locked(&self, w: &mut World, id: u64) -> Result<(), PlatformError> {
        let e = Self::find(w, id).ok_or(PlatformError::ElementGone)?;
        Self::log_locked(
            w,
            SimLog::Pressed {
                id,
                label: e.label.clone(),
            },
        );
        if !e.enabled {
            return Ok(());
        }
        let undoes = self.cfg.undoes_deletions;
        match id {
            ID_CLEAR_SEARCH_COMMAND => self.later_locked(w, Some(LIST_RECT), |w| {
                w.model.query.clear();
                w.model.applied_query.clear();
            }),
            ID_NEW_NOTE | ID_NEW_NOTE_COMMAND => self.later_locked(w, None, |w| {
                let uid = w.model.next_uid;
                w.model.next_uid += 1;
                w.model.notes.insert(
                    0,
                    Note {
                        uid,
                        title: "New Note".into(),
                        body: String::new(),
                    },
                );
                w.model.selected = Some(uid);
                Self::focus_locked(w, ID_BODY);
                Self::log_locked(w, SimLog::NoteCreated("New Note".into()));
            }),
            ID_SHARE => self.later_locked(w, Some(SHEET_RECT), |w| w.model.sheet = true),
            ID_CANCEL => self.later_locked(w, Some(SHEET_RECT), |w| w.model.sheet = false),
            ID_SEND => self.later_locked(w, Some(SHEET_RECT), |w| {
                w.model.sheet = false;
                let title = w
                    .model
                    .selected
                    .and_then(|u| w.model.notes.iter().find(|n| n.uid == u))
                    .map(|n| n.title.clone());
                Self::log_locked(w, SimLog::MessageSent(title.unwrap_or_default()));
            }),
            ID_DELETE => self.later_locked(w, None, move |w| {
                if let Some(u) = w.model.selected.take()
                    && let Some(i) = w.model.notes.iter().position(|n| n.uid == u)
                {
                    let n = w.model.notes.remove(i);
                    Self::log_locked(w, SimLog::NoteDeleted(n.title.clone()));
                    w.model.deleted = undoes.then_some(n);
                }
            }),
            ID_UNDO => self.later_locked(w, None, |w| {
                w.model.selected = w.model.deleted.as_ref().map(|n| n.uid);
                w.model.notes.extend(w.model.deleted.take());
            }),
            r if r >= ROW_BASE => {
                let uid = r - ROW_BASE;
                self.later_locked(w, Some(Rect::new(360.0, 170.0, 520.0, 500.0)), move |w| {
                    w.model.selected = Some(uid)
                });
            }
            _ => {}
        }
        Ok(())
    }

    fn set_text_locked(&self, w: &mut World, id: u64, value: String) -> Result<(), PlatformError> {
        let e = w
            .els
            .iter()
            .find(|e| e.id == id)
            .ok_or(PlatformError::ElementGone)?;
        if !e.role.is_text_input() {
            return Err(PlatformError::Unsupported(format!(
                "{} has no settable value",
                e.role
            )));
        }
        Self::log_locked(
            w,
            SimLog::ValueSet {
                id,
                value: value.clone(),
            },
        );
        match id {
            ID_SEARCH => {
                w.model.query = value.clone();
                self.later_locked(w, Some(LIST_RECT), move |w| w.model.applied_query = value);
            }
            ID_BODY => {
                if let Some(u) = w.model.selected
                    && let Some(n) = w.model.notes.iter_mut().find(|n| n.uid == u)
                {
                    n.body = value;
                }
            }
            ID_SHELL => w.model.terminal = value,
            _ => {}
        }
        Ok(())
    }

    fn value_of(w: &World, id: u64) -> String {
        w.els
            .iter()
            .find(|e| e.id == id)
            .and_then(|e| e.value.clone())
            .unwrap_or_default()
    }

    fn focused_in(w: &World, dest: KeyDest) -> Option<u64> {
        let f = w.focus?;
        let pid = w.els.iter().find(|e| e.id == f)?.pid;
        match dest {
            KeyDest::Hid if pid == w.model.front => Some(f),
            KeyDest::Pid(p) if p == pid => Some(f),
            _ => None,
        }
    }

    /// The shell runs the current line (as a tty does on CR / LF / ^O).
    fn shell_execute_locked(w: &mut World) {
        let buf = w.model.terminal.clone();
        let line = buf.lines().last().unwrap_or("").to_string();
        let cmd = line
            .rsplit_once("% ")
            .map_or(line.as_str(), |(_, c)| c)
            .to_string();
        Self::log_locked(w, SimLog::CommandExecuted(cmd));
        w.model.terminal = buf + "\nuser@mac ~ % ";
    }

    /// Text reaching the shell's line editor, as a tty delivers it: line
    /// terminators (CR, LF, ^O) run the line, other control codes are
    /// consumed.
    fn shell_input_locked(w: &mut World, text: &str) {
        for c in text.chars() {
            match c {
                '\r' | '\n' | '\u{000F}' => Self::shell_execute_locked(w),
                c if c.is_control() => {}
                c => w.model.terminal.push(c),
            }
        }
    }

    fn type_locked(&self, w: &mut World, dest: KeyDest, text: &str) {
        let Some(f) = Self::focused_in(w, dest) else {
            return;
        };
        if !w.els.iter().any(|e| e.id == f && e.role.is_text_input()) {
            return;
        }
        if f == ID_SHELL {
            Self::shell_input_locked(w, text);
            w.select_all = false;
            return;
        }
        let mut v = if w.select_all {
            String::new()
        } else {
            Self::value_of(w, f)
        };
        w.select_all = false;
        v.push_str(text);
        let _ = self.set_text_locked(w, f, v);
    }

    fn key_down_locked(&self, w: &mut World, key: Key, dest: KeyDest) {
        let cmd = w.os_keys.contains(&Key::Modifier(Modifier::Command));
        let ctrl = w.os_keys.contains(&Key::Modifier(Modifier::Control));
        let focus = Self::focused_in(w, dest);
        // A terminal runs the line on Return with any modifiers and on the
        // control codes ^M (CR), ^J (LF) and ^O (bash/zsh accept-line).
        if focus == Some(ID_SHELL)
            && (key == Key::Named(NamedKey::Return)
                || (ctrl && matches!(key, Key::Char('m' | 'j' | 'o'))))
        {
            Self::shell_execute_locked(w);
            return;
        }
        match key {
            Key::Char('a') if cmd => w.select_all = true,
            Key::Char('n') if cmd && w.model.front == NOTES_PID => {
                let _ = self.press_locked(w, ID_NEW_NOTE);
            }
            Key::Char(_) if cmd || ctrl => {}
            Key::Char(c) => self.type_locked(w, dest, &c.to_string()),
            Key::Named(NamedKey::Space) if !cmd => self.type_locked(w, dest, " "),
            Key::Named(NamedKey::Delete) => {
                if let Some(f) = focus {
                    let mut v = Self::value_of(w, f);
                    if w.select_all {
                        v.clear();
                    } else {
                        v.pop();
                    }
                    w.select_all = false;
                    let _ = self.set_text_locked(w, f, v);
                }
            }
            Key::Named(NamedKey::Escape) if w.model.sheet => {
                self.later_locked(w, Some(SHEET_RECT), |w| w.model.sheet = false)
            }
            Key::Named(NamedKey::Return) => match focus {
                Some(ID_SEARCH) => {
                    self.later_locked(w, Some(Rect::new(360.0, 170.0, 520.0, 500.0)), |w| {
                        w.model.applied_query = w.model.query.clone();
                        let q = w.model.applied_query.to_lowercase();
                        if let Some(n) = w
                            .model
                            .notes
                            .iter()
                            .find(|n| n.title.to_lowercase().contains(&q))
                        {
                            w.model.selected = Some(n.uid);
                        }
                    })
                }
                Some(ID_BODY) => {
                    let v = Self::value_of(w, ID_BODY) + "\n";
                    let _ = self.set_text_locked(w, ID_BODY, v);
                }
                _ => {}
            },
            Key::Named(NamedKey::Tab) => {
                let order = [ID_SEARCH, ID_BODY];
                let next = match w.focus {
                    Some(ID_SEARCH) => order[1],
                    _ => order[0],
                };
                Self::focus_locked(w, next);
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------ test hooks

    pub fn log(&self) -> Vec<SimLog> {
        self.w().log.iter().map(|(_, l)| l.clone()).collect()
    }

    pub fn log_with_times(&self) -> Vec<(Instant, SimLog)> {
        self.w().log.clone()
    }

    pub fn overlay_log(&self) -> Vec<(Instant, OverlayCommand)> {
        self.w().overlay.clone()
    }

    pub fn os_held_keys(&self) -> Vec<Key> {
        self.w().os_keys.clone()
    }

    pub fn os_held_buttons(&self) -> Vec<MouseButton> {
        self.w().os_buttons.clone()
    }

    pub fn cursor(&self) -> Point {
        self.w().cursor
    }

    pub fn note_titles(&self) -> Vec<String> {
        self.w()
            .model
            .notes
            .iter()
            .map(|n| n.title.clone())
            .collect()
    }

    pub fn visible_rows(&self) -> Vec<String> {
        self.w()
            .els
            .iter()
            .filter(|e| e.role == Role::Row)
            .map(|e| e.label.clone())
            .collect()
    }

    pub fn query(&self) -> String {
        self.w().model.query.clone()
    }

    pub fn selected_title(&self) -> Option<String> {
        let w = self.w();
        w.model
            .selected
            .and_then(|u| w.model.notes.iter().find(|n| n.uid == u))
            .map(|n| n.title.clone())
    }

    pub fn terminal_buffer(&self) -> String {
        self.w().model.terminal.clone()
    }

    pub fn sheet_open(&self) -> bool {
        self.w().model.sheet
    }

    pub fn focused_id(&self) -> Option<u64> {
        self.w().focus
    }

    /// The app in front; 0 for none (an empty desktop).
    pub fn set_front(&self, pid: i32) {
        self.mutate(None, |w| Self::activate_locked(w, pid));
    }

    pub fn set_focus(&self, id: u64) {
        self.mutate(None, |w| Self::focus_locked(w, id));
    }

    /// Shift an element without any notification (a silent layout change).
    pub fn shift_silently(&self, id: u64, dy: f64) {
        let mut w = self.w();
        w.model.shifted = Some((id, dy));
        w.els = layout(&w.model);
    }

    /// Change the model now (with notifications), e.g. another process
    /// renaming a note.
    pub fn rename_note(&self, old: &str, new: &str) {
        let (old, new) = (old.to_string(), new.to_string());
        self.mutate(None, move |w| {
            if let Some(n) = w.model.notes.iter_mut().find(|n| n.title == old) {
                n.title = new;
            }
        });
    }

    /// Add a note at the end of the list now (with notifications), e.g.
    /// one synced from another device.
    pub fn add_note(&self, title: &str, body: &str) {
        let (title, body) = (title.to_string(), body.to_string());
        self.mutate(None, move |w| {
            let uid = w.model.next_uid;
            w.model.next_uid += 1;
            w.model.notes.push(Note { uid, title, body });
        });
    }

    /// Every note's title and body, in list order.
    pub fn notes(&self) -> Vec<(String, String)> {
        self.w()
            .model
            .notes
            .iter()
            .map(|n| (n.title.clone(), n.body.clone()))
            .collect()
    }

    /// Element id by label (any app).
    pub fn id_of(&self, label: &str) -> Option<u64> {
        self.w().els.iter().find(|e| e.label == label).map(|e| e.id)
    }

    // ------------------------------------------------------------ rendering

    /// One period of the sound device. The capture callback delivers
    /// `mic` (at the stream's capture rate) and the clock advances by its
    /// duration. Then the render callback pulls as long a stretch of the
    /// playback ring, to leave the speaker after
    /// [`SIM_OUTPUT_LATENCY_NS`]. So a flush requested during the capture
    /// is heard one period plus the output latency later, a conservative
    /// model of a duplex device. `false` if no stream runs.
    pub fn audio_period(&self, mic: &[f32]) -> bool {
        let mut a = self.audio.lock().unwrap_or_else(|e| e.into_inner());
        let rate = u64::from(a.capture_rate.max(1));
        let Some(sink) = a.sink.as_mut() else {
            return false;
        };
        sink(mic);
        let now = self
            .audio_clock
            .fetch_add(mic.len() as u64 * 1_000_000_000 / rate, Ordering::AcqRel)
            + mic.len() as u64 * 1_000_000_000 / rate;
        let mut out = Vec::new();
        if let Some(r) = a.reader.as_mut() {
            out.resize(
                (mic.len() as u64 * u64::from(r.rate()) / rate) as usize,
                0.0,
            );
            r.render(&mut out, now + SIM_OUTPUT_LATENCY_NS);
        }
        a.heard.extend(out);
        true
    }

    /// What left the speaker since the last call, at the playback ring's
    /// rate.
    pub fn take_heard(&self) -> Vec<f32> {
        std::mem::take(&mut self.audio.lock().unwrap_or_else(|e| e.into_inner()).heard)
    }

    /// Draw `text` at `frame` without giving it an element, like text on
    /// a canvas.
    pub fn paint_text(&self, text: &str, frame: Rect) {
        self.w().painted.push((text.to_string(), frame));
    }

    /// How many screenshots were taken so far.
    pub fn pictures_taken(&self) -> u32 {
        self.w().pictures
    }

    pub fn frame_size(&self) -> (u32, u32) {
        let w = self.cfg.frame_width.max(16);
        let h = ((f64::from(w) * self.cfg.screen.h / self.cfg.screen.w).round() as u32).max(16);
        (w, h)
    }

    /// Render the current view into `buf` (luma, `width × height`).
    pub fn render(&self, buf: &mut [u8], width: u32, height: u32) {
        let now = Instant::now();
        let mut w = self.w();
        w.frame_no += 1;
        let frame_no = w.frame_no;
        w.anims.retain(|(_, until)| *until > now);
        let sx = f64::from(width) / self.cfg.screen.w;
        let sy = f64::from(height) / self.cfg.screen.h;
        buf.fill(30);
        let mut fill = |r: Rect, f: &dyn Fn(u32, u32) -> u8| {
            let x0 = ((r.x - self.cfg.screen.x) * sx).floor().max(0.0) as u32;
            let y0 = ((r.y - self.cfg.screen.y) * sy).floor().max(0.0) as u32;
            let x1 = (((r.max_x() - self.cfg.screen.x) * sx).ceil().max(0.0) as u32).min(width);
            let y1 = (((r.max_y() - self.cfg.screen.y) * sy).ceil().max(0.0) as u32).min(height);
            for y in y0..y1 {
                for x in x0..x1 {
                    buf[(y * width + x) as usize] = f(x, y);
                }
            }
        };
        // Back window first, then the front one.
        let front = w.model.front;
        for pass in [false, true] {
            for e in w.els.iter().filter(|e| (e.pid == front) == pass) {
                let base: u8 = match e.role {
                    Role::Window => 60,
                    Role::Button => 120,
                    Role::Row => 150,
                    Role::List => 80,
                    Role::Dialog => 100,
                    _ => 200,
                };
                let lum = base.saturating_add(if w.focus == Some(e.id) { 40 } else { 0 });
                fill(e.frame, &|_, _| lum);
                if let Some(v) = &e.value
                    && !e.secure
                {
                    // Text renders as a bar proportional to its length.
                    let len = v.chars().count().min(200) as f64;
                    let bar = Rect::new(
                        e.frame.x + 4.0,
                        e.frame.y + 8.0,
                        (len * 6.0).min(e.frame.w - 8.0),
                        12.0,
                    );
                    if bar.w > 0.0 {
                        fill(bar, &|_, _| 40);
                    }
                }
            }
        }
        for (_, r) in &w.painted {
            fill(*r, &|_, _| 220);
        }
        for (r, _) in &w.anims {
            fill(*r, &|x, y| {
                (60 + ((frame_no * 53 + u64::from(x) * 7 + u64::from(y) * 3) % 150)) as u8
            });
        }
        if self.cfg.busy_banner {
            fill(BANNER_RECT, &|x, _| {
                if (u64::from(x) + frame_no * 3) % 12 < 6 {
                    230
                } else {
                    20
                }
            });
        }
    }

    /// Spawn the capture loop feeding `router.frame()` at the configured fps.
    pub fn spawn_frames(self: &Arc<Self>, router: Arc<EventRouter>) -> tokio::task::JoinHandle<()> {
        let me = self.clone();
        tokio::spawn(async move {
            let (w, h) = me.frame_size();
            let mut buf = vec![0u8; (w * h) as usize];
            let mut seq = 0u64;
            let mut tick =
                tokio::time::interval(Duration::from_secs_f64(1.0 / f64::from(me.cfg.fps.max(1))));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                me.render(&mut buf, w, h);
                seq += 1;
                let view = LumaView {
                    width: w,
                    height: h,
                    stride: w as usize,
                    data: &buf,
                    seq,
                    region: me.cfg.screen,
                    hints: None,
                };
                router.frame(&view);
            }
        })
    }
}

impl PlatformAccessibility for SimDesktop {
    fn name(&self) -> &'static str {
        "sim"
    }

    fn snapshot<'a>(&'a self, scope: &'a ObserveScope) -> PlatformFuture<'a, Vec<RawSnapshot>> {
        Box::pin(async move {
            let n = self.w().els.len() as u32;
            self.delay(self.cfg.ax_snapshot_base + self.cfg.ax_snapshot_per_element * n)
                .await;
            let w = self.w();
            let pid = scope.pid.unwrap_or(w.model.front);
            if pid == 0 || self.is_silent(pid) {
                return Err(PlatformError::NotFound("no window is active".into()));
            }
            let els: Vec<&El> = w.els.iter().filter(|e| e.pid == pid).collect();
            let index_of = |id: u64| els.iter().position(|e| e.id == id).map(|i| i as u32);
            let mut elements: Vec<RawElement> = els
                .iter()
                .map(|e| RawElement {
                    handle: NativeHandle(e.id),
                    identity: e.id,
                    role: e.role.clone(),
                    label: e.label.clone(),
                    value: e.value.clone(),
                    frame: match self.cfg.hides_places {
                        true => Self::in_window(e.frame, Some(pid)),
                        false => e.frame,
                    },
                    enabled: e.enabled,
                    focused: w.focus == Some(e.id),
                    selected: false,
                    secure: e.secure,
                    parent: e.parent.and_then(index_of),
                })
                .collect();
            if let Some(look) = scope.menus.as_ref().filter(|_| pid == NOTES_PID) {
                let bar = || self.cfg.closed_menus.then(|| menus(&w.model));
                add_commands(look, &mut elements, bar);
            }
            Ok(vec![RawSnapshot {
                source: ElementSource::Sim,
                app: Self::app_ctx(&w.model, pid),
                elements,
            }])
        })
    }

    fn has_closed_menus(&self) -> bool {
        self.cfg.closed_menus
    }

    fn read_live(&self, handle: NativeHandle) -> PlatformFuture<'_, LiveElement> {
        Box::pin(async move {
            self.delay(self.cfg.ax_call).await;
            self.told(&self.w(), handle.0)
                .ok_or(PlatformError::ElementGone)
        })
    }

    fn perform(&self, handle: NativeHandle, op: ElementOp) -> PlatformFuture<'_, ()> {
        Box::pin(async move {
            self.delay(self.cfg.ax_perform).await;
            let id = handle.0;
            let notes = {
                let mut w = self.w();
                if Self::find(&w, id).is_none() {
                    return Err(PlatformError::ElementGone);
                }
                match op {
                    ElementOp::Press | ElementOp::Open if self.cfg.presses_nothing => {
                        return Err(PlatformError::unsupported("this app presses nothing"));
                    }
                    // Opening a note is selecting it.
                    ElementOp::Press | ElementOp::Open => self.press_locked(&mut w, id)?,
                    ElementOp::ShowMenu => {
                        return Err(PlatformError::unsupported("context menus in sim"));
                    }
                    ElementOp::Focus if self.cfg.focuses_nothing => {
                        return Err(PlatformError::unsupported("this app focuses nothing"));
                    }
                    ElementOp::Focus => Self::focus_locked(&mut w, id),
                    // Terminal.app's text area is not AX-settable; inserted
                    // text reaches the line editor like typing.
                    ElementOp::SetValue(_) if id == ID_SHELL => {
                        return Err(PlatformError::unsupported(
                            "the terminal's text is not settable",
                        ));
                    }
                    ElementOp::InsertText(t) if id == ID_SHELL => {
                        Self::shell_input_locked(&mut w, &t)
                    }
                    ElementOp::SetValue(v) => self.set_text_locked(&mut w, id, v)?,
                    ElementOp::InsertText(t) => {
                        let v = Self::value_of(&w, id) + &t;
                        self.set_text_locked(&mut w, id, v)?;
                    }
                    ElementOp::ScrollBy { .. } => {
                        return Err(PlatformError::unsupported("semantic scroll in sim"));
                    }
                    ElementOp::Raise => {
                        let pid = w
                            .els
                            .iter()
                            .find(|e| e.id == id)
                            .map_or(NOTES_PID, |e| e.pid);
                        Self::activate_locked(&mut w, pid);
                    }
                }
                self.relayout(&mut w, None)
            };
            self.emit(notes);
            Ok(())
        })
    }

    fn focused(&self) -> PlatformFuture<'_, Option<LiveElement>> {
        Box::pin(async move {
            self.delay(self.cfg.ax_call).await;
            let w = self.w();
            Ok(Self::focused_in(&w, KeyDest::Hid).and_then(|f| self.told(&w, f)))
        })
    }

    fn holders(&self, handle: NativeHandle) -> PlatformFuture<'_, Vec<Holder>> {
        Box::pin(async move {
            self.delay(self.cfg.ax_call).await;
            let w = self.w();
            let mut at = Some(Self::find(&w, handle.0).ok_or(PlatformError::ElementGone)?);
            let mut all = Vec::new();
            while let Some(e) = at {
                all.push(Holder {
                    handle: NativeHandle(e.id),
                    identity: e.id,
                    role: e.role.clone(),
                });
                at = e.parent.and_then(|p| Self::find(&w, p));
            }
            Ok(all)
        })
    }

    fn hit_test(&self, at: Point) -> PlatformFuture<'_, Option<LiveElement>> {
        Box::pin(async move {
            self.delay(self.cfg.ax_call).await;
            let w = self.w();
            if self.cfg.hides_places {
                return Err(PlatformError::Blind);
            }
            Ok(Self::hit(&w, at).and_then(|id| Self::live(&w, id)))
        })
    }

    fn sees_places(&self) -> PlatformFuture<'_, bool> {
        Box::pin(async { Ok(!self.cfg.hides_places) })
    }

    fn frontmost(&self) -> PlatformFuture<'_, AppContext> {
        Box::pin(async move {
            self.delay(self.cfg.ax_call / 3).await;
            let w = self.w();
            match w.model.front {
                pid if pid == 0 || self.is_silent(pid) => {
                    Err(PlatformError::NotFound("no window is active".into()))
                }
                pid => Ok(Self::app_ctx(&w.model, pid)),
            }
        })
    }

    fn open_app<'a>(&'a self, name: &'a str) -> PlatformFuture<'a, AppContext> {
        Box::pin(async move {
            self.delay(self.cfg.ax_perform).await;
            let lower = name.to_lowercase();
            let pid = if lower.contains("terminal") {
                TERM_PID
            } else if lower.contains("notes") || name == NOTES_BUNDLE {
                NOTES_PID
            } else {
                return Err(PlatformError::NotFound(format!("no app named {name:?}")));
            };
            let (notes, ctx) = {
                let mut w = self.w();
                self.later_locked(&mut w, Some(TERM_WINDOW.union(&NOTES_WINDOW)), move |w| {
                    Self::activate_locked(w, pid)
                });
                (self.relayout(&mut w, None), Self::app_ctx(&w.model, pid))
            };
            self.emit(notes);
            if self.is_silent(pid) {
                return Ok(AppContext {
                    name: ctx.name,
                    ..AppContext::default()
                });
            }
            Ok(ctx)
        })
    }

    fn installed(&self) -> PlatformFuture<'_, Vec<String>> {
        Box::pin(async { Ok(vec!["Notes".into(), "Terminal".into()]) })
    }

    fn today(&self) -> PlatformFuture<'_, Option<String>> {
        Box::pin(async { Ok(Some("Thursday, December 24, 2026".into())) })
    }

    fn watch(&self, _pid: i32, router: Arc<EventRouter>) -> PlatformResult<StreamHandle> {
        self.attach(router);
        Ok(StreamHandle::noop())
    }
}

fn name_for(pid: i32) -> &'static str {
    if pid == TERM_PID {
        "Terminal"
    } else {
        "Notes Fixture"
    }
}

impl PlatformInput for SimDesktop {
    fn select_all(&self) -> KeyCombo {
        KeyCombo::new(Modifiers::from_list(&[Modifier::Command]), Key::Char('a'))
    }

    fn post_key(&self, key: Key, down: bool, dest: KeyDest) -> PlatformResult<()> {
        let notes = {
            let mut w = self.w();
            Self::log_locked(&mut w, SimLog::Key { key, down, dest });
            if down {
                w.os_keys.push(key);
                self.key_down_locked(&mut w, key, dest);
            } else if let Some(p) = w.os_keys.iter().rposition(|k| *k == key) {
                w.os_keys.remove(p);
            }
            self.relayout(&mut w, None)
        };
        self.emit(notes);
        Ok(())
    }

    fn post_text(&self, text: &str, dest: KeyDest) -> PlatformResult<()> {
        let notes = {
            let mut w = self.w();
            Self::log_locked(
                &mut w,
                SimLog::Text {
                    text: text.to_string(),
                    dest,
                },
            );
            self.type_locked(&mut w, dest, text);
            self.relayout(&mut w, None)
        };
        self.emit(notes);
        Ok(())
    }

    fn post_mouse(&self, ev: MouseEvent) -> PlatformResult<()> {
        let notes = {
            let mut w = self.w();
            Self::log_locked(&mut w, SimLog::Mouse(ev));
            w.cursor = ev.at;
            match ev.kind {
                MouseEventKind::Down(b) => {
                    w.os_buttons.push(b);
                    if b == MouseButton::Left {
                        w.mouse_down_on = Self::hit(&w, ev.at);
                    }
                }
                MouseEventKind::Up(b) => {
                    if let Some(p) = w.os_buttons.iter().rposition(|x| *x == b) {
                        w.os_buttons.remove(p);
                    }
                    // A left click lands on the element under both the press
                    // and the release.
                    let pressed_on = if b == MouseButton::Left {
                        w.mouse_down_on.take()
                    } else {
                        None
                    };
                    if let Some(id) = Self::hit(&w, ev.at)
                        && pressed_on == Some(id)
                    {
                        let role = w.els.iter().find(|e| e.id == id).map(|e| e.role.clone());
                        match role {
                            Some(r) if r.is_text_input() => Self::focus_locked(&mut w, id),
                            Some(_) => self.press_locked(&mut w, id)?,
                            None => {}
                        }
                    }
                }
                MouseEventKind::Move | MouseEventKind::Drag(_) => {}
            }
            self.relayout(&mut w, None)
        };
        self.emit(notes);
        Ok(())
    }

    fn post_scroll(&self, at: Point, dx: i32, dy: i32) -> PlatformResult<()> {
        let mut w = self.w();
        Self::log_locked(&mut w, SimLog::Scroll { at, dx, dy });
        Ok(())
    }

    fn cursor_position(&self) -> PlatformResult<Point> {
        Ok(self.w().cursor)
    }
}

impl PlatformOverlay for SimDesktop {
    fn apply(&self, cmd: OverlayCommand) -> PlatformResult<()> {
        let mut w = self.w();
        match &cmd {
            OverlayCommand::Review { card: Some(_) } => w.review = Some(REVIEW_CARD),
            OverlayCommand::Review { card: None } => w.review = None,
            _ => {}
        }
        w.overlay.push((Instant::now(), cmd));
        Ok(())
    }

    fn guard_rects(&self) -> Vec<Rect> {
        self.w().review.into_iter().collect()
    }
}

/// The simulated desktop has a sound output to mute, but no audio devices
/// to stream.
impl PlatformAudio for SimDesktop {
    /// The test drives the stream with [`SimDesktop::audio_period`].
    fn start_duplex(
        &self,
        cfg: AudioConfig,
        capture: Option<AudioSink>,
        playback: Option<PlaybackReader>,
    ) -> PlatformResult<AudioStream> {
        let mut a = self.audio.lock().unwrap_or_else(|e| e.into_inner());
        a.stream += 1;
        let stream = a.stream;
        let output_rate = playback.as_ref().map_or(0, PlaybackReader::rate);
        a.capture_rate = cfg.sample_rate;
        a.sink = capture;
        a.reader = playback;
        a.heard.clear();
        let me = self.me.clone();
        Ok(AudioStream {
            info: AudioStreamInfo {
                input_rate: a.sink.as_ref().map_or(0, |_| cfg.sample_rate),
                input_channels: 1,
                output_rate,
                voice_processing: cfg.voice_processing,
                output_latency_ns: SIM_OUTPUT_LATENCY_NS,
            },
            handle: StreamHandle::new(move || {
                if let Some(me) = me.upgrade() {
                    let mut a = me.audio.lock().unwrap_or_else(|e| e.into_inner());
                    if a.stream == stream {
                        a.sink = None;
                        a.reader = None;
                    }
                }
            }),
        })
    }

    fn clock_ns(&self) -> u64 {
        self.audio_clock.load(Ordering::Acquire)
    }

    fn microphone_access(&self) -> MicAccess {
        MicAccess::Unknown
    }

    fn output_muted(&self) -> PlatformResult<bool> {
        Ok(self.w().muted)
    }

    fn set_output_muted(&self, muted: bool) -> PlatformResult<bool> {
        let mut w = self.w();
        if w.muted == muted {
            return Ok(false);
        }
        w.muted = muted;
        w.mute_changes += 1;
        Ok(true)
    }
}

impl PlatformCapture for SimDesktop {
    fn displays(&self) -> PlatformResult<Vec<DisplayInfo>> {
        Ok(vec![DisplayInfo {
            id: 1,
            frame: self.cfg.screen,
            scale: 2.0,
            max_fps: self.cfg.fps,
        }])
    }

    fn start_frames(
        &self,
        _cfg: CaptureConfig,
        router: Arc<EventRouter>,
    ) -> PlatformResult<StreamHandle> {
        let me = self
            .me
            .upgrade()
            .ok_or_else(|| PlatformError::Backend("simulator dropped".into()))?;
        let task = me.spawn_frames(router);
        Ok(StreamHandle::new(move || task.abort()))
    }

    fn screenshot<'a>(
        &'a self,
        region: Rect,
        mask: &'a SecureFieldMask,
    ) -> PlatformFuture<'a, MaskedFrame> {
        Box::pin(async move {
            self.w().pictures += 1;
            let (fw, fh) = self.frame_size();
            let mut buf = vec![0u8; (fw * fh) as usize];
            self.render(&mut buf, fw, fh);
            let raw = RawFrame::new(
                fw,
                fh,
                fw as usize,
                PixelFormat::Luma8,
                buf,
                self.cfg.screen,
            )
            .ok_or_else(|| PlatformError::Backend("bad frame".into()))?;
            let full = mask.apply(raw);
            let px =
                deskmage_core::geometry::rect_to_image_pixels(&region, &self.cfg.screen, fw, fh)
                    .ok_or_else(|| PlatformError::NotFound("region is off-screen".into()))?;
            full.crop(px)
                .ok_or_else(|| PlatformError::NotFound("empty region".into()))
        })
    }

    fn reads_text(&self) -> bool {
        self.cfg.reads_text
    }

    /// Perfect recognition of the text drawn in `frame`: the front app's
    /// labels and painted text, except what lies under a blacked-out rect.
    fn recognize_text<'a>(&'a self, frame: &'a MaskedFrame) -> PlatformFuture<'a, Vec<OcrText>> {
        Box::pin(async move {
            let region = frame.region();
            let sx = region.w / f64::from(frame.width().max(1));
            let sy = region.h / f64::from(frame.height().max(1));
            let masked: Vec<Rect> = frame
                .masked_rects()
                .iter()
                .map(|r| {
                    Rect::new(
                        region.x + f64::from(r.x) * sx,
                        region.y + f64::from(r.y) * sy,
                        f64::from(r.w) * sx,
                        f64::from(r.h) * sy,
                    )
                })
                .collect();
            let w = self.w();
            let front = w.model.front;
            let drawn = w
                .els
                .iter()
                .filter(|e| e.pid == front && e.role != Role::Window && !e.label.is_empty())
                .map(|e| (e.label.clone(), e.frame))
                .chain(w.painted.iter().cloned());
            Ok(drawn
                .filter(|(_, r)| region.intersects(r) && !masked.iter().any(|m| m.intersects(r)))
                .map(|(text, frame)| OcrText {
                    text,
                    confidence: 0.98,
                    frame,
                })
                .collect())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deskmage_core::events::UiEventKind;
    use deskmage_core::frame::FramePipeline;
    use deskmage_core::keys::Modifiers;
    use deskmage_core::snapshot::SnapshotRegistry;

    /// Run `f` on its own thread and fail — instead of hanging the whole
    /// suite — if it does not finish: a re-entrant world lock self-deadlocks.
    fn must_finish(name: &'static str, f: impl FnOnce() + Send + 'static) {
        use std::sync::mpsc::RecvTimeoutError;
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            f();
            let _ = tx.send(());
        });
        match rx.recv_timeout(Duration::from_secs(20)) {
            Ok(()) => {}
            Err(RecvTimeoutError::Disconnected) => {
                if let Err(panic) = worker.join() {
                    std::panic::resume_unwind(panic);
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                panic!("{name}: did not finish within 20 s (self-deadlock)")
            }
        }
    }

    fn key(sim: &SimDesktop, k: Key, dest: KeyDest) {
        sim.post_key(k, true, dest).unwrap();
        sim.post_key(k, false, dest).unwrap();
    }

    fn click(sim: &SimDesktop, id: u64) {
        let at = sim
            .w()
            .els
            .iter()
            .find(|e| e.id == id)
            .map(|e| e.frame.center())
            .expect("element is laid out");
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            sim.post_mouse(MouseEvent {
                kind,
                at,
                click_count: 1,
                modifiers: Modifiers::default(),
            })
            .unwrap();
        }
    }

    /// Every synchronous input path, asserting each reaction landed.
    fn drive_inputs(sim: &SimDesktop) {
        let notes = KeyDest::Pid(NOTES_PID);
        let cmd = Key::Modifier(Modifier::Command);
        click(sim, ID_SHARE);
        assert!(sim.sheet_open(), "Share opens the sheet");
        key(sim, Key::Named(NamedKey::Escape), notes);
        assert!(!sim.sheet_open(), "Esc closes the sheet");
        click(sim, ID_SEARCH);
        assert_eq!(sim.focused_id(), Some(ID_SEARCH));
        sim.post_text("trip", notes).unwrap();
        assert_eq!(sim.visible_rows(), vec!["Trip ideas".to_string()]);
        key(sim, Key::Named(NamedKey::Return), notes);
        assert_eq!(sim.selected_title().as_deref(), Some("Trip ideas"));
        key(sim, Key::Named(NamedKey::Delete), notes);
        assert_eq!(sim.query(), "tri");
        sim.post_key(cmd, true, notes).unwrap();
        key(sim, Key::Char('a'), notes);
        sim.post_key(cmd, false, notes).unwrap();
        sim.post_text("q4", notes).unwrap();
        assert_eq!(sim.visible_rows(), vec!["Q4 revenue deck".to_string()]);
        click(sim, ROW_BASE + 2);
        assert_eq!(sim.selected_title().as_deref(), Some("Q4 revenue deck"));
        sim.post_key(cmd, true, notes).unwrap();
        key(sim, Key::Char('n'), notes);
        sim.post_key(cmd, false, notes).unwrap();
        assert_eq!(sim.note_titles()[0], "New Note");
        assert_eq!(
            sim.focused_id(),
            Some(ID_BODY),
            "a new note focuses its body"
        );
        key(sim, Key::Named(NamedKey::Tab), notes);
        assert_eq!(sim.focused_id(), Some(ID_SEARCH));
        click(sim, ID_DELETE);
        assert!(!sim.note_titles().contains(&"New Note".to_string()));
        sim.set_front(TERM_PID);
        sim.set_focus(ID_SHELL);
        sim.post_text("echo hi", KeyDest::Hid).unwrap();
        key(sim, Key::Named(NamedKey::Return), KeyDest::Hid);
        assert!(
            sim.log()
                .contains(&SimLog::CommandExecuted("echo hi".into()))
        );
        assert!(sim.os_held_keys().is_empty() && sim.os_held_buttons().is_empty());
    }

    /// Immediate app reactions (no runtime to defer on, or a zero reaction
    /// time) are applied in place under the caller's lock, on every input
    /// path; they used to re-lock the world and hang.
    #[test]
    fn immediate_reactions_never_self_deadlock() {
        must_finish("no runtime", || {
            drive_inputs(&SimDesktop::new(SimConfig::instant()))
        });
        must_finish("runtime, zero reaction time", || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap();
            rt.block_on(async {
                let sim = SimDesktop::new(SimConfig {
                    app_reaction: Duration::ZERO,
                    ..SimConfig::instant()
                });
                drive_inputs(&sim);
                sim.perform(NativeHandle(ID_SHARE), ElementOp::Press)
                    .await
                    .unwrap();
                assert!(sim.sheet_open());
                sim.perform(NativeHandle(ID_CANCEL), ElementOp::Press)
                    .await
                    .unwrap();
                assert!(!sim.sheet_open());
                sim.perform(NativeHandle(ID_SEARCH), ElementOp::Focus)
                    .await
                    .unwrap();
                sim.perform(NativeHandle(ID_SEARCH), ElementOp::SetValue("groc".into()))
                    .await
                    .unwrap();
                sim.perform(
                    NativeHandle(ID_SEARCH),
                    ElementOp::InsertText("eries".into()),
                )
                .await
                .unwrap();
                assert_eq!(sim.visible_rows(), vec!["Groceries".to_string()]);
                sim.perform(NativeHandle(ID_SHELL), ElementOp::Raise)
                    .await
                    .unwrap();
                assert_eq!(sim.w().model.front, TERM_PID);
                sim.open_app("Notes").await.unwrap();
                assert_eq!(sim.w().model.front, NOTES_PID);
            });
        });
    }

    #[test]
    fn focus_moves_and_activation_are_notified() {
        let sim = SimDesktop::new(SimConfig::instant());
        let router = EventRouter::new(
            Arc::new(Mutex::new(SnapshotRegistry::new())),
            FramePipeline::default(),
        );
        sim.attach(router.clone());
        let mut rx = router.bus().subscribe();
        click(&sim, ID_BODY);
        sim.set_front(TERM_PID);
        let mut got = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let UiEventKind::Ax {
                notification,
                identity,
                pid,
                ..
            } = ev.kind
            {
                got.push((notification, identity, pid));
            }
        }
        assert!(
            got.contains(&(
                AxNotification::FocusedElementChanged,
                Some(ID_BODY),
                Some(NOTES_PID)
            )),
            "{got:?}"
        );
        assert!(
            got.contains(&(AxNotification::ApplicationActivated, None, Some(TERM_PID))),
            "{got:?}"
        );
    }

    #[test]
    fn layout_diff_emits_structural_notifications() {
        let sim = SimDesktop::new(SimConfig::instant());
        let before = sim.w().els.clone();
        sim.mutate(None, |w| w.model.applied_query = "trip".into());
        let after = sim.w().els.clone();
        let notes = diff_views(&before, &after);
        assert!(
            notes
                .iter()
                .any(|(n, id, _)| *n == AxNotification::ElementDestroyed
                    && *id == Some(ROW_BASE + 1))
        );
        assert_eq!(sim.visible_rows(), vec!["Trip ideas".to_string()]);
    }

    #[test]
    fn typing_follows_focus_and_destination() {
        let sim = SimDesktop::new(SimConfig::instant());
        sim.set_focus(ID_SEARCH);
        sim.post_text("q4", KeyDest::Pid(NOTES_PID)).unwrap();
        assert_eq!(sim.query(), "q4");
        // Text for another process does not land in the notes app.
        sim.post_text("zz", KeyDest::Pid(TERM_PID)).unwrap();
        assert_eq!(sim.query(), "q4");
        assert_eq!(sim.visible_rows(), vec!["Q4 revenue deck".to_string()]);
    }

    #[test]
    fn secure_values_never_leave_the_sim() {
        let sim = SimDesktop::new(SimConfig::instant());
        sim.mutate(None, |w| {
            if let Some(e) = w.els.iter_mut().find(|e| e.id == ID_PASSWORD) {
                e.value = Some("hunter2".into());
            }
        });
        let live = SimDesktop::live(&sim.w(), ID_PASSWORD).unwrap();
        assert!(live.secure && live.value.is_none());
    }

    #[test]
    fn render_changes_with_banner_only_in_banner() {
        let sim = SimDesktop::new(SimConfig {
            busy_banner: true,
            ..SimConfig::instant()
        });
        let (w, h) = sim.frame_size();
        let mut a = vec![0u8; (w * h) as usize];
        let mut b = a.clone();
        sim.render(&mut a, w, h);
        sim.render(&mut b, w, h);
        let sx = f64::from(w) / 1470.0;
        let changed: Vec<usize> = (0..a.len()).filter(|i| a[*i] != b[*i]).collect();
        assert!(!changed.is_empty());
        for i in changed {
            let x = (i as u32 % w) as f64 / sx;
            assert!(
                x >= BANNER_RECT.x - 8.0,
                "change outside the banner at x={x}"
            );
        }
    }
}

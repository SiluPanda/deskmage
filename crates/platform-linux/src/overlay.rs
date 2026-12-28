//! The overlay on Linux: one override-redirect window over the X screen,
//! painted by deskmage from core's overlay scene (the pill, the agent's
//! cursor, highlights and the review card, laid out as on macOS).
//!
//! * Where a compositing manager runs (GNOME, KDE, Xfce, Cinnamon...),
//!   the window has a 32-bit visual and is translucent. Where none does
//!   (a bare tiling window manager), its shape is cut to what is drawn.
//! * Its input shape is empty, so every click passes through to the
//!   desktop, except over the review card. There, a click counts only
//!   from a physical device: XInput2 names the device of each click, and
//!   XTEST's (deskmage's own, or any program's) are never decisions.
//! * It repaints only what changed: a cursor step is a few hundred pixels.
//!
//! On Wayland the window goes through XWayland, which GNOME, KDE and the
//! wlroots desktops run for X programs. The wlr layer-shell protocol is
//! not used (GNOME does not offer it); without XWayland there is no
//! overlay, and the review card, which needs one, fails closed. There,
//! every click reaches XWayland from the compositor's one device, the
//! user's and a program's (the desktop portal's) alike, so XInput2 cannot
//! tell them apart: a click on the card counts only if the kernel heard a
//! physical press with it (read from its event devices, as Esc Esc is),
//! and no other click came with it ([`Pairing`]). The overlay is laid out
//! in the desktop's logical coordinates, which the portal's input uses,
//! even where XWayland's pixels are finer (a scaled display).

use std::collections::VecDeque;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use deskmage_core::geometry::{IRect, Point, Rect};
use deskmage_core::overlay::{Click, Dirty, Font, Motion, Scene};
use deskmage_core::platform::{
    OverlayCommand, PlatformError, PlatformOverlay, PlatformResult, ReviewCard, ReviewDecision,
    ReviewHandler, StreamHandle,
};
use mio::unix::SourceFd;
use mio::{Events, Interest, Poll, Token, Waker};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::Event;
use x11rb::protocol::shape::{ConnectionExt as _, SK, SO};
use x11rb::protocol::xinput::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{self, AtomEnum, ConnectionExt as _, PropMode};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::capture::{atom, connect_display, x_err, x11_displays};
use crate::input::watch::{watch_evdev_presses, xtest_devices};
use crate::windows::apps_scale;
use crate::xsettings::Settings;

const CONN: Token = Token(0);
const WAKE: Token = Token(1);
/// A frame of whatever moves.
const FRAME: Duration = Duration::from_millis(8);
/// How often the window is put back on top while it changes.
const RAISE: Duration = Duration::from_secs(1);

type Handler = Arc<dyn Fn(ReviewDecision) + Send + Sync>;
type ResumeHandler = Arc<dyn Fn() + Send + Sync>;

struct Shared {
    scene: Mutex<Scene>,
    /// The desktop's points to one of the scene's, which grow with the text
    /// of the desktop's apps.
    zoom: f64,
    font: Font,
    /// What to repaint (the scene's points).
    dirty: Mutex<Dirty>,
    handlers: Mutex<Vec<Handler>>,
    resume: Mutex<Vec<ResumeHandler>>,
    waker: Waker,
    stop: AtomicBool,
    /// On XWayland: clicks wait for a physical press to pair with.
    pairing: Option<Mutex<Pairing>>,
}

impl Shared {
    fn mark(&self, regions: impl IntoIterator<Item = Rect>) {
        let mut dirty = self.dirty.lock().unwrap();
        regions.into_iter().for_each(|r| dirty.add(r));
    }
}

/// Clicks on the overlay paired with the physical presses the kernel
/// heard, where the display server cannot say whose a click is. A click
/// counts once [`Pairing::WINDOW`] has passed after it, if a press came
/// within that time of it, before or after, and no other click did: a
/// program's click alone has no press, and one racing the user's leaves
/// two clicks to one press, so neither counts. (A program's click on the
/// card just as the user clicks elsewhere is not told apart.)
#[derive(Debug, Default)]
pub struct Pairing {
    /// Clicks waiting for their verdict: where (surface pixels) and when.
    waiting: VecDeque<(f64, f64, Instant)>,
    /// When recent clicks and presses came.
    clicks: VecDeque<Instant>,
    presses: VecDeque<Instant>,
}

impl Pairing {
    pub const WINDOW: Duration = Duration::from_millis(400);
    /// Enough for any honest burst of clicks and presses.
    const KEEP: usize = 64;

    pub fn click(&mut self, x: f64, y: f64, at: Instant) {
        self.waiting.push_back((x, y, at));
        self.clicks.push_back(at);
        if self.waiting.len() > Self::KEEP {
            self.waiting.pop_front();
        }
        if self.clicks.len() > Self::KEEP {
            self.clicks.pop_front();
        }
    }

    pub fn press(&mut self, at: Instant) {
        self.presses.push_back(at);
        if self.presses.len() > Self::KEEP {
            self.presses.pop_front();
        }
    }

    /// The clicks that count, in order, among those whose time is up.
    pub fn due(&mut self, now: Instant) -> Vec<(f64, f64, Instant)> {
        let near = |a: Instant, b: Instant| a.max(b) - a.min(b) <= Self::WINDOW;
        let mut out = Vec::new();
        while let Some(&(x, y, at)) = self.waiting.front() {
            if now < at + Self::WINDOW {
                break;
            }
            self.waiting.pop_front();
            let clicks = self.clicks.iter().filter(|&&t| near(t, at)).count();
            let pressed = self.presses.iter().any(|&t| near(t, at));
            if clicks == 1 && pressed {
                // Its presses prove no other click.
                self.presses.retain(|&t| !near(t, at));
                out.push((x, y, at));
            }
        }
        // What no click still waiting (nor any to come) can pair with.
        let oldest = self.waiting.front().map_or(now, |w| w.2.min(now));
        if let Some(horizon) = oldest.checked_sub(Self::WINDOW * 2) {
            self.clicks.retain(|&t| t >= horizon);
            self.presses.retain(|&t| t >= horizon);
        }
        out
    }

    /// When the next verdict is due.
    pub fn next_due(&self) -> Option<Instant> {
        self.waiting.front().map(|w| w.2 + Self::WINDOW)
    }
}

/// The window as made.
struct Window {
    id: u32,
    gc: u32,
    depth: u8,
    /// A compositing manager blends it; otherwise it is cut to its drawing.
    translucent: bool,
    xtest: Vec<u16>,
    msb: bool,
    width: usize,
    height: usize,
}

/// The font that the desktop's own windows use, or the best one there is.
fn desktop_font(conn: &RustConnection, screen: usize) -> PlatformResult<Font> {
    Font::system(Settings::read(conn, screen).font()).ok_or_else(|| {
        PlatformError::Unsupported(
            "no font for the overlay: install DejaVu, Noto or Liberation fonts".into(),
        )
    })
}

/// The overlay window, and the thread that paints it and hears clicks on
/// the review card.
pub struct X11Overlay {
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
    window: u32,
    /// On XWayland, the kernel's pointing devices, heard for presses.
    presses: Mutex<Option<StreamHandle>>,
}

impl X11Overlay {
    /// On the X display (`DISPLAY`; XWayland on Wayland), in the desktop's
    /// font.
    pub fn new() -> PlatformResult<Self> {
        let (conn, screen) = connect_display()?;
        let font = desktop_font(&conn, screen)?;
        Self::over(conn, screen, font)
    }

    /// On Wayland, through XWayland: laid out in the desktop's logical
    /// coordinates (`logical`: its displays' frames, as the portal gives
    /// them), and a click on the card counts only with a physical press
    /// heard on the kernel's pointing devices. Refused where they cannot
    /// be read: no card can then be decided.
    pub fn on_xwayland(logical: &[Rect]) -> PlatformResult<Self> {
        let (conn, screen) = connect_display()?;
        let font = desktop_font(&conn, screen)?;
        let ov = Self::paired(conn, screen, font, logical)?;
        let shared = Arc::downgrade(&ov.shared);
        let heard = watch_evdev_presses(Box::new(move || {
            if let Some(s) = shared.upgrade() {
                s.press(Instant::now());
            }
        }))?;
        *ov.presses.lock().unwrap() = Some(heard);
        Ok(ov)
    }

    /// The X11 overlay.
    pub fn over(conn: RustConnection, screen: usize, font: Font) -> PlatformResult<Self> {
        Self::build(conn, screen, font, 1.0, false)
    }

    /// The XWayland overlay, laid out as [`X11Overlay::on_xwayland`] says,
    /// its card's clicks paired with the presses given to
    /// [`X11Overlay::press`].
    pub fn paired(
        conn: RustConnection,
        screen: usize,
        font: Font,
        logical: &[Rect],
    ) -> PlatformResult<Self> {
        let theirs: Vec<Rect> = x11_displays(&conn, screen)?
            .iter()
            .map(|d| d.frame)
            .collect();
        let scale = xwayland_scale(&theirs, logical);
        Self::build(conn, screen, font, scale, true)
    }

    fn build(
        conn: RustConnection,
        screen: usize,
        font: Font,
        scale: f64,
        paired: bool,
    ) -> PlatformResult<Self> {
        let w = create(&conn, screen)?;
        let s = &conn.setup().roots[screen];
        let zoom = (apps_scale(&conn, s.root) / scale).max(1.0);
        let scale = scale * zoom;
        let surface = Rect::new(
            0.0,
            0.0,
            f64::from(s.width_in_pixels) / scale,
            f64::from(s.height_in_pixels) / scale,
        );
        let screens = x11_displays(&conn, screen)?
            .into_iter()
            .map(|d| {
                let f = d.frame;
                Rect::new(f.x / scale, f.y / scale, f.w / scale, f.h / scale)
            })
            .collect();
        let io = |e: std::io::Error| PlatformError::Backend(format!("overlay: {e}"));
        let poll = Poll::new().map_err(io)?;
        let waker = Waker::new(poll.registry(), WAKE).map_err(io)?;
        let shared = Arc::new(Shared {
            scene: Mutex::new(Scene::new(surface, scale, screens)),
            zoom,
            font,
            dirty: Mutex::new(Dirty::default()),
            handlers: Mutex::new(Vec::new()),
            resume: Mutex::new(Vec::new()),
            waker,
            stop: AtomicBool::new(false),
            pairing: paired.then(|| Mutex::new(Pairing::default())),
        });
        let moves = if !Settings::read(&conn, screen).animations() {
            Motion::None
        } else if w.translucent {
            Motion::Full
        } else {
            Motion::CursorOnly
        };
        shared.scene.lock().unwrap().set_motion(moves);
        let window = w.id;
        let s2 = shared.clone();
        let thread = std::thread::Builder::new()
            .name("deskmage-overlay".into())
            .spawn(move || run(conn, w, poll, s2))
            .map_err(io)?;
        Ok(X11Overlay {
            shared,
            thread: Some(thread),
            window,
            presses: Mutex::new(None),
        })
    }

    /// A physical press the kernel heard, now (on XWayland).
    pub fn press(&self) {
        self.shared.press(Instant::now());
    }

    /// The overlay's window.
    pub fn window(&self) -> u32 {
        self.window
    }

    /// Call `handler` when the user clicks a paused or stopped pill (a
    /// physical click, after the dwell): there is no menu bar to resume
    /// from on Linux.
    pub fn on_resume(&self, handler: impl Fn() + Send + Sync + 'static) {
        self.shared.resume.lock().unwrap().push(Arc::new(handler));
    }

    fn on_the_desktop(&self, in_scene: Vec<Rect>) -> Vec<Rect> {
        in_scene
            .into_iter()
            .map(|r| times(r, self.shared.zoom))
            .collect()
    }

    /// Everything drawn now (global points), for readers of the screen
    /// that should not mistake it for the desktop's.
    pub fn drawn(&self) -> Vec<Rect> {
        let drawn = self.shared.scene.lock().unwrap().drawn(&self.shared.font);
        self.on_the_desktop(drawn)
    }
}

/// `cmd` for a scene that takes so many of the desktop's points for one.
fn in_the_scene(cmd: OverlayCommand, points: f64) -> OverlayCommand {
    match cmd {
        OverlayCommand::Cursor { at, visible } => OverlayCommand::Cursor {
            at: Point::new(at.x / points, at.y / points),
            visible,
        },
        OverlayCommand::Highlight { id, rect, label } => OverlayCommand::Highlight {
            id,
            rect: times(rect, 1.0 / points),
            label,
        },
        OverlayCommand::Review { card: Some(card) } => OverlayCommand::Review {
            card: Some(ReviewCard {
                target: card.target.map(|r| times(r, 1.0 / points)),
                ..card
            }),
        },
        OverlayCommand::Pill { .. }
        | OverlayCommand::ClearHighlights
        | OverlayCommand::Review { card: None } => cmd,
    }
}

fn times(r: Rect, by: f64) -> Rect {
    Rect::new(r.x * by, r.y * by, r.w * by, r.h * by)
}

impl Shared {
    fn press(&self, at: Instant) {
        if let Some(p) = &self.pairing {
            p.lock().unwrap().press(at);
        }
    }
}

/// XWayland's pixels to a point of the desktop. `logical` are displays of
/// the desktop, as the portal gives them (those that the user chose): each is
/// one of `theirs`, so many times as large, and as far from the corner. 1
/// where none is.
pub fn xwayland_scale(theirs: &[Rect], logical: &[Rect]) -> f64 {
    let scale_of = |l: &Rect| {
        theirs.iter().find_map(|t| {
            let s = t.w / l.w;
            let there = Rect::new(l.x * s, l.y * s, l.w * s, l.h * s);
            ((0.25..=8.0).contains(&s) && there.approx_eq(t, 2.0)).then_some(s)
        })
    };
    let s = logical.iter().find_map(scale_of).unwrap_or(1.0);
    if (s - 1.0).abs() < 0.01 { 1.0 } else { s }
}

impl Drop for X11Overlay {
    fn drop(&mut self) {
        self.presses
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        self.shared.stop.store(true, Ordering::SeqCst);
        let _ = self.shared.waker.wake();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl PlatformOverlay for X11Overlay {
    fn apply(&self, cmd: OverlayCommand) -> PlatformResult<()> {
        if self.thread.as_ref().is_none_or(|t| t.is_finished()) {
            return Err(PlatformError::Backend(
                "the overlay lost its display connection".into(),
            ));
        }
        // The scene changes now, so a card guards itself from this moment
        // (guard_rects reads it); the pixels follow on the overlay's thread.
        let dirty = self.shared.scene.lock().unwrap().apply(
            in_the_scene(cmd, self.shared.zoom),
            Instant::now(),
            &self.shared.font,
        );
        if dirty.is_some() {
            self.shared.mark(dirty);
            let _ = self.shared.waker.wake();
        }
        Ok(())
    }

    fn guard_rects(&self) -> Vec<Rect> {
        let guarded = self.shared.scene.lock().unwrap().guard_rects();
        self.on_the_desktop(guarded)
    }

    fn on_review(&self, handler: ReviewHandler) -> PlatformResult<()> {
        self.shared
            .handlers
            .lock()
            .unwrap()
            .push(Arc::from(handler));
        Ok(())
    }
}

fn create(conn: &RustConnection, screen: usize) -> PlatformResult<Window> {
    let s = &conn.setup().roots[screen];
    let shape = conn
        .shape_query_version()
        .map_err(x_err)?
        .reply()
        .map_err(|_| {
            PlatformError::Unsupported(
                "the X server has no SHAPE extension, so the overlay could not let clicks through"
                    .into(),
            )
        })?;
    if (shape.major_version, shape.minor_version) < (1, 1) {
        return Err(PlatformError::Unsupported(
            "the X server's SHAPE is older than 1.1 (no input shapes)".into(),
        ));
    }
    let xi = conn
        .xinput_xi_query_version(2, 2)
        .map_err(x_err)?
        .reply()
        .map_err(|_| {
            PlatformError::Unsupported(
                "the X server has no XInput2, so the review card could not tell the user's clicks from synthetic ones".into(),
            )
        })?;
    if xi.major_version < 2 {
        return Err(PlatformError::Unsupported(
            "the X server's XInput is older than 2".into(),
        ));
    }
    let xtest = xtest_devices(conn)?;
    let cm = atom(conn, &format!("_NET_WM_CM_S{screen}"))?;
    let composited = conn
        .get_selection_owner(cm)
        .map_err(x_err)?
        .reply()
        .map_err(x_err)?
        .owner
        != x11rb::NONE;
    let argb = s
        .allowed_depths
        .iter()
        .filter(|d| d.depth == 32)
        .flat_map(|d| d.visuals.iter())
        .find(|v| v.class == xproto::VisualClass::TRUE_COLOR)
        .map(|v| v.visual_id)
        .filter(|_| composited);
    let (depth, visual) = argb.map_or((s.root_depth, s.root_visual), |v| (32, v));
    let id = conn.generate_id().map_err(x_err)?;
    let mut aux = xproto::CreateWindowAux::new()
        .background_pixel(0)
        .border_pixel(0)
        .override_redirect(1)
        .event_mask(xproto::EventMask::EXPOSURE);
    if argb.is_some() {
        let cmap = conn.generate_id().map_err(x_err)?;
        conn.create_colormap(xproto::ColormapAlloc::NONE, cmap, s.root, visual)
            .map_err(x_err)?;
        aux = aux.colormap(cmap);
    }
    conn.create_window(
        depth,
        id,
        s.root,
        0,
        0,
        s.width_in_pixels,
        s.height_in_pixels,
        0,
        xproto::WindowClass::INPUT_OUTPUT,
        visual,
        &aux,
    )
    .map_err(x_err)?;
    // It is ours, for whoever asks what lies over a window.
    let ours = [std::process::id()];
    let pid = atom(conn, "_NET_WM_PID")?;
    conn.change_property32(PropMode::REPLACE, id, pid, AtomEnum::CARDINAL, &ours)
        .map_err(x_err)?;
    // Clicks pass through everywhere until a card shows.
    conn.shape_rectangles(
        SO::SET,
        SK::INPUT,
        xproto::ClipOrdering::UNSORTED,
        id,
        0,
        0,
        &[],
    )
    .map_err(x_err)?;
    if argb.is_none() {
        // Opaque: nothing shows until something is drawn.
        conn.shape_rectangles(
            SO::SET,
            SK::BOUNDING,
            xproto::ClipOrdering::UNSORTED,
            id,
            0,
            0,
            &[],
        )
        .map_err(x_err)?;
    }
    conn.xinput_xi_select_events(
        id,
        &[xinput::EventMask {
            deviceid: xinput::Device::ALL_MASTER.into(),
            mask: vec![xinput::XIEventMask::BUTTON_PRESS],
        }],
    )
    .map_err(x_err)?
    .check()
    .map_err(x_err)?;
    let gc = conn.generate_id().map_err(x_err)?;
    conn.create_gc(gc, id, &xproto::CreateGCAux::new())
        .map_err(x_err)?;
    conn.map_window(id).map_err(x_err)?;
    conn.flush().map_err(x_err)?;
    Ok(Window {
        id,
        gc,
        depth,
        translucent: argb.is_some(),
        xtest,
        msb: conn.setup().image_byte_order == xproto::ImageOrder::MSB_FIRST,
        width: usize::from(s.width_in_pixels),
        height: usize::from(s.height_in_pixels),
    })
}

fn fp1616(v: i32) -> f64 {
    f64::from(v) / 65536.0
}

/// Read what the server sent; false once the connection is gone.
fn events(conn: &RustConnection, w: &Window, shared: &Shared) -> bool {
    loop {
        match conn.poll_for_event() {
            Ok(Some(Event::Expose(e))) => {
                // Pixels, to the scene's points.
                let r = {
                    let scene = shared.scene.lock().unwrap();
                    let (x, y) = (f64::from(e.x), f64::from(e.y));
                    let a = scene.to_point(x, y);
                    let b = scene.to_point(x + f64::from(e.width), y + f64::from(e.height));
                    Rect::new(a.x, a.y, b.x - a.x, b.y - a.y)
                };
                shared.mark(Some(r));
            }
            Ok(Some(Event::XinputButtonPress(e))) if e.event == w.id && e.detail == 1 => {
                // Synthetic input is never a decision about the card.
                if w.xtest.contains(&e.sourceid) {
                    continue;
                }
                let (x, y, now) = (fp1616(e.event_x), fp1616(e.event_y), Instant::now());
                match &shared.pairing {
                    Some(p) => p.lock().unwrap().click(x, y, now),
                    None => click(shared, x, y, now),
                }
            }
            Ok(Some(_)) => {}
            Ok(None) => return true,
            Err(_) => return false,
        }
    }
}

/// A click that counts, at surface pixel (`x`, `y`), made at `at`.
fn click(shared: &Shared, x: f64, y: f64, at: Instant) {
    let decided = {
        let mut scene = shared.scene.lock().unwrap();
        let p = scene.to_point(x, y);
        scene.click(p, at)
    };
    match decided {
        Some((Click::Review(d), gone)) => {
            shared.mark(Some(gone));
            let handlers = shared.handlers.lock().unwrap().clone();
            for h in handlers {
                h(d);
            }
        }
        Some((Click::Resume, _)) => {
            let handlers = shared.resume.lock().unwrap().clone();
            for h in handlers {
                h();
            }
        }
        None => {}
    }
}

/// The paired clicks whose time is up (XWayland); when the next is due.
fn paired_clicks(shared: &Shared, now: Instant) -> Option<Instant> {
    let p = shared.pairing.as_ref()?;
    let (due, next) = {
        let mut p = p.lock().unwrap();
        (p.due(now), p.next_due())
    };
    for (x, y, at) in due {
        click(shared, x, y, at);
    }
    next
}

fn run(conn: RustConnection, w: Window, mut poll: Poll, shared: Arc<Shared>) {
    let fd = conn.stream().as_raw_fd();
    if poll
        .registry()
        .register(&mut SourceFd(&fd), CONN, Interest::READABLE)
        .is_err()
    {
        return;
    }
    let mut out = Events::with_capacity(16);
    let mut painter = Painter::new(&conn, &w);
    let mut gliding = false;
    let mut last = Instant::now();
    while !shared.stop.load(Ordering::SeqCst) {
        if !events(&conn, &w, &shared) {
            break;
        }
        let now = Instant::now();
        let busy = {
            let mut scene = shared.scene.lock().unwrap();
            if scene.animating() {
                // A movement starts from where things are, not from when
                // the last one ended.
                let dt = if gliding { now - last } else { Duration::ZERO };
                shared.mark(scene.advance(dt, &shared.font));
                gliding = true;
            } else {
                gliding = false;
            }
            last = now;
            gliding
        };
        let dirty = {
            let scene = shared.scene.lock().unwrap();
            let dirty = shared.dirty.lock().unwrap().take();
            scene.without_gaps(dirty, &shared.font)
        };
        if dirty
            .into_iter()
            .any(|d| painter.paint(d, &shared).is_err())
        {
            break;
        }
        if !events(&conn, &w, &shared) {
            break;
        }
        let verdict = paired_clicks(&shared, Instant::now());
        let frame = (busy || !shared.dirty.lock().unwrap().is_empty()).then_some(FRAME);
        let verdict = verdict.map(|t| t.saturating_duration_since(Instant::now()));
        let timeout = match (frame, verdict) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        if let Err(e) = poll.poll(&mut out, timeout)
            && e.kind() != std::io::ErrorKind::Interrupted
        {
            break;
        }
    }
    let _ = conn.destroy_window(w.id);
    let _ = conn.flush();
}

struct Painter<'a> {
    conn: &'a RustConnection,
    w: &'a Window,
    /// The input shape now (surface pixels).
    input: Vec<IRect>,
    raised: Option<Instant>,
    /// Without a compositor: which pixels are drawn, and each row's runs
    /// of them (the window's shape).
    opaque: Vec<bool>,
    runs: Vec<Vec<(u16, u16)>>,
    width: usize,
}

impl<'a> Painter<'a> {
    fn new(conn: &'a RustConnection, w: &'a Window) -> Self {
        let (width, height) = (w.width, w.height);
        let cut = !w.translucent;
        Painter {
            conn,
            w,
            input: Vec::new(),
            raised: None,
            opaque: if cut {
                vec![false; width * height]
            } else {
                Vec::new()
            },
            runs: if cut {
                vec![Vec::new(); height]
            } else {
                Vec::new()
            },
            width,
        }
    }

    fn paint(
        &mut self,
        dirty: Rect,
        shared: &Shared,
    ) -> Result<(), x11rb::errors::ConnectionError> {
        let (pm, px, input) = {
            let scene = shared.scene.lock().unwrap();
            let Some(px) = scene.to_pixels(dirty) else {
                return Ok(());
            };
            let input: Vec<IRect> = scene
                .input_rects()
                .into_iter()
                .filter_map(|r| scene.to_pixels(r))
                .collect();
            (scene.render(px, &shared.font), px, input)
        };
        let Some(pm) = pm else { return Ok(()) };
        let mut data = Vec::with_capacity(pm.data().len());
        for p in pm.data().as_chunks::<4>().0 {
            // Premultiplied ARGB in the server's byte order.
            if self.w.msb {
                data.extend_from_slice(&[p[3], p[0], p[1], p[2]]);
            } else {
                data.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
            }
        }
        let mut raise = self.raised.is_none_or(|t| t.elapsed() >= RAISE);
        let takes_more = input.iter().any(|r| !self.input.contains(r));
        if input != self.input {
            let rects: Vec<xproto::Rectangle> = input
                .iter()
                .map(|r| xproto::Rectangle {
                    x: r.x as i16,
                    y: r.y as i16,
                    width: r.w as u16,
                    height: r.h as u16,
                })
                .collect();
            self.conn.shape_rectangles(
                SO::SET,
                SK::INPUT,
                xproto::ClipOrdering::UNSORTED,
                self.w.id,
                0,
                0,
                &rects,
            )?;
            self.input = input;
            raise = true;
        }
        // GNOME draws pop-ups in the order in which they opened, whatever is
        // raised since: a menu that is open would cover a card. And on Wayland
        // it does not look again what is under the pointer while that moves on
        // over the same window, so a click on a pill that has just begun to
        // take them went to that window. Both are over once the overlay's
        // window opens anew. What it showed is asked for again (Expose).
        if takes_more {
            self.conn.unmap_window(self.w.id)?;
            self.conn.map_window(self.w.id)?;
        }
        let row = px.w as usize * 4;
        let rows = (self.conn.maximum_request_bytes().saturating_sub(64) / row).max(1);
        let mut y = 0;
        while y < px.h as usize {
            let n = rows.min(px.h as usize - y);
            self.conn.put_image(
                xproto::ImageFormat::Z_PIXMAP,
                self.w.id,
                self.w.gc,
                px.w as u16,
                n as u16,
                px.x as i16,
                (px.y as usize + y) as i16,
                0,
                self.w.depth,
                &data[y * row..(y + n) * row],
            )?;
            y += n;
        }
        if !self.w.translucent {
            self.cut(px, pm.data())?;
        }
        if raise {
            self.conn.configure_window(
                self.w.id,
                &xproto::ConfigureWindowAux::new().stack_mode(xproto::StackMode::ABOVE),
            )?;
            self.raised = Some(Instant::now());
        }
        self.conn.flush()
    }

    /// Cut the window to its drawn pixels (no compositor to blend it).
    fn cut(&mut self, px: IRect, rgba: &[u8]) -> Result<(), x11rb::errors::ConnectionError> {
        let w = self.width;
        for y in 0..px.h as usize {
            let row = px.y as usize + y;
            if row >= self.runs.len() {
                break;
            }
            for x in 0..px.w as usize {
                let col = px.x as usize + x;
                if col < w {
                    self.opaque[row * w + col] = rgba[(y * px.w as usize + x) * 4 + 3] >= 128;
                }
            }
            let line = &self.opaque[row * w..(row + 1) * w];
            let mut runs = Vec::new();
            let mut x = 0;
            while x < w {
                if line[x] {
                    let start = x;
                    while x < w && line[x] {
                        x += 1;
                    }
                    runs.push((start as u16, (x - start) as u16));
                } else {
                    x += 1;
                }
            }
            self.runs[row] = runs;
        }
        let rects = merge_runs(&self.runs);
        self.conn.shape_rectangles(
            SO::SET,
            SK::BOUNDING,
            xproto::ClipOrdering::UNSORTED,
            self.w.id,
            0,
            0,
            &rects,
        )?;
        Ok(())
    }
}

/// Rows of runs as rectangles, a run continued on the next rows merged
/// into one.
fn merge_runs(rows: &[Vec<(u16, u16)>]) -> Vec<xproto::Rectangle> {
    let mut out: Vec<xproto::Rectangle> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    for (y, runs) in rows.iter().enumerate() {
        let mut next = Vec::with_capacity(runs.len());
        for &(x, len) in runs {
            match open
                .iter()
                .find(|&&i| out[i].x == x as i16 && out[i].width == len)
            {
                Some(&i) => {
                    out[i].height += 1;
                    next.push(i);
                }
                None => {
                    out.push(xproto::Rectangle {
                        x: x as i16,
                        y: y as i16,
                        width: len,
                        height: 1,
                    });
                    next.push(out.len() - 1);
                }
            }
        }
        open = next;
    }
    out
}

#[cfg(test)]
mod tests {
    use deskmage_core::platform::{PillMode, ReviewCard};

    use super::*;
    use crate::x11fake::{ARGB_VISUAL, FakeX, HEIGHT, ROOT, ROOT_VISUAL, State, WIDTH};
    use crate::xsettings::tests::settings;

    fn font() -> Font {
        Font::system(None).expect("a desktop font: DejaVu, Noto, Liberation, Segoe UI or Arial")
    }

    fn display(composited: bool) -> (FakeX, X11Overlay) {
        let mut st = State::default();
        st.cm_owner = if composited { 0x77 } else { 0 };
        st.devices = vec![
            (4, "Virtual core XTEST pointer".into()),
            (9, "Touchpad".into()),
        ];
        let (fake, conn) = FakeX::start(st);
        let ov = X11Overlay::over(conn, 0, font()).unwrap();
        (fake, ov)
    }

    fn pill(ov: &X11Overlay, mode: PillMode, text: &str) -> Rect {
        ov.apply(OverlayCommand::Pill {
            mode,
            text: text.into(),
        })
        .unwrap();
        ov.shared
            .scene
            .lock()
            .unwrap()
            .pill_rect(&ov.shared.font)
            .unwrap()
    }

    /// A user who wants no animations gets none: the pill is painted once,
    /// at its end. (And the desktop says which font its windows use.)
    #[test]
    fn a_desktop_without_animations_gets_none() {
        for (animations, moves) in [(0, false), (1, true)] {
            let mut st = State::default();
            (st.cm_owner, st.settings_owner) = (0x77, 0x78);
            let all = settings(animations, cfg!(target_endian = "big"));
            let words = all.as_chunks::<4>().0.iter();
            let words = words.map(|w| u32::from_ne_bytes(*w)).collect();
            st.set_prop(0x78, "_XSETTINGS_SETTINGS", 8, words);
            let (fake, conn) = FakeX::start(st);
            assert_eq!(Settings::read(&conn, 0).font(), Some("Noto Sans 10"));
            let ov = X11Overlay::over(conn, 0, font()).unwrap();
            let r = pill(&ov, PillMode::Act, "Working");
            let (x, y) = ((r.x + 19.0) as i16, (r.y + 16.0) as i16);
            fake.wait_for("the pill", |s| s.drawn(x, y) == Some([88, 209, 48, 255]));
            let painted = fake.state.lock().unwrap().images.len();
            assert_eq!(painted > 1, moves, "{painted} pictures");
        }
    }

    fn at(r: Rect) -> (i16, i16) {
        (r.center().x as i16, r.center().y as i16)
    }

    /// The overlay's window has begun to take clicks, and opened anew after
    /// that: over any menu, and where GNOME looks again what is under the
    /// pointer.
    fn opened_anew(fake: &FakeX, ov: &X11Overlay) {
        let window = ov.window();
        fake.wait_for("the window to open anew", |s| {
            let last = |what: &str| s.log.iter().rposition(|l| l.starts_with(what));
            let steps = [
                last("Shape Input 1"),
                last(&format!("UnmapWindow {window:#x}")),
                last(&format!("MapWindow {window:#x}")),
                last("PutImage"),
            ];
            steps.iter().all(Option::is_some) && steps.is_sorted()
        });
    }

    /// What was asked of the server since the log was last taken did not open
    /// the overlay's window.
    fn stayed_open(fake: &FakeX) {
        let log = fake.take_log();
        assert!(!log.iter().any(|l| l.starts_with("MapWindow")), "{log:?}");
    }

    #[test]
    fn with_a_compositor_the_overlay_is_translucent_and_clicks_pass_through() {
        let (fake, ov) = display(true);
        let log = fake.take_log();
        assert!(
            log.contains(&format!(
                "CreateWindow override depth 32 visual {ARGB_VISUAL:#x}"
            )),
            "{log:?}"
        );
        assert!(log.contains(&"Shape Input 0".to_string()), "{log:?}");
        assert!(
            !log.iter().any(|l| l.starts_with("Shape Bounding")),
            "{log:?}"
        );
        assert!(
            log.contains(&format!("XISelectEvents {}", ov.window())),
            "{log:?}"
        );
        assert!(
            log.contains(&format!("MapWindow {:#x}", ov.window())),
            "{log:?}"
        );
        // It can be told from what others lay over a window.
        let whose = |s: &mut State| {
            let pid = s.atom("_NET_WM_PID");
            s.props.get(&(ov.window(), pid)).map(|(_, v)| v.clone())
        };
        let whose = whose(&mut fake.state.lock().unwrap());
        assert_eq!(whose, Some(vec![std::process::id()]));
        let r = pill(&ov, PillMode::Act, "Working");
        let (x, y) = ((r.x + 19.0) as i16, (r.y + 16.0) as i16);
        // The dot in the mode's colour: B, G, R, A.
        fake.wait_for("the pill", |s| s.drawn(x, y) == Some([88, 209, 48, 255]));
        assert!(
            !fake.state.lock().unwrap().shaped(2, x, y),
            "clicks pass through"
        );
        assert_eq!(ov.drawn().len(), 1);
        let window = ov.window();
        drop(ov);
        fake.wait_for("the window to go", |s| {
            s.log.contains(&format!("DestroyWindow {window:#x}"))
        });
    }

    #[test]
    fn only_the_users_click_on_an_armed_card_decides() {
        let (fake, ov) = display(true);
        // A dwell no test outlasts, until the test ends it.
        ov.shared
            .scene
            .lock()
            .unwrap()
            .set_dwell(Duration::from_secs(3600));
        let (tx, rx) = std::sync::mpsc::channel();
        ov.on_review(Box::new(move |d| {
            let _ = tx.send(d);
        }))
        .unwrap();
        let card = ReviewCard {
            request_id: 3,
            title: "Delete 4 files?".into(),
            detail: "From Documents".into(),
            target: None,
        };
        ov.apply(OverlayCommand::Review { card: Some(card) })
            .unwrap();
        let c = ov.shared.scene.lock().unwrap().card().unwrap().clone();
        // The card guards itself from the start.
        assert_eq!(ov.guard_rects(), [c.frame]);
        let (go, stop) = (at(c.proceed), at(c.cancel));
        fake.wait_for("the card to take clicks", |s| s.shaped(2, go.0, go.1));
        opened_anew(&fake, &ov);
        fake.take_log();
        assert!(!fake.state.lock().unwrap().shaped(2, 5, 5));
        // The user's click on Continue within the dwell (already on its
        // way as the card showed): not a decision. An exposure sent after
        // it is painted only once the click has been read.
        fake.xi_button(ov.window(), go.0, go.1, 9);
        fake.expose(ov.window(), 1, 1, 3, 3);
        fake.wait_for("the click to be read", |s| {
            s.log.contains(&"PutImage 1 1 3x3".to_string())
        });
        stayed_open(&fake);
        // Armed now: a synthetic click on Continue is not a decision; the
        // user's on Cancel is. Clicks are read in order, so had the
        // synthetic one counted, its Continue would come first.
        ov.shared.scene.lock().unwrap().set_dwell(Duration::ZERO);
        fake.xi_button(ov.window(), go.0, go.1, 4);
        fake.xi_button(ov.window(), stop.0, stop.1, 9);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(10)),
            Ok(ReviewDecision::Cancel(3))
        );
        assert!(ov.guard_rects().is_empty());
        fake.wait_for("clicks to pass through again", |s| !s.shaped(2, go.0, go.1));
    }

    #[test]
    fn a_stopped_pill_resumes_on_the_users_click() {
        let (fake, ov) = display(true);
        ov.shared.scene.lock().unwrap().set_dwell(Duration::ZERO);
        let (tx, rx) = std::sync::mpsc::channel();
        ov.on_resume(move || {
            let _ = tx.send(());
        });
        let r = pill(
            &ov,
            PillMode::Stopped,
            "Stopped by Esc Esc. Click here to resume.",
        );
        assert_eq!(ov.guard_rects(), [r]);
        let (x, y) = at(r);
        fake.wait_for("the pill to take clicks", |s| s.shaped(2, x, y));
        opened_anew(&fake, &ov);
        fake.take_log();
        fake.xi_button(ov.window(), x, y, 9);
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)), Ok(()));
        // Back at work, the pill no longer takes clicks.
        let r = pill(&ov, PillMode::Act, "Working");
        assert!(ov.guard_rects().is_empty());
        fake.wait_for("clicks to pass through", |s| !s.shaped(2, at(r).0, at(r).1));
        fake.wait_for("the pill to be drawn", |s| {
            s.log.iter().any(|l| l.starts_with("PutImage"))
        });
        stayed_open(&fake);
    }

    /// A click counts with a physical press near it, before or after, and
    /// no other click near it; each press proves one click.
    #[test]
    fn a_click_counts_only_with_a_press_of_its_own() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        assert_eq!(Pairing::WINDOW, Duration::from_millis(400));
        let mut p = Pairing::default();
        // No press: a program's click.
        p.click(1.0, 1.0, ms(0));
        assert_eq!(p.next_due(), Some(ms(400)));
        assert!(p.due(ms(399)).is_empty());
        assert_eq!(p.next_due(), Some(ms(400)));
        assert!(p.due(ms(400)).is_empty());
        assert_eq!(p.next_due(), None);
        // The press heard before the click, or after it.
        p.press(ms(1000));
        p.click(2.0, 2.0, ms(1100));
        p.click(3.0, 3.0, ms(2000));
        p.press(ms(2350));
        assert_eq!(p.due(ms(1499)), []);
        assert_eq!(
            p.due(ms(2400)),
            [(2.0, 2.0, ms(1100)), (3.0, 3.0, ms(2000))]
        );
        // Too far apart.
        p.press(ms(3000));
        p.click(4.0, 4.0, ms(3401));
        assert!(p.due(ms(5000)).is_empty());
        // Two clicks to one press: a program's raced the user's.
        p.press(ms(6000));
        p.click(5.0, 5.0, ms(6010));
        p.click(6.0, 6.0, ms(6200));
        assert!(p.due(ms(7000)).is_empty());
        // A press proves one click: the next one near it has none left.
        p.click(7.0, 7.0, ms(7700));
        p.press(ms(8000));
        p.click(8.0, 8.0, ms(8300));
        assert_eq!(p.due(ms(8100)), [(7.0, 7.0, ms(7700))]);
        assert!(p.due(ms(8700)).is_empty());
        assert_eq!(p.next_due(), None);
    }

    #[test]
    fn xwaylands_pixels_are_scaled_to_the_portals_points() {
        let at = |s: f64, x: f64, w: f64, h: f64| Rect::new(x * s, 0.0, w * s, h * s);
        // A laptop, and a screen to its right.
        let both = |s| [at(s, 0.0, 1440.0, 900.0), at(s, 1440.0, 1280.0, 800.0)];
        let [laptop, other] = both(1.0);
        for s in [1.0, 1.5, 2.0] {
            let theirs = both(s);
            assert_eq!(xwayland_scale(&theirs[..1], &[laptop]), s);
            // The user need not share all of them.
            for logical in [&[laptop, other][..], &[laptop], &[other]] {
                assert_eq!(xwayland_scale(&theirs, logical), s, "{logical:?}");
            }
        }
        // Nothing is known, or it does not fit.
        for logical in [&[][..], &[Rect::default()], &[at(1.0, 0.0, 1024.0, 768.0)]] {
            assert_eq!(xwayland_scale(&both(2.0), logical), 1.0, "{logical:?}");
        }
        assert_eq!(xwayland_scale(&[], &[laptop]), 1.0);
    }

    /// On a HiDPI screen the desktop has its apps draw everything larger. The
    /// card does too, and is still at its target.
    #[test]
    fn the_card_grows_with_what_the_apps_draw() {
        let target = Rect::new(800.0, 400.0, 80.0, 44.0);
        let show = |text: Option<&str>, logical: Option<Rect>| {
            let mut st = State::default();
            st.cm_owner = 0x77;
            if let Some(text) = text {
                st.set_text(ROOT, "RESOURCE_MANAGER", text);
            }
            let (_fake, conn) = FakeX::start(st);
            let ov = match logical {
                Some(all) => X11Overlay::paired(conn, 0, font(), &[all]),
                None => X11Overlay::over(conn, 0, font()),
            }
            .unwrap();
            let card = ReviewCard {
                request_id: 1,
                title: "Send the email?".into(),
                detail: "To 3 people".into(),
                target: Some(target),
            };
            ov.apply(OverlayCommand::Review { card: Some(card) })
                .unwrap();
            let [card] = ov.guard_rects()[..] else {
                panic!("one card");
            };
            card
        };
        let hidpi = "Xft.antialias:\t1\nXft.dpi:\t192\n";
        let usual = show(None, None);
        assert_eq!(usual.w, 380.0);
        let large = show(Some(hidpi), None);
        assert_eq!((large.w, large.h), (760.0, 2.0 * usual.h));
        for card in [usual, large] {
            assert_eq!(card.center().x, target.center().x);
            let below = card.y - target.max_y();
            assert!((0.0..=80.0).contains(&below), "{card:?}");
        }
        // XWayland's pixels are finer than the desktop's points: that is all
        // the apps are to make up for.
        let half = Rect::new(0.0, 0.0, f64::from(WIDTH) / 2.0, f64::from(HEIGHT) / 2.0);
        let finer = show(Some(hidpi), Some(half));
        assert_eq!((finer.w, finer.h), (usual.w, usual.h));
    }

    /// On XWayland, a program's click through the portal comes from the
    /// user's device: only a click with a physical press decides, and
    /// the card is laid out in the portal's points.
    #[test]
    fn on_xwayland_only_a_click_with_a_physical_press_decides() {
        let mut st = State::default();
        st.cm_owner = 0x77;
        st.devices = vec![
            (4, "Virtual core XTEST pointer".into()),
            (9, "xwayland-pointer:13".into()),
        ];
        let (fake, conn) = FakeX::start(st);
        let half = |n: u16| f64::from(n) / 2.0;
        let logical = [Rect::new(0.0, 0.0, half(WIDTH), half(HEIGHT))];
        let ov = X11Overlay::paired(conn, 0, font(), &logical).unwrap();
        ov.shared.scene.lock().unwrap().set_dwell(Duration::ZERO);
        let (tx, rx) = std::sync::mpsc::channel();
        ov.on_review(Box::new(move |d| {
            let _ = tx.send(d);
        }))
        .unwrap();
        let card = ReviewCard {
            request_id: 5,
            title: "Send the email?".into(),
            detail: "To 3 people".into(),
            target: None,
        };
        ov.apply(OverlayCommand::Review { card: Some(card) })
            .unwrap();
        let c = ov.shared.scene.lock().unwrap().card().unwrap().clone();
        // In points: half XWayland's pixels.
        assert_eq!(ov.guard_rects(), [c.frame]);
        assert!(c.frame.max_x() <= half(WIDTH));
        let px = |r: Rect| ((r.center().x * 2.0) as i16, (r.center().y * 2.0) as i16);
        let (go, stop) = (px(c.proceed), px(c.cancel));
        fake.wait_for("the card to take clicks", |s| s.shaped(2, go.0, go.1));
        // Read by the overlay's thread once an exposure sent after it is
        // painted.
        let synced = |n: u16| {
            fake.expose(ov.window(), n, n, 1, 1);
            fake.wait_for("the overlay to catch up", |s| {
                s.log.contains(&format!("PutImage {n} {n} 1x1"))
            });
        };
        // A click with no press: no decision, once its time is up.
        fake.xi_button(ov.window(), go.0, go.1, 9);
        synced(1);
        let waiting = || {
            ov.shared
                .pairing
                .as_ref()
                .unwrap()
                .lock()
                .unwrap()
                .next_due()
        };
        assert!(waiting().is_some());
        let deadline = Instant::now() + Duration::from_secs(10);
        while waiting().is_some() {
            assert!(Instant::now() < deadline, "no verdict on the click");
            if let Ok(d) = rx.recv_timeout(Duration::from_millis(20)) {
                panic!("a click with no press decided: {d:?}");
            }
        }
        synced(2);
        assert!(rx.try_recv().is_err());
        // The user's: a press, and its click.
        ov.press();
        fake.xi_button(ov.window(), stop.0, stop.1, 9);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(10)),
            Ok(ReviewDecision::Cancel(5))
        );
        assert!(ov.guard_rects().is_empty());
    }

    #[test]
    fn without_a_compositor_the_window_is_cut_to_its_drawing() {
        let (fake, ov) = display(false);
        let log = fake.take_log();
        assert!(
            log.contains(&format!(
                "CreateWindow override depth 24 visual {ROOT_VISUAL:#x}"
            )),
            "{log:?}"
        );
        assert!(log.contains(&"Shape Bounding 0".to_string()), "{log:?}");
        let r = pill(&ov, PillMode::Act, "Working");
        let (x, y) = (r.center().x as i16, (r.y + 16.0) as i16);
        fake.wait_for("the pill's shape", |s| s.shaped(0, x, y));
        let s = fake.state.lock().unwrap();
        assert!(!s.shaped(0, x, (r.max_y() + 20.0) as i16));
        assert!(!s.shaped(0, 5, 5));
    }

    #[test]
    fn runs_continued_on_the_next_rows_are_one_rectangle() {
        let rows = vec![vec![], vec![(10, 5), (30, 2)], vec![(10, 5)], vec![(11, 4)]];
        let r: Vec<_> = merge_runs(&rows)
            .iter()
            .map(|r| (r.x, r.y, r.width, r.height))
            .collect();
        assert_eq!(r, [(10, 1, 5, 2), (30, 1, 2, 1), (11, 3, 4, 1)]);
    }
}

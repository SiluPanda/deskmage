//! The overlay on Linux: one override-redirect window over the X screen,
//! painted by opendive from core's overlay scene (the pill, the agent's
//! cursor, highlights and the review card, laid out as on macOS).
//!
//! * Where a compositing manager runs (GNOME, KDE, Xfce, Cinnamon...),
//!   the window has a 32-bit visual and is translucent. Where none does
//!   (a bare tiling window manager), its shape is cut to what is drawn.
//! * Its input shape is empty, so every click passes through to the
//!   desktop, except over the review card. There, a click counts only
//!   from a physical device: XInput2 names the device of each click, and
//!   XTEST's (opendive's own, or any program's) are never decisions.
//! * It repaints only what changed: a cursor step is a few hundred pixels.
//!
//! On Wayland the window goes through XWayland, which GNOME, KDE and the
//! wlroots desktops run for X programs. The wlr layer-shell protocol is
//! not used (GNOME does not offer it); without XWayland there is no
//! overlay, and the review card, which needs one, fails closed.

use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mio::unix::SourceFd;
use mio::{Events, Interest, Poll, Token, Waker};
use opendive_core::geometry::{IRect, Rect};
use opendive_core::overlay::{Click, Font, Scene};
use opendive_core::platform::{
    OverlayCommand, PlatformError, PlatformOverlay, PlatformResult, ReviewDecision, ReviewHandler,
};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::Event;
use x11rb::protocol::shape::{ConnectionExt as _, SK, SO};
use x11rb::protocol::xinput::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{self, ConnectionExt as _};
use x11rb::rust_connection::RustConnection;

use crate::capture::{atom, connect_display, x_err, x11_displays};
use crate::input::watch::xtest_devices;

const CONN: Token = Token(0);
const WAKE: Token = Token(1);
/// A frame of the cursor's glide.
const FRAME: Duration = Duration::from_millis(8);
/// How often the window is put back on top while it changes.
const RAISE: Duration = Duration::from_secs(1);

type Handler = Arc<dyn Fn(ReviewDecision) + Send + Sync>;
type ResumeHandler = Arc<dyn Fn() + Send + Sync>;

struct Shared {
    scene: Mutex<Scene>,
    font: Font,
    /// What to repaint (global points).
    dirty: Mutex<Option<Rect>>,
    handlers: Mutex<Vec<Handler>>,
    resume: Mutex<Vec<ResumeHandler>>,
    waker: Waker,
    stop: AtomicBool,
}

impl Shared {
    fn mark(&self, r: Option<Rect>) {
        if let Some(r) = r {
            let mut d = self.dirty.lock().unwrap();
            *d = Some(d.map_or(r, |d| d.union(&r)));
        }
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

/// The overlay window, and the thread that paints it and hears clicks on
/// the review card.
pub struct X11Overlay {
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
    window: u32,
}

impl X11Overlay {
    /// On the X display (`DISPLAY`; XWayland on Wayland), in the desktop's
    /// font.
    pub fn new() -> PlatformResult<Self> {
        let font = Font::system().ok_or_else(|| {
            PlatformError::Unsupported(
                "no font for the overlay: install DejaVu, Noto or Liberation fonts".into(),
            )
        })?;
        let (conn, screen) = connect_display()?;
        Self::over(conn, screen, font)
    }

    pub fn over(conn: RustConnection, screen: usize, font: Font) -> PlatformResult<Self> {
        let w = create(&conn, screen)?;
        let s = &conn.setup().roots[screen];
        let surface = Rect::new(
            0.0,
            0.0,
            f64::from(s.width_in_pixels),
            f64::from(s.height_in_pixels),
        );
        let screens = x11_displays(&conn, screen)?
            .into_iter()
            .map(|d| d.frame)
            .collect();
        let io = |e: std::io::Error| PlatformError::Backend(format!("overlay: {e}"));
        let poll = Poll::new().map_err(io)?;
        let waker = Waker::new(poll.registry(), WAKE).map_err(io)?;
        let shared = Arc::new(Shared {
            scene: Mutex::new(Scene::new(surface, 1.0, screens)),
            font,
            dirty: Mutex::new(None),
            handlers: Mutex::new(Vec::new()),
            resume: Mutex::new(Vec::new()),
            waker,
            stop: AtomicBool::new(false),
        });
        let window = w.id;
        let s2 = shared.clone();
        let thread = std::thread::Builder::new()
            .name("opendive-overlay".into())
            .spawn(move || run(conn, w, poll, s2))
            .map_err(io)?;
        Ok(X11Overlay {
            shared,
            thread: Some(thread),
            window,
        })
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

    /// Everything drawn now (global points), for readers of the screen
    /// that should not mistake it for the desktop's.
    pub fn drawn(&self) -> Vec<Rect> {
        self.shared.scene.lock().unwrap().drawn(&self.shared.font)
    }
}

impl Drop for X11Overlay {
    fn drop(&mut self) {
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
        let dirty = self
            .shared
            .scene
            .lock()
            .unwrap()
            .apply(cmd, Instant::now(), &self.shared.font);
        if dirty.is_some() {
            self.shared.mark(dirty);
            let _ = self.shared.waker.wake();
        }
        Ok(())
    }

    fn guard_rects(&self) -> Vec<Rect> {
        self.shared.scene.lock().unwrap().guard_rects()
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
            Ok(Some(Event::Expose(e))) => shared.mark(Some(Rect::new(
                f64::from(e.x),
                f64::from(e.y),
                f64::from(e.width),
                f64::from(e.height),
            ))),
            Ok(Some(Event::XinputButtonPress(e))) if e.event == w.id && e.detail == 1 => {
                // Synthetic input is never a decision about the card.
                if w.xtest.contains(&e.sourceid) {
                    continue;
                }
                let decided = {
                    let mut scene = shared.scene.lock().unwrap();
                    let at = scene.to_point(fp1616(e.event_x), fp1616(e.event_y));
                    scene.click(at, Instant::now())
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
            Ok(Some(_)) => {}
            Ok(None) => return true,
            Err(_) => return false,
        }
    }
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
                // A glide starts from where the cursor is, not from when
                // the last one ended.
                let dt = if gliding { now - last } else { Duration::ZERO };
                shared.mark(scene.advance(dt));
                gliding = true;
            } else {
                gliding = false;
            }
            last = now;
            gliding
        };
        let dirty = shared.dirty.lock().unwrap().take();
        if let Some(d) = dirty
            && painter.paint(d, &shared).is_err()
        {
            break;
        }
        if !events(&conn, &w, &shared) {
            break;
        }
        let timeout = (busy || shared.dirty.lock().unwrap().is_some()).then_some(FRAME);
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
        let mut raise = self.raised.is_none_or(|t| t.elapsed() >= RAISE);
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
    use opendive_core::platform::{PillMode, ReviewCard};

    use super::*;
    use crate::x11fake::{ARGB_VISUAL, FakeX, ROOT_VISUAL, State};

    fn font() -> Font {
        Font::system().expect("a desktop font: DejaVu, Noto, Liberation, Segoe UI or Arial")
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

    fn at(r: Rect) -> (i16, i16) {
        (r.center().x as i16, r.center().y as i16)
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
        assert!(!fake.state.lock().unwrap().shaped(2, 5, 5));
        // The user's click on Continue within the dwell (already on its
        // way as the card showed): not a decision. An exposure sent after
        // it is painted only once the click has been read.
        fake.xi_button(ov.window(), go.0, go.1, 9);
        fake.expose(ov.window(), 1, 1, 3, 3);
        fake.wait_for("the click to be read", |s| {
            s.log.contains(&"PutImage 1 1 3x3".to_string())
        });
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
        fake.xi_button(ov.window(), x, y, 9);
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)), Ok(()));
        // Back at work, the pill no longer takes clicks.
        let r = pill(&ov, PillMode::Act, "Working");
        assert!(ov.guard_rects().is_empty());
        fake.wait_for("clicks to pass through", |s| !s.shaped(2, at(r).0, at(r).1));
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

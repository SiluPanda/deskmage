//! Screen capture on Linux.
//!
//! * X11 ([`X11Capture`]). Change-detection frames come from the server
//!   already scaled down: XRender halves the screen (each halving an exact
//!   2×2 average, so every pixel counts) until it is near the analysis
//!   size. A frame is taken when the DAMAGE extension says the screen
//!   changed, and at least once a second in case a compositor's drawing
//!   goes unreported; between them the frame clock reports quiet frames.
//!   A screenshot is the screen's pixels with every password field
//!   (AT-SPI) and every credential-store window (by its process and
//!   `WM_CLASS`) blacked out before they leave this module. Anything that
//!   cannot be checked fails the screenshot.
//! * Wayland ([`PortalCapture`]). Screenshots come from the desktop
//!   portal. Wayland does not say where windows are, so a screenshot is
//!   refused while a password field or a credential store shows, or the
//!   caller has secure fields to mask. Streaming the screen needs
//!   PipeWire (a C library), so frames are unsupported there and settling
//!   rests on accessibility events.

use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use deskmage_core::events::EventRouter;
use deskmage_core::frame::LumaView;
use deskmage_core::geometry::{DisplayInfo, Rect};
use deskmage_core::platform::{
    CaptureConfig, PlatformCapture, PlatformError, PlatformFuture, PlatformResult, StreamHandle,
};
use deskmage_core::privacy::{MaskedFrame, PixelFormat, RawFrame, SecureFieldMask};
use x11rb::connection::Connection as _;
use x11rb::errors::ConnectError;
use x11rb::protocol::damage::{self, ConnectionExt as _};
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::render::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{self, AtomEnum, ConnectionExt as _};
use x11rb::rust_connection::RustConnection;
use zbus::Connection;

use crate::a11y::LinuxAccessibility;
use crate::a11y::apps::app_identity;
use crate::dbus::{BusThread, from_zbus};
use crate::poll_stop::PollStop;
use crate::portal::{self, Image};

/// A frame is taken at least this often, damage or not.
pub const KEYFRAME: Duration = Duration::from_secs(1);

// ---------------------------------------------------------------------
// Pixels and geometry.

/// X11 image data (ZPixmap, 32 bits a pixel) as opaque BGRA. Pixels are
/// `0x00RRGGBB` words in the server's byte order.
pub fn bgra_from_zpixmap(data: &[u8], width: u32, height: u32, msb_first: bool) -> Option<Vec<u8>> {
    let n = width as usize * height as usize;
    if data.len() < n * 4 {
        return None;
    }
    let mut out = Vec::with_capacity(n * 4);
    for px in data.as_chunks::<4>().0.iter().take(n) {
        if msb_first {
            out.extend_from_slice(&[px[3], px[2], px[1], 255]);
        } else {
            out.extend_from_slice(&[px[0], px[1], px[2], 255]);
        }
    }
    Some(out)
}

/// BGRA to luma (BT.601 weights).
pub fn luma(bgra: &[u8]) -> Vec<u8> {
    bgra.as_chunks::<4>()
        .0
        .iter()
        .map(|p| {
            ((29 * u32::from(p[0]) + 150 * u32::from(p[1]) + 77 * u32::from(p[2]) + 128) >> 8) as u8
        })
        .collect()
}

/// The sizes the server scales a `w`×`h` picture through to reach
/// `target` on its long side: halvings while the next is still at least
/// `target`, then one last step to `target`. A picture already no larger
/// is copied as it is.
pub fn scale_steps(w: u32, h: u32, target: u32) -> Vec<(u32, u32)> {
    let long = w.max(h);
    if w == 0 || h == 0 || target == 0 || long <= target {
        return vec![(w.max(1), h.max(1))];
    }
    let fin = if w >= h {
        (
            target,
            ((u64::from(h) * u64::from(target) + u64::from(w) / 2) / u64::from(w)).max(1) as u32,
        )
    } else {
        (
            ((u64::from(w) * u64::from(target) + u64::from(h) / 2) / u64::from(h)).max(1) as u32,
            target,
        )
    };
    let mut steps = Vec::new();
    let (mut cw, mut ch) = (w, h);
    while cw.max(ch) / 2 >= target {
        cw = (cw / 2).max(1);
        ch = (ch / 2).max(1);
        steps.push((cw, ch));
    }
    if (cw, ch) != fin {
        steps.push(fin);
    }
    steps
}

/// A 16.16 fixed-point number.
pub fn fixed(v: f64) -> i32 {
    (v * 65536.0).round() as i32
}

/// XRender maps each destination pixel to the source through this: scale
/// by `sx`, `sy`, then move by `dx`, `dy`.
pub fn transform(sx: f64, sy: f64, dx: f64, dy: f64) -> render::Transform {
    render::Transform {
        matrix11: fixed(sx),
        matrix12: 0,
        matrix13: fixed(dx),
        matrix21: 0,
        matrix22: fixed(sy),
        matrix23: fixed(dy),
        matrix31: 0,
        matrix32: 0,
        matrix33: fixed(1.0),
    }
}

/// `region` (global pixels on X11) clipped to a `width`×`height` screen,
/// rounded outward: x, y, w, h.
pub fn clip(region: Rect, width: u16, height: u16) -> Option<(i16, i16, u16, u16)> {
    let x0 = region.x.floor().max(0.0);
    let y0 = region.y.floor().max(0.0);
    let x1 = (region.x + region.w).ceil().min(f64::from(width));
    let y1 = (region.y + region.h).ceil().min(f64::from(height));
    (x1 > x0 && y1 > y0).then_some((x0 as i16, y0 as i16, (x1 - x0) as u16, (y1 - y0) as u16))
}

/// Whether a window belongs to an app in `list`: by its process's
/// identity, or by either part of its `WM_CLASS` (`instance\0Class\0`).
pub fn excluded(identity: Option<&str>, wm_class: &[u8], list: &[String]) -> bool {
    let named = |n: &str| !n.is_empty() && list.iter().any(|e| e.eq_ignore_ascii_case(n));
    identity.is_some_and(named)
        || wm_class
            .split(|b| *b == 0)
            .any(|part| named(&String::from_utf8_lossy(part)))
}

/// The credential stores, plus whatever else the caller excludes.
fn exclusions(extra: &[String]) -> Vec<String> {
    let mut list: Vec<String> = deskmage_core::firewall::CREDENTIAL_STORE_APPS
        .iter()
        .map(|s| s.to_string())
        .collect();
    for e in extra {
        if !list.iter().any(|l| l.eq_ignore_ascii_case(e)) {
            list.push(e.clone());
        }
    }
    list
}

/// The part of a desktop picture (covering `bounds`, in points, at
/// whatever scale its pixels are) under `region`: BGRA, its size, and the
/// region it covers.
pub fn crop(img: &Image, bounds: Rect, region: Rect) -> Option<(Vec<u8>, u32, u32, Rect)> {
    let r = region.intersection(&bounds)?;
    let sx = f64::from(img.width) / bounds.w;
    let sy = f64::from(img.height) / bounds.h;
    let x0 = (((r.x - bounds.x) * sx).floor().max(0.0) as u32).min(img.width);
    let y0 = (((r.y - bounds.y) * sy).floor().max(0.0) as u32).min(img.height);
    let x1 = (((r.x + r.w - bounds.x) * sx).ceil().max(0.0) as u32).min(img.width);
    let y1 = (((r.y + r.h - bounds.y) * sy).ceil().max(0.0) as u32).min(img.height);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let (w, h) = (x1 - x0, y1 - y0);
    let mut out = Vec::with_capacity(w as usize * h as usize * 4);
    for y in y0..y1 {
        let start = (y as usize * img.width as usize + x0 as usize) * 4;
        out.extend_from_slice(&img.bgra[start..start + w as usize * 4]);
    }
    let covered = Rect::new(
        bounds.x + f64::from(x0) / sx,
        bounds.y + f64::from(y0) / sy,
        f64::from(w) / sx,
        f64::from(h) / sy,
    );
    Some((out, w, h, covered))
}

pub(crate) fn x_err(e: impl std::fmt::Display) -> PlatformError {
    PlatformError::Backend(format!("X11: {e}"))
}

// ---------------------------------------------------------------------
// X11.

/// How to reach the display (another connection per frame stream).
pub type Connect = Arc<dyn Fn() -> PlatformResult<(RustConnection, usize)> + Send + Sync>;

/// How long an X server gets to let a client in. XWayland starts only when
/// the first one comes.
const CONNECTED_WITHIN: Duration = Duration::from_secs(10);

/// The display that `DISPLAY` names.
pub(crate) fn connect_display() -> PlatformResult<(RustConnection, usize)> {
    connect_within(CONNECTED_WITHIN, || x11rb::connect(None))
}

/// `connect` waits for as long as it takes. A server that hangs, or one that
/// its desktop never got to run, takes the call and says nothing.
fn connect_within(
    limit: Duration,
    connect: impl FnOnce() -> Result<(RustConnection, usize), ConnectError> + Send + 'static,
) -> PlatformResult<(RustConnection, usize)> {
    let (tell, told) = mpsc::channel();
    std::thread::Builder::new()
        .name("deskmage-x11".into())
        .spawn(move || {
            let _ = tell.send(connect());
        })
        .map_err(x_err)?;
    match told.recv_timeout(limit) {
        Ok(there) => there.map_err(|e| PlatformError::Unsupported(format!("no X11 display: {e}"))),
        Err(_) => Err(PlatformError::Timeout(format!(
            "the X server at {} does not answer",
            std::env::var("DISPLAY").unwrap_or_default()
        ))),
    }
}

pub(crate) fn atom(conn: &RustConnection, name: &str) -> PlatformResult<u32> {
    Ok(conn
        .intern_atom(false, name.as_bytes())
        .map_err(x_err)?
        .reply()
        .map_err(x_err)?
        .atom)
}

/// The monitors of the screen (RandR), or the whole screen as one.
pub(crate) fn x11_displays(
    conn: &RustConnection,
    screen: usize,
) -> PlatformResult<Vec<DisplayInfo>> {
    let s = &conn.setup().roots[screen];
    let monitors = conn
        .randr_get_monitors(s.root, true)
        .ok()
        .and_then(|c| c.reply().ok())
        .map(|r| r.monitors)
        .unwrap_or_default();
    let mut out: Vec<DisplayInfo> = monitors
        .iter()
        .enumerate()
        .filter(|(_, m)| m.width > 0 && m.height > 0)
        .map(|(i, m)| DisplayInfo {
            id: i as u32,
            frame: Rect::new(
                f64::from(m.x),
                f64::from(m.y),
                f64::from(m.width),
                f64::from(m.height),
            ),
            scale: 1.0,
            max_fps: 60,
        })
        .collect();
    // The primary monitor first: it is the one the engine works on.
    if let Some(p) = monitors.iter().position(|m| m.primary)
        && p < out.len()
    {
        let primary = out.remove(p);
        out.insert(0, primary);
    }
    if out.is_empty() {
        out.push(DisplayInfo {
            id: 0,
            frame: Rect::new(
                0.0,
                0.0,
                f64::from(s.width_in_pixels),
                f64::from(s.height_in_pixels),
            ),
            scale: 1.0,
            max_fps: 60,
        });
    }
    Ok(out)
}

/// Where the viewable windows of the apps in `list` are.
fn excluded_windows(
    conn: &RustConnection,
    root: u32,
    list: &[String],
) -> PlatformResult<Vec<Rect>> {
    let clients = atom(conn, "_NET_CLIENT_LIST")?;
    let pid_atom = atom(conn, "_NET_WM_PID")?;
    let mut windows: Vec<u32> = conn
        .get_property(false, root, clients, AtomEnum::WINDOW, 0, 65536)
        .map_err(x_err)?
        .reply()
        .map_err(x_err)?
        .value32()
        .map(|v| v.collect())
        .unwrap_or_default();
    if windows.is_empty() {
        // No EWMH window manager: the top-level windows are the root's.
        windows = conn
            .query_tree(root)
            .map_err(x_err)?
            .reply()
            .map_err(x_err)?
            .children;
    }
    let mut out = Vec::new();
    for w in windows {
        // A window that went away meanwhile is not on screen.
        let Ok(attrs) = conn.get_window_attributes(w).map_err(x_err)?.reply() else {
            continue;
        };
        if attrs.map_state != xproto::MapState::VIEWABLE {
            continue;
        }
        let pid = conn
            .get_property(false, w, pid_atom, AtomEnum::CARDINAL, 0, 1)
            .map_err(x_err)?
            .reply()
            .ok()
            .and_then(|r| r.value32().and_then(|mut v| v.next()));
        let class = conn
            .get_property(false, w, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256)
            .map_err(x_err)?
            .reply()
            .map(|r| r.value)
            .unwrap_or_default();
        if !excluded(pid.and_then(app_identity).as_deref(), &class, list) {
            continue;
        }
        let (Ok(g), Ok(t)) = (
            conn.get_geometry(w).map_err(x_err)?.reply(),
            conn.translate_coordinates(w, root, 0, 0)
                .map_err(x_err)?
                .reply(),
        ) else {
            continue;
        };
        out.push(Rect::new(
            f64::from(t.dst_x),
            f64::from(t.dst_y),
            f64::from(g.width),
            f64::from(g.height),
        ));
    }
    Ok(out)
}

/// The screen's pixels in `region`, as BGRA, and the region they cover.
fn x11_pixels(
    conn: &RustConnection,
    screen: usize,
    region: Rect,
) -> PlatformResult<(Vec<u8>, u32, u32, Rect)> {
    let setup = conn.setup();
    let s = &setup.roots[screen];
    let (x, y, w, h) = clip(region, s.width_in_pixels, s.height_in_pixels)
        .ok_or_else(|| PlatformError::NotFound("the region is not on the screen".into()))?;
    let img = conn
        .get_image(xproto::ImageFormat::Z_PIXMAP, s.root, x, y, w, h, !0)
        .map_err(x_err)?
        .reply()
        .map_err(x_err)?;
    let bpp = setup
        .pixmap_formats
        .iter()
        .find(|f| f.depth == img.depth)
        .map(|f| f.bits_per_pixel);
    if bpp != Some(32) {
        return Err(PlatformError::Unsupported(format!(
            "an X11 screen of depth {} ({bpp:?} bits a pixel); deskmage reads 32",
            img.depth
        )));
    }
    let msb = setup.image_byte_order == xproto::ImageOrder::MSB_FIRST;
    let bgra = bgra_from_zpixmap(&img.data, u32::from(w), u32::from(h), msb)
        .ok_or_else(|| PlatformError::Backend("the X server sent a short image".into()))?;
    Ok((
        bgra,
        u32::from(w),
        u32::from(h),
        Rect::new(f64::from(x), f64::from(y), f64::from(w), f64::from(h)),
    ))
}

/// A masked screenshot over `conn`: secure rects found first, pixels
/// after, every rect blacked out before the frame is returned.
fn x11_screenshot(
    conn: &RustConnection,
    screen: usize,
    region: Rect,
    mut mask: SecureFieldMask,
    secure: Vec<Rect>,
    exclude: &[String],
) -> PlatformResult<MaskedFrame> {
    let root = conn.setup().roots[screen].root;
    let windows = excluded_windows(conn, root, exclude)?;
    let (bgra, w, h, covered) = x11_pixels(conn, screen, region)?;
    for r in secure.into_iter().chain(windows) {
        mask.add(r);
    }
    let raw = RawFrame::new(w, h, w as usize * 4, PixelFormat::Bgra8, bgra, covered)
        .ok_or_else(|| PlatformError::Backend("a malformed screenshot".into()))?;
    Ok(mask.apply(raw))
}

/// The chain of scaled pictures one frame goes through.
struct Chain {
    /// (source picture, destination picture, destination pixmap, size).
    steps: Vec<(u32, u32, u32, u16, u16)>,
    msb: bool,
}

fn build_chain(
    conn: &RustConnection,
    screen: usize,
    region: (i16, i16, u16, u16),
    target: u32,
) -> PlatformResult<Chain> {
    let unsupported =
        |what: &str| PlatformError::Unsupported(format!("the X server has no {what}"));
    conn.render_query_version(0, 11)
        .map_err(|_| unsupported("RENDER extension"))?
        .reply()
        .map_err(|_| unsupported("RENDER extension"))?;
    let formats = conn
        .render_query_pict_formats()
        .map_err(x_err)?
        .reply()
        .map_err(x_err)?;
    let setup = conn.setup();
    let s = &setup.roots[screen];
    let format = formats
        .screens
        .get(screen)
        .into_iter()
        .flat_map(|sc| &sc.depths)
        .flat_map(|d| &d.visuals)
        .find(|v| v.visual == s.root_visual)
        .map(|v| v.format)
        .ok_or_else(|| unsupported("picture format for the screen"))?;
    let id = || conn.generate_id().map_err(x_err);
    let root_pic = id()?;
    conn.render_create_picture(
        root_pic,
        s.root,
        format,
        &render::CreatePictureAux::new().subwindowmode(xproto::SubwindowMode::INCLUDE_INFERIORS),
    )
    .map_err(x_err)?
    .check()
    .map_err(x_err)?;
    let (x, y, w, h) = region;
    let mut steps = Vec::new();
    let (mut src, mut sw, mut sh) = (root_pic, u32::from(w), u32::from(h));
    for (i, (dw, dh)) in scale_steps(sw, sh, target).into_iter().enumerate() {
        let (dw16, dh16) = (dw as u16, dh as u16);
        let pixmap = id()?;
        conn.create_pixmap(s.root_depth, pixmap, s.root, dw16, dh16)
            .map_err(x_err)?;
        let pic = id()?;
        conn.render_create_picture(pic, pixmap, format, &render::CreatePictureAux::new())
            .map_err(x_err)?;
        let (dx, dy) = if i == 0 {
            (f64::from(x), f64::from(y))
        } else {
            (0.0, 0.0)
        };
        conn.render_set_picture_transform(
            src,
            transform(
                f64::from(sw) / f64::from(dw),
                f64::from(sh) / f64::from(dh),
                dx,
                dy,
            ),
        )
        .map_err(x_err)?;
        conn.render_set_picture_filter(src, b"bilinear", &[])
            .map_err(x_err)?
            .check()
            .map_err(x_err)?;
        steps.push((src, pic, pixmap, dw16, dh16));
        (src, sw, sh) = (pic, dw, dh);
    }
    Ok(Chain {
        steps,
        msb: setup.image_byte_order == xproto::ImageOrder::MSB_FIRST,
    })
}

/// One frame through the chain: its luma and size.
fn grab(conn: &RustConnection, chain: &Chain) -> PlatformResult<(Vec<u8>, u32, u32)> {
    for &(src, dst, _, w, h) in &chain.steps {
        conn.render_composite(
            render::PictOp::SRC,
            src,
            x11rb::NONE,
            dst,
            0,
            0,
            0,
            0,
            0,
            0,
            w,
            h,
        )
        .map_err(x_err)?;
    }
    let &(_, _, pixmap, w, h) = chain
        .steps
        .last()
        .ok_or_else(|| PlatformError::Backend("no frame size".into()))?;
    let img = conn
        .get_image(xproto::ImageFormat::Z_PIXMAP, pixmap, 0, 0, w, h, !0)
        .map_err(x_err)?
        .reply()
        .map_err(x_err)?;
    let bgra = bgra_from_zpixmap(&img.data, u32::from(w), u32::from(h), chain.msb)
        .ok_or_else(|| PlatformError::Backend("the X server sent a short frame".into()))?;
    Ok((luma(&bgra), u32::from(w), u32::from(h)))
}

/// What deskmage's overlay draws now (global points). X11 has no way to
/// leave a window out of the screen's pixels, so frames hold what was
/// under it instead (see [`hold_under`]).
pub type Drawn = Arc<dyn Fn() -> Vec<Rect> + Send + Sync>;

/// Put back `prev`'s pixels in `frame` (both `w`×`h` luma of `covered`)
/// wherever `rects` (global points) are, with a pixel's margin for the
/// scaling's blur: what the overlay draws is never a change of the
/// desktop's. What it covers shows again once it moves on.
pub fn hold_under(frame: &mut [u8], prev: &[u8], w: u32, h: u32, covered: Rect, rects: &[Rect]) {
    let (wu, hu) = (w as usize, h as usize);
    if frame.len() != wu * hu || prev.len() != frame.len() || covered.is_empty() {
        return;
    }
    let (sx, sy) = (f64::from(w) / covered.w, f64::from(h) / covered.h);
    let span = |a: f64, b: f64, to: usize| {
        let lo = (a.floor() - 1.0).clamp(0.0, to as f64) as usize;
        let hi = (b.ceil() + 1.0).clamp(0.0, to as f64) as usize;
        (lo, hi)
    };
    for r in rects
        .iter()
        .filter(|r| r.is_finite() && r.intersects(&covered))
    {
        let (x0, x1) = span((r.x - covered.x) * sx, (r.max_x() - covered.x) * sx, wu);
        let (y0, y1) = span((r.y - covered.y) * sy, (r.max_y() - covered.y) * sy, hu);
        for row in y0..y1 {
            let at = row * wu;
            frame[at + x0..at + x1].copy_from_slice(&prev[at + x0..at + x1]);
        }
    }
}

/// Stream frames of `region` from `conn` into `router` until stopped,
/// holding still what `overlay` draws.
fn spawn_frames(
    conn: RustConnection,
    screen: usize,
    region: Rect,
    cfg: &CaptureConfig,
    router: Arc<EventRouter>,
    keyframe: Duration,
    overlay: Option<Drawn>,
) -> PlatformResult<StreamHandle> {
    let s = &conn.setup().roots[screen];
    let (root, sw, sh) = (s.root, s.width_in_pixels, s.height_in_pixels);
    let px = clip(region, sw, sh)
        .ok_or_else(|| PlatformError::NotFound("the display is not on the screen".into()))?;
    let covered = Rect::new(
        f64::from(px.0),
        f64::from(px.1),
        f64::from(px.2),
        f64::from(px.3),
    );
    let chain = build_chain(&conn, screen, px, cfg.analysis_width.clamp(16, 4096))?;
    // Damage is a hint: without it, frames come at the keyframe pace.
    let damage = match conn.damage_query_version(1, 1).map(|c| c.reply()) {
        Ok(Ok(_)) => {
            let d = conn.generate_id().map_err(x_err)?;
            conn.damage_create(d, root, damage::ReportLevel::NON_EMPTY)
                .map_err(x_err)?;
            Some(d)
        }
        _ => None,
    };
    conn.flush().map_err(x_err)?;
    let io = |e: std::io::Error| PlatformError::Backend(format!("frames: {e}"));
    let mut poll = mio::Poll::new().map_err(io)?;
    let stop = PollStop::new(&poll, mio::Token(1)).map_err(io)?;
    let fd = conn.stream().as_raw_fd();
    poll.registry()
        .register(
            &mut mio::unix::SourceFd(&fd),
            mio::Token(0),
            mio::Interest::READABLE,
        )
        .map_err(io)?;
    let tick = Duration::from_secs(1) / cfg.max_fps.clamp(1, 240);
    let stopping = Arc::clone(&stop);
    std::thread::Builder::new()
        .name("deskmage-frames".into())
        .spawn(move || {
            let mut events = mio::Events::with_capacity(4);
            let mut seq = 1u64;
            let mut damaged = true;
            let mut last: Option<Vec<u8>> = None;
            // What the overlay drew around the last grab: its pixels may
            // still be on screen (it paints a moment after it moves).
            let mut drawn_then: Vec<Rect> = Vec::new();
            let mut last_grab: Option<Instant> = None;
            let mut next = Instant::now();
            while !stopping.stopped() {
                loop {
                    match conn.poll_for_event() {
                        Ok(Some(x11rb::protocol::Event::DamageNotify(_))) => damaged = true,
                        Ok(Some(_)) => {}
                        Ok(None) => break,
                        Err(_) => return,
                    }
                }
                let now = Instant::now();
                if now >= next {
                    let due = last_grab.is_none_or(|t| now.duration_since(t) >= keyframe);
                    if damaged || due {
                        if let Some(d) = damage {
                            // Before the grab: what changes after it is
                            // reported again.
                            let _ = conn.damage_subtract(d, x11rb::NONE, x11rb::NONE);
                        }
                        damaged = false;
                        last_grab = Some(now);
                        let before = overlay.as_ref().map(|f| f()).unwrap_or_default();
                        let Ok((mut y, w, h)) = grab(&conn, &chain) else {
                            return;
                        };
                        if let Some(f) = &overlay {
                            let mut drawn = before;
                            drawn.extend(f());
                            if let Some(prev) = &last {
                                let mut under = drawn.clone();
                                under.extend_from_slice(&drawn_then);
                                hold_under(&mut y, prev, w, h, covered, &under);
                            }
                            drawn_then = drawn;
                        }
                        if last.as_ref() == Some(&y) {
                            router.unchanged_frame(seq);
                        } else {
                            router.frame(&LumaView {
                                width: w,
                                height: h,
                                stride: w as usize,
                                data: &y,
                                seq,
                                region: covered,
                                hints: None,
                            });
                            last = Some(y);
                        }
                    } else {
                        router.unchanged_frame(seq);
                    }
                    seq += 1;
                    next += tick;
                    if next < now {
                        next = now + tick;
                    }
                }
                if conn.flush().is_err() {
                    return;
                }
                let wait = next.saturating_duration_since(Instant::now());
                if let Err(e) = poll.poll(&mut events, Some(wait))
                    && e.kind() != std::io::ErrorKind::Interrupted
                {
                    return;
                }
            }
        })
        .map_err(|e| PlatformError::Backend(format!("frames thread: {e}")))?;
    Ok(stop.into_handle())
}

/// Screen capture on an X11 display.
pub struct X11Capture {
    conn: Arc<Mutex<(RustConnection, usize)>>,
    connect: Connect,
    a11y: Arc<LinuxAccessibility>,
    exclude: Vec<String>,
    keyframe: Duration,
    overlay: Mutex<Option<Drawn>>,
}

impl std::fmt::Debug for X11Capture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("X11Capture").finish_non_exhaustive()
    }
}

impl X11Capture {
    /// Capture on `$DISPLAY`, masking what `a11y` finds.
    pub fn new(a11y: Arc<LinuxAccessibility>) -> PlatformResult<Self> {
        Self::with_connect(Arc::new(connect_display), a11y)
    }

    /// Capture on the display `connect` reaches (tests: the fake one).
    pub fn with_connect(connect: Connect, a11y: Arc<LinuxAccessibility>) -> PlatformResult<Self> {
        let first = connect()?;
        Ok(X11Capture {
            conn: Arc::new(Mutex::new(first)),
            connect,
            a11y,
            exclude: exclusions(&[]),
            keyframe: KEYFRAME,
            overlay: Mutex::new(None),
        })
    }

    /// Frames started from now on hold still what deskmage's overlay
    /// draws, so its own drawing (the cursor's glide, the pill) is never
    /// taken for the desktop changing. Screenshots still show it: X11
    /// cannot leave a window out of the screen's pixels.
    pub fn ignore_overlay(&self, drawn: Drawn) {
        *self.overlay.lock().unwrap_or_else(|e| e.into_inner()) = Some(drawn);
    }

    /// Take a frame at least this often, damage or not.
    pub fn with_keyframe(mut self, every: Duration) -> Self {
        self.keyframe = every;
        self
    }

    /// Also black out the windows of these apps.
    pub fn excluding(mut self, apps: &[String]) -> Self {
        self.exclude = exclusions(apps);
        self
    }

    fn display_region(&self, cfg: &CaptureConfig) -> PlatformResult<Rect> {
        let displays = self.displays()?;
        let d = match cfg.display_id {
            Some(id) => displays.iter().find(|d| d.id == id),
            None => displays.first(),
        };
        d.map(|d| d.frame)
            .ok_or_else(|| PlatformError::NotFound("no such display".into()))
    }
}

impl PlatformCapture for X11Capture {
    fn displays(&self) -> PlatformResult<Vec<DisplayInfo>> {
        let g = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        x11_displays(&g.0, g.1)
    }

    fn start_frames(
        &self,
        cfg: CaptureConfig,
        router: Arc<EventRouter>,
    ) -> PlatformResult<StreamHandle> {
        let region = self.display_region(&cfg)?;
        let (conn, screen) = (self.connect)()?;
        let overlay = self
            .overlay
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        spawn_frames(conn, screen, region, &cfg, router, self.keyframe, overlay)
    }

    fn screenshot<'a>(
        &'a self,
        region: Rect,
        mask: &'a SecureFieldMask,
    ) -> PlatformFuture<'a, MaskedFrame> {
        let (mask, conn, exclude) = (mask.clone(), self.conn.clone(), self.exclude.clone());
        Box::pin(async move {
            // Password fields first: if they cannot be found, no pixels.
            let secure = self.a11y.secure_fields(region, true).await?;
            tokio::task::spawn_blocking(move || {
                let g = conn.lock().unwrap_or_else(|e| e.into_inner());
                x11_screenshot(&g.0, g.1, region, mask, secure, &exclude)
            })
            .await
            .map_err(|e| PlatformError::Backend(format!("screenshot task: {e}")))?
        })
    }
}

// ---------------------------------------------------------------------
// Wayland.

/// Screenshots through the desktop portal (Wayland).
pub struct PortalCapture {
    bus: BusThread,
    conn: Arc<tokio::sync::OnceCell<Connection>>,
    a11y: Arc<LinuxAccessibility>,
    displays: Vec<DisplayInfo>,
    exclude: Vec<String>,
    /// Tells the user, once, why the desktop asks about screenshots.
    asking: Arc<dyn Fn() + Send + Sync>,
    told: Arc<AtomicBool>,
}

impl std::fmt::Debug for PortalCapture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PortalCapture")
            .field("displays", &self.displays)
            .finish_non_exhaustive()
    }
}

impl PortalCapture {
    /// `displays`: the desktop's monitors in its own coordinates (those of
    /// the input session's streams), primary first. `asking` is called when
    /// the desktop asks the user whether apps may take screenshots.
    pub fn new(
        a11y: Arc<LinuxAccessibility>,
        displays: Vec<DisplayInfo>,
        asking: impl Fn() + Send + Sync + 'static,
    ) -> PlatformResult<Self> {
        Ok(Self::over(
            BusThread::start("deskmage-screenshot")?,
            None,
            a11y,
            displays,
            Arc::new(asking),
        ))
    }

    /// Over a connection made on `bus`'s thread (tests).
    fn over(
        bus: BusThread,
        conn: Option<Connection>,
        a11y: Arc<LinuxAccessibility>,
        displays: Vec<DisplayInfo>,
        asking: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        PortalCapture {
            bus,
            conn: Arc::new(tokio::sync::OnceCell::new_with(conn)),
            a11y,
            displays,
            exclude: exclusions(&[]),
            asking,
            told: Arc::default(),
        }
    }

    fn bounds(&self) -> Option<Rect> {
        self.displays
            .iter()
            .map(|d| d.frame)
            .reduce(|a, b| a.union(&b))
    }
}

/// Displays from the streams of a RemoteDesktop session.
pub fn stream_displays(streams: &[portal::Stream]) -> Vec<DisplayInfo> {
    streams
        .iter()
        .enumerate()
        .filter(|(_, s)| s.w > 0 && s.h > 0)
        .map(|(i, s)| DisplayInfo {
            id: i as u32,
            frame: Rect::new(
                f64::from(s.x),
                f64::from(s.y),
                f64::from(s.w),
                f64::from(s.h),
            ),
            scale: 1.0,
            max_fps: 60,
        })
        .collect()
}

impl PlatformCapture for PortalCapture {
    fn displays(&self) -> PlatformResult<Vec<DisplayInfo>> {
        if self.displays.is_empty() {
            return Err(PlatformError::Unsupported(
                "the desktop shared no screen with deskmage".into(),
            ));
        }
        Ok(self.displays.clone())
    }

    fn start_frames(
        &self,
        _cfg: CaptureConfig,
        _router: Arc<EventRouter>,
    ) -> PlatformResult<StreamHandle> {
        Err(PlatformError::Unsupported(
            "streaming the screen on Wayland needs PipeWire, which deskmage does not link; \
             settling uses accessibility events"
                .into(),
        ))
    }

    fn screenshot<'a>(
        &'a self,
        region: Rect,
        mask: &'a SecureFieldMask,
    ) -> PlatformFuture<'a, MaskedFrame> {
        let refused = |why: &str| {
            PlatformError::PermissionDenied(format!(
                "{why}, and Wayland does not say where; deskmage takes no screenshot while it shows"
            ))
        };
        let caller_secure = !mask.is_empty();
        Box::pin(async move {
            if caller_secure {
                return Err(refused("a password field is on screen"));
            }
            self.a11y.secure_fields(region, false).await?;
            let showing = self.a11y.showing_apps().await?;
            if let Some(app) = showing
                .iter()
                .find(|a| self.exclude.iter().any(|e| e.eq_ignore_ascii_case(a)))
            {
                return Err(refused(&format!("{app} (a password manager) is open")));
            }
            let conn = self.conn.clone();
            let (asking, told) = (self.asking.clone(), self.told.clone());
            let img = self
                .bus
                .run(async move {
                    let conn = conn
                        .get_or_try_init(|| async {
                            Connection::session()
                                .await
                                .map_err(|e| from_zbus(e, "the session bus"))
                        })
                        .await?;
                    portal::screenshot(conn, || {
                        if !told.swap(true, Ordering::Relaxed) {
                            asking();
                        }
                    })
                    .await
                })
                .await?;
            let bounds = self.bounds().unwrap_or(Rect::new(
                0.0,
                0.0,
                f64::from(img.width),
                f64::from(img.height),
            ));
            let (bgra, w, h, covered) = crop(&img, bounds, region)
                .ok_or_else(|| PlatformError::NotFound("the region is not on the screen".into()))?;
            let raw = RawFrame::new(w, h, w as usize * 4, PixelFormat::Bgra8, bgra, covered)
                .ok_or_else(|| PlatformError::Backend("a malformed screenshot".into()))?;
            Ok(SecureFieldMask::new().apply(raw))
        })
    }
}

#[cfg(test)]
mod tests;

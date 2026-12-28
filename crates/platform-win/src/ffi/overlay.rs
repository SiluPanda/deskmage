//! The overlay on Windows: a layered, topmost window over the virtual
//! desktop, painted by deskmage from core's overlay scene (the pill, the
//! agent's cursor, highlights and the review card, laid out as on macOS).
//!
//! * The drawing window lets every click through (`WS_EX_TRANSPARENT`).
//!   A second window, invisible (alpha 1/255), is cut to the review card
//!   and the resumable pill (its window region). A click there counts only
//!   when Windows says it came from hardware (`GetCurrentInputMessageSource`),
//!   so `SendInput`'s clicks, deskmage's or any program's, are never
//!   decisions.
//! * Neither window takes focus (`WS_EX_NOACTIVATE`, `MA_NOACTIVATE`).
//! * Both are kept out of screen capture (`WDA_EXCLUDEFROMCAPTURE`,
//!   Windows 10 2004 and later), so deskmage's frames and screenshots show
//!   the desktop, not the overlay. Screen sharing does not show it either.
//! * It repaints only what changed (`UpdateLayeredWindowIndirect` with a
//!   dirty rectangle): a cursor step is a few hundred pixels.
//!
//! Its layout is in points of the primary monitor's scale, so on a 150 %
//! display the pill is as large as the apps' text. It covers the desktop
//! as it was when it started.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use deskmage_core::geometry::{IRect, Point, Rect};
use deskmage_core::overlay::{Click, Dirty, Font, Motion, Scene};
use deskmage_core::platform::{
    OverlayCommand, PlatformError, PlatformOverlay, PlatformResult, ReviewDecision, ReviewHandler,
};
use windows::Win32::Foundation::{
    COLORREF, ERROR_CLASS_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, POINT,
    RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, CombineRgn,
    CreateCompatibleDC, CreateDIBSection, CreateRectRgn, DIB_RGB_COLORS, DeleteDC, DeleteObject,
    EnumDisplayMonitors, GetMonitorInfoW, HBITMAP, HDC, HGDIOBJ, HMONITOR,
    MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint, RGN_OR, SelectObject, SetWindowRgn,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::{GetCurrentInputMessageSource, IMO_HARDWARE, INPUT_MESSAGE_SOURCE};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, HWND_TOPMOST, LWA_ALPHA,
    MA_NOACTIVATE, MONITORINFOF_PRIMARY, MSG, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW,
    QS_ALLINPUT, RegisterClassExW, SPI_GETCLIENTAREAANIMATION, SW_HIDE, SW_SHOWNOACTIVATE,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    SetLayeredWindowAttributes, SetWindowDisplayAffinity, SetWindowPos, ShowWindow,
    SystemParametersInfoW, TranslateMessage, ULW_ALPHA, UPDATELAYEREDWINDOWINFO, UnregisterClassW,
    UpdateLayeredWindowIndirect, WDA_EXCLUDEFROMCAPTURE, WINDOW_EX_STYLE, WM_LBUTTONDOWN,
    WM_MOUSEACTIVATE, WM_QUIT, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use super::com::err;
use super::system::Event;
use crate::screen::{self, OverlaySpace, VirtualDesktop};

/// A frame of whatever moves.
const FRAME: Duration = Duration::from_millis(8);
/// How often the windows are put back on top while they change.
const RAISE: Duration = Duration::from_secs(1);
const CLASS: PCWSTR = w!("deskmage-overlay");

type Handler = Arc<dyn Fn(ReviewDecision) + Send + Sync>;
type ResumeHandler = Arc<dyn Fn() + Send + Sync>;

struct Shared {
    scene: Mutex<Scene>,
    font: Font,
    space: OverlaySpace,
    /// What to repaint (the scene's points).
    dirty: Mutex<Dirty>,
    handlers: Mutex<Vec<Handler>>,
    resume: Mutex<Vec<ResumeHandler>>,
    wake: Event,
    stop: AtomicBool,
}

impl Shared {
    fn mark(&self, regions: impl IntoIterator<Item = Rect>) {
        let mut dirty = self.dirty.lock().unwrap_or_else(|e| e.into_inner());
        regions.into_iter().for_each(|r| dirty.add(r));
    }
}

thread_local! {
    /// The overlay the window procedure serves (on the overlay's thread).
    static SHARED: RefCell<Option<Arc<Shared>>> = const { RefCell::new(None) };
}

/// The monitors (global physical pixels), the primary first.
fn monitors() -> Vec<Rect> {
    unsafe extern "system" fn visit(
        m: HMONITOR,
        _: HDC,
        _: *mut RECT,
        data: LPARAM,
    ) -> windows_core::BOOL {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: `data` is the list passed to EnumDisplayMonitors below,
        // alive and not otherwise borrowed during the enumeration; `info`
        // has its size set.
        unsafe {
            let list = &mut *(data.0 as *mut Vec<(Rect, bool)>);
            if GetMonitorInfoW(m, &mut info).as_bool() {
                let r = info.rcMonitor;
                list.push((
                    crate::screen::rect_from_edges(r.left, r.top, r.right, r.bottom),
                    info.dwFlags & MONITORINFOF_PRIMARY != 0,
                ));
            }
        }
        true.into()
    }
    let mut list: Vec<(Rect, bool)> = Vec::new();
    // SAFETY: the callback only touches `list`, through the pointer given,
    // while this call runs.
    let _ = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(visit),
            LPARAM(&mut list as *mut _ as isize),
        )
    };
    list.sort_by_key(|(_, primary)| !primary);
    list.into_iter().map(|(r, _)| r).collect()
}

/// The primary monitor's scale (1.0 at 96 DPI).
fn primary_scale() -> f64 {
    let (mut x, mut y) = (0u32, 0u32);
    // SAFETY: the primary monitor's handle and out pointers valid for the
    // call.
    let ok = unsafe {
        let m = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut x, &mut y).is_ok()
    };
    screen::dpi_scale(if ok { x } else { 96 })
}

/// Does the user want animations (Settings, Accessibility, Visual effects)?
fn animations() -> bool {
    let mut on = windows_core::BOOL(1);
    // SAFETY: this query writes one BOOL, into `on`, during the call.
    let asked = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&raw mut on).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    asked.is_err() || on.as_bool()
}

/// Did the message being handled come from a physical device?
fn from_hardware() -> bool {
    let mut source = INPUT_MESSAGE_SOURCE::default();
    // SAFETY: an out struct valid for the call, on the thread handling the
    // message.
    unsafe { GetCurrentInputMessageSource(&mut source) }.is_ok() && source.originId == IMO_HARDWARE
}

/// A click on the catcher at client pixel (`x`, `y`).
fn clicked(x: i16, y: i16) {
    let Some(shared) = SHARED.with(|s| s.borrow().clone()) else {
        return;
    };
    let decided = {
        let mut scene = shared.scene.lock().unwrap_or_else(|e| e.into_inner());
        let at = scene.to_point(f64::from(x), f64::from(y));
        scene.click(at, Instant::now())
    };
    match decided {
        Some((Click::Review(d), gone)) => {
            shared.mark(Some(gone));
            shared.wake.set();
            let handlers = shared
                .handlers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            for h in handlers {
                h(d);
            }
        }
        Some((Click::Resume, _)) => {
            let handlers = shared
                .resume
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            for h in handlers {
                h();
            }
        }
        None => {}
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONDOWN => {
            // Synthetic clicks are never decisions.
            if from_hardware() {
                let (x, y) = (lparam.0 as u16 as i16, (lparam.0 >> 16) as u16 as i16);
                clicked(x, y);
            }
            LRESULT(0)
        }
        // SAFETY: the default handling of a message to our own window.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// The windows and the bitmap they show.
struct Surface {
    draw: HWND,
    catcher: HWND,
    instance: HINSTANCE,
    dc: HDC,
    dib: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    desk: VirtualDesktop,
    /// The catcher's region now (surface pixels).
    input: Vec<IRect>,
    raised: Option<Instant>,
}

impl Surface {
    fn create(desk: VirtualDesktop) -> PlatformResult<Surface> {
        let (w, h) = (desk.width, desk.height);
        if w <= 0 || h <= 0 {
            return Err(PlatformError::Backend("the desktop has no size".into()));
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: a window class with our procedure, two windows of it on
        // this thread, and a DIB with its DC; every handle is released in
        // Drop (or here, on failure, by the partial Surface's Drop).
        unsafe {
            let instance: HINSTANCE = GetModuleHandleW(None).map_err(err("the module"))?.into();
            let class = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(window_proc),
                hInstance: instance,
                lpszClassName: CLASS,
                ..Default::default()
            };
            if RegisterClassExW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(PlatformError::Backend(
                    "overlay: the window class was refused".into(),
                ));
            }
            let window = |ex: WINDOW_EX_STYLE, name: PCWSTR| {
                CreateWindowExW(
                    ex | WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    CLASS,
                    name,
                    WS_POPUP,
                    desk.left,
                    desk.top,
                    w,
                    h,
                    None,
                    None,
                    Some(instance),
                    None,
                )
                .map_err(err("the overlay window"))
            };
            let draw = window(WS_EX_TRANSPARENT, w!("deskmage"))?;
            let mut s = Surface {
                draw,
                catcher: HWND::default(),
                instance,
                dc: HDC::default(),
                dib: HBITMAP::default(),
                old: HGDIOBJ::default(),
                bits: core::ptr::null_mut(),
                desk,
                input: Vec::new(),
                raised: None,
            };
            s.catcher = window(WINDOW_EX_STYLE(0), w!("deskmage review"))?;
            SetLayeredWindowAttributes(s.catcher, COLORREF(0), 1, LWA_ALPHA)
                .map_err(err("the review window"))?;
            // Older Windows cannot: the overlay then shows in captures.
            let _ = SetWindowDisplayAffinity(s.draw, WDA_EXCLUDEFROMCAPTURE);
            let _ = SetWindowDisplayAffinity(s.catcher, WDA_EXCLUDEFROMCAPTURE);
            s.dc = CreateCompatibleDC(None);
            let mut bits: *mut core::ffi::c_void = core::ptr::null_mut();
            s.dib = CreateDIBSection(Some(s.dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
                .map_err(err("the overlay's bitmap"))?;
            if bits.is_null() {
                return Err(PlatformError::Backend("the overlay has no bitmap".into()));
            }
            s.bits = bits.cast();
            s.old = SelectObject(s.dc, s.dib.into());
            // Fully transparent to start; shown without taking focus.
            if !s.update(None) {
                return Err(PlatformError::Backend(
                    "the overlay could not be drawn".into(),
                ));
            }
            let _ = ShowWindow(s.draw, SW_SHOWNOACTIVATE);
            Ok(s)
        }
    }

    fn len(&self) -> usize {
        self.desk.width as usize * self.desk.height as usize * 4
    }

    /// Show the bitmap: all of it, or the `dirty` part.
    fn update(&self, dirty: Option<IRect>) -> bool {
        let dst = POINT {
            x: self.desk.left,
            y: self.desk.top,
        };
        let size = SIZE {
            cx: self.desk.width,
            cy: self.desk.height,
        };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let rect = dirty.map(|r| RECT {
            left: r.x as i32,
            top: r.y as i32,
            right: (r.x + r.w) as i32,
            bottom: (r.y + r.h) as i32,
        });
        let info = UPDATELAYEREDWINDOWINFO {
            cbSize: size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
            hdcDst: HDC::default(),
            pptDst: &dst,
            psize: &size,
            hdcSrc: self.dc,
            pptSrc: &src,
            crKey: COLORREF(0),
            pblend: &blend,
            dwFlags: ULW_ALPHA,
            prcDirty: rect
                .as_ref()
                .map_or(core::ptr::null(), |r| r as *const RECT),
        };
        // SAFETY: every pointer in `info` is to a local alive for the call;
        // the DC holds the window-sized DIB.
        unsafe { UpdateLayeredWindowIndirect(self.draw, &info) }.as_bool()
    }

    /// Repaint `dirty` (the scene's points); false if Windows refused.
    fn paint(&mut self, dirty: Rect, shared: &Shared) -> bool {
        let (pm, px, input) = {
            let scene = shared.scene.lock().unwrap_or_else(|e| e.into_inner());
            let Some(px) = scene.to_pixels(dirty) else {
                return true;
            };
            let input: Vec<IRect> = scene
                .input_rects()
                .into_iter()
                .filter_map(|r| scene.to_pixels(r))
                .collect();
            (scene.render(px, &shared.font), px, input)
        };
        let Some(pm) = pm else { return true };
        let stride = self.desk.width as usize * 4;
        let row = px.w as usize * 4;
        // SAFETY: the DIB is `len()` bytes (32 bits a pixel, rows without
        // padding) until Drop; GDI does not touch it while this thread
        // writes. `px` lies within the surface (to_pixels clips to it).
        let bits = unsafe { std::slice::from_raw_parts_mut(self.bits, self.len()) };
        for (y, src) in pm.data().chunks_exact(row).enumerate() {
            let at = (px.y as usize + y) * stride + px.x as usize * 4;
            let dst = &mut bits[at..at + row];
            dst.copy_from_slice(src);
            screen::rgba_to_bgra(dst);
        }
        if !self.update(Some(px)) {
            return false;
        }
        let mut raise = self.raised.is_none_or(|t| t.elapsed() >= RAISE);
        if input != self.input {
            self.cut(&input);
            self.input = input;
            raise = true;
        }
        if raise {
            for hwnd in [self.draw, self.catcher] {
                // SAFETY: our own windows; no move, size or activation.
                let _ = unsafe {
                    SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    )
                };
            }
            self.raised = Some(Instant::now());
        }
        true
    }

    /// Cut the catcher to `rects` (surface pixels), hidden when none.
    fn cut(&self, rects: &[IRect]) {
        // SAFETY: regions made here are combined, and the result handed to
        // the window, which owns it from then; the parts are deleted.
        unsafe {
            if rects.is_empty() {
                let _ = ShowWindow(self.catcher, SW_HIDE);
                return;
            }
            let region = CreateRectRgn(0, 0, 0, 0);
            for r in rects {
                let part = CreateRectRgn(
                    r.x as i32,
                    r.y as i32,
                    (r.x + r.w) as i32,
                    (r.y + r.h) as i32,
                );
                CombineRgn(Some(region), Some(region), Some(part), RGN_OR);
                let _ = DeleteObject(part.into());
            }
            SetWindowRgn(self.catcher, Some(region), true);
            let _ = ShowWindow(self.catcher, SW_SHOWNOACTIVATE);
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        // SAFETY: releases what `create` made, each once, on its thread;
        // null handles (a partial Surface) are skipped.
        unsafe {
            if !self.dc.is_invalid() {
                if !self.old.is_invalid() {
                    SelectObject(self.dc, self.old);
                }
                let _ = DeleteDC(self.dc);
            }
            if !self.dib.is_invalid() {
                let _ = DeleteObject(self.dib.into());
            }
            for hwnd in [self.catcher, self.draw] {
                if !hwnd.is_invalid() {
                    let _ = DestroyWindow(hwnd);
                }
            }
            let _ = UnregisterClassW(CLASS, Some(self.instance));
        }
    }
}

/// Handle the thread's window messages; false once told to quit.
fn pump() -> bool {
    let mut msg = MSG::default();
    // SAFETY: messages for this thread's windows, dispatched to our
    // procedure.
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            if msg.message == WM_QUIT {
                return false;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    true
}

fn run(shared: Arc<Shared>, desk: VirtualDesktop, ready: mpsc::Sender<PlatformResult<()>>) {
    let mut surface = match Surface::create(desk) {
        Ok(s) => s,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    SHARED.with(|s| *s.borrow_mut() = Some(shared.clone()));
    let _ = ready.send(Ok(()));
    let mut gliding = false;
    let mut last = Instant::now();
    while pump() && !shared.stop.load(Ordering::SeqCst) {
        let now = Instant::now();
        let busy = {
            let mut scene = shared.scene.lock().unwrap_or_else(|e| e.into_inner());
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
        let dirty = shared
            .dirty
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if !dirty.into_iter().all(|d| surface.paint(d, &shared)) {
            break;
        }
        let pending = !shared
            .dirty
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty();
        let timeout = if busy || pending {
            FRAME.as_millis() as u32
        } else {
            u32::MAX
        };
        // SAFETY: the wake event stays open while `shared` lives.
        let _ = unsafe {
            MsgWaitForMultipleObjects(Some(&[shared.wake.handle()]), false, timeout, QS_ALLINPUT)
        };
    }
    SHARED.with(|s| *s.borrow_mut() = None);
    drop(surface);
}

/// The overlay windows, and the thread that paints them and hears clicks
/// on the review card.
pub struct WinOverlay {
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl WinOverlay {
    /// Over the whole virtual desktop, in Segoe UI (or Arial).
    pub fn new() -> PlatformResult<Self> {
        super::system::dpi_aware();
        let font = Font::system(None).ok_or_else(|| {
            PlatformError::Unsupported(
                "no font for the overlay: Segoe UI and Arial are missing from Windows\\Fonts"
                    .into(),
            )
        })?;
        let desk = super::input::desktop();
        let space = OverlaySpace {
            origin: Point::new(f64::from(desk.left), f64::from(desk.top)),
            scale: primary_scale(),
        };
        let surface = space.to_scene(Rect::new(
            f64::from(desk.left),
            f64::from(desk.top),
            f64::from(desk.width),
            f64::from(desk.height),
        ));
        let screens = monitors().into_iter().map(|r| space.to_scene(r)).collect();
        let mut scene = Scene::new(surface, space.scale, screens);
        if !animations() {
            scene.set_motion(Motion::None);
        }
        let shared = Arc::new(Shared {
            scene: Mutex::new(scene),
            font,
            space,
            dirty: Mutex::new(Dirty::default()),
            handlers: Mutex::new(Vec::new()),
            resume: Mutex::new(Vec::new()),
            wake: Event::new(false)?,
            stop: AtomicBool::new(false),
        });
        let (tx, rx) = mpsc::channel();
        let s2 = shared.clone();
        let thread = std::thread::Builder::new()
            .name("deskmage-overlay".into())
            .spawn(move || run(s2, desk, tx))
            .map_err(|e| PlatformError::Backend(format!("overlay: {e}")))?;
        match rx.recv() {
            Ok(Ok(())) => Ok(WinOverlay {
                shared,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err(PlatformError::Backend("the overlay's thread ended".into()))
            }
        }
    }

    /// Call `handler` when the user clicks a paused or stopped pill (a
    /// physical click, after the dwell).
    pub fn on_resume(&self, handler: impl Fn() + Send + Sync + 'static) {
        self.shared
            .resume
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Arc::new(handler));
    }

    /// Everything drawn now (global pixels).
    pub fn drawn(&self) -> Vec<Rect> {
        let scene = self.shared.scene.lock().unwrap_or_else(|e| e.into_inner());
        scene
            .drawn(&self.shared.font)
            .into_iter()
            .map(|r| self.shared.space.to_screen(r))
            .collect()
    }
}

impl Drop for WinOverlay {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.wake.set();
        if let Some(t) = self.thread.take()
            && t.thread().id() != std::thread::current().id()
        {
            let _ = t.join();
        }
    }
}

impl PlatformOverlay for WinOverlay {
    fn apply(&self, cmd: OverlayCommand) -> PlatformResult<()> {
        if self.thread.as_ref().is_none_or(|t| t.is_finished()) {
            return Err(PlatformError::Backend(
                "the overlay's windows are gone".into(),
            ));
        }
        // The scene changes now, so a card guards itself from this moment
        // (guard_rects reads it); the pixels follow on the overlay's thread.
        let cmd = self.shared.space.command(cmd);
        let dirty = self
            .shared
            .scene
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .apply(cmd, Instant::now(), &self.shared.font);
        if dirty.is_some() {
            self.shared.mark(dirty);
            self.shared.wake.set();
        }
        Ok(())
    }

    fn guard_rects(&self) -> Vec<Rect> {
        let scene = self.shared.scene.lock().unwrap_or_else(|e| e.into_inner());
        scene
            .guard_rects()
            .into_iter()
            .map(|r| self.shared.space.to_screen(r))
            .collect()
    }

    fn on_review(&self, handler: ReviewHandler) -> PlatformResult<()> {
        self.shared
            .handlers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Arc::from(handler));
        Ok(())
    }
}

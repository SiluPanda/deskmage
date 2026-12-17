//! Raw bindings to the Swift bridge (`swift/*.swift`). The only `unsafe`
//! code in the crate lives here, and each block states why it is sound.
//!
//! Ownership rules of the bridge:
//! * buffers returned by `od_*` functions are malloc'd by Swift; they are
//!   copied out here and returned with `od_free` exactly once;
//! * callback contexts are `Box`es leaked here and reclaimed only after
//!   the matching stop function returns, which Swift guarantees means the
//!   callback can no longer run;
//! * a Rust panic never unwinds into Swift: callbacks catch it.

#![allow(unsafe_code)]

use std::ffi::{CStr, CString, c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Mutex;

use zeroize::Zeroize;

/// Doubles per record written by `od_displays`.
pub(crate) const DISPLAY_RECORD: usize = 8;

type AxCallback = extern "C" fn(*mut c_void, i32, *const c_char, u64);
type TapCallback = extern "C" fn(*mut c_void, i32, i32, bool, f64, f64, u64, bool);
type OverlayCallback = extern "C" fn(*mut c_void, i32, u64, *const c_char);
type FrameCallback =
    extern "C" fn(*mut c_void, *const u8, i32, i32, isize, *const i32, i32, u64, i32);
type AudioInputCallback = extern "C" fn(*mut c_void, *const f32, i32, f64, u64);
type AudioOutputCallback = extern "C" fn(*mut c_void, *mut f32, i32, u64) -> i32;

unsafe extern "C" {
    fn od_free(p: *mut c_void);
    fn od_permissions() -> u32;
    fn od_request_permissions(mask: u32) -> u32;
    fn od_alert(title: *const c_char, text: *const c_char) -> bool;
    fn od_displays(out: *mut f64, capacity: i32) -> i32;

    fn od_ax_frontmost_pid() -> i32;
    fn od_ax_app_info(pid: i32, len: *mut isize) -> *mut u8;
    fn od_ax_snapshot(
        pid: i32,
        max_depth: i32,
        max_elements: i32,
        visible_only: bool,
        len: *mut isize,
    ) -> *mut u8;
    fn od_ax_read(handle: u64, len: *mut isize) -> *mut u8;
    fn od_ax_focused(pid: i32, len: *mut isize) -> *mut u8;
    fn od_ax_hit_test(x: f64, y: f64, len: *mut isize) -> *mut u8;
    fn od_ax_perform(handle: u64, op: i32, text: *const c_char, dx: i32, dy: i32) -> i32;
    fn od_ax_open_app(name: *const c_char, len: *mut isize) -> *mut u8;
    fn od_ax_secure_rects(
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        window: u32,
        out: *mut f64,
        capacity: i32,
    ) -> i32;
    fn od_ax_watch(pid: i32, callback: Option<AxCallback>, context: *mut c_void) -> u64;
    fn od_ax_unwatch(id: u64);

    fn od_input_post_key(keycode: u16, down: bool, pid: i32) -> i32;
    fn od_input_post_text(text: *const c_char, pid: i32) -> i32;
    fn od_input_post_mouse(
        kind: i32,
        button: i32,
        x: f64,
        y: f64,
        clicks: i32,
        mods: u8,
        pid: i32,
    ) -> i32;
    fn od_input_post_scroll(x: f64, y: f64, dx: i32, dy: i32, pid: i32) -> i32;
    fn od_input_cursor(out: *mut f64) -> bool;
    fn od_test_post_untagged_key(keycode: u16, down: bool, pid: i32) -> i32;
    fn od_input_tap_start(pid: i32, callback: Option<TapCallback>, context: *mut c_void) -> u64;
    fn od_input_tap_stop(id: u64);

    fn od_capture_start(
        display_id: u32,
        window_id: u32,
        analysis_width: i32,
        max_fps: i32,
        exclude: *const c_char,
        callback: Option<FrameCallback>,
        context: *mut c_void,
        info: *mut f64,
        err: *mut *mut u8,
        err_len: *mut isize,
    ) -> i64;
    fn od_capture_stop(id: i64);
    fn od_capture_screenshot(
        display_id: u32,
        window_id: u32,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        scale: f64,
        exclude: *const c_char,
        geom: *mut isize,
        err: *mut *mut u8,
        err_len: *mut isize,
    ) -> *mut u8;
    fn od_capture_clip_region(r: *mut f64) -> bool;

    fn od_overlay_set_callback(callback: Option<OverlayCallback>, context: *mut c_void);
    fn od_overlay_run(flags: u32) -> bool;
    fn od_overlay_quit();
    fn od_overlay_apply(json: *const c_char) -> i32;
    fn od_overlay_guard_rects(out: *mut f64, capacity: i32) -> i32;
    fn od_overlay_stats(out: *mut f64, reset: bool);
    fn od_overlay_measure_idle_cpu(ms: i32) -> f64;
    fn od_overlay_command_bar(show: bool);
    fn od_overlay_set_paused(paused: bool);
    fn od_overlay_status_item_present() -> bool;
    fn od_overlay_test_menu(index: i32);
    fn od_overlay_test_click(which: i32, tagged: bool) -> bool;
    fn od_overlay_canvas_window() -> u32;

    fn od_ocr_recognize(
        pixels: *const u8,
        width: i32,
        height: i32,
        stride: isize,
        format: i32,
        fast: bool,
        len: *mut isize,
    ) -> *mut u8;

    fn od_audio_now_ns() -> u64;
    fn od_audio_mic_status() -> i32;
    fn od_audio_request_mic(timeout_ms: i32) -> i32;
    fn od_audio_output_muted() -> i32;
    fn od_audio_set_output_muted(muted: bool) -> i32;
    fn od_keychain_find(
        service: *const c_char,
        account: *const c_char,
        out: *mut *mut u8,
        len: *mut isize,
        status: *mut i32,
    ) -> i32;
    fn od_audio_start(
        flags: u32,
        playback_rate: f64,
        io_frames: u32,
        on_input: Option<AudioInputCallback>,
        on_output: Option<AudioOutputCallback>,
        context: *mut c_void,
        info: *mut f64,
        err: *mut *mut u8,
        err_len: *mut isize,
    ) -> i64;
    fn od_audio_stop(id: i64);
}

// ------------------------------------------------------------------ system

pub(crate) fn permission_bits() -> u32 {
    // SAFETY: takes no arguments and only calls TCC preflight functions.
    unsafe { od_permissions() }
}

pub(crate) fn request_permissions(mask: u32) -> u32 {
    // SAFETY: scalar argument; calls TCC request functions.
    unsafe { od_request_permissions(mask) }
}

/// False off the main thread (or if a string holds a NUL).
pub(crate) fn alert(title: &str, text: &str) -> bool {
    let (Some(t), Some(m)) = (c_string(title), c_string(text)) else {
        return false;
    };
    // SAFETY: both pointers are NUL-terminated and outlive the call, which
    // copies them before returning.
    unsafe { od_alert(t.as_ptr(), m.as_ptr()) }
}

/// One record per active display, or `None` if CoreGraphics failed.
pub(crate) fn display_records() -> Option<Vec<[f64; DISPLAY_RECORD]>> {
    // SAFETY: a null buffer only queries the count; nothing is written.
    let n = unsafe { od_displays(std::ptr::null_mut(), 0) };
    let n = usize::try_from(n).ok()?;
    let mut buf = vec![[0f64; DISPLAY_RECORD]; n];
    let capacity = i32::try_from(n).ok()?;
    // SAFETY: `buf` is `n` contiguous records of DISPLAY_RECORD f64s, and the
    // bridge writes at most `capacity` (= n) records.
    let m = unsafe { od_displays(buf.as_mut_ptr().cast::<f64>(), capacity) };
    // A display may have been unplugged between the two calls.
    buf.truncate(usize::try_from(m).ok()?.min(n));
    Some(buf)
}

// ----------------------------------------------------------------- buffers

/// Copy a bridge-allocated buffer out and free it.
fn take(p: *mut u8, len: isize) -> Option<Vec<u8>> {
    if p.is_null() {
        return None;
    }
    let len = usize::try_from(len).unwrap_or(0);
    // SAFETY: the bridge returned `p` from malloc with `len` initialized
    // bytes (`odBuffer`); we read exactly those before freeing it once.
    let bytes = unsafe { std::slice::from_raw_parts(p, len) }.to_vec();
    // SAFETY: `p` came from the bridge's malloc and is freed exactly once.
    unsafe { od_free(p.cast()) };
    Some(bytes)
}

/// Call a bridge function that returns a JSON buffer.
fn json(call: impl FnOnce(*mut isize) -> *mut u8) -> Option<Vec<u8>> {
    let mut len: isize = 0;
    let p = call(&mut len);
    take(p, len)
}

fn c_string(s: &str) -> Option<CString> {
    CString::new(s).ok()
}

// ----------------------------------------------------------- accessibility

pub(crate) fn ax_frontmost_pid() -> i32 {
    // SAFETY: no arguments; reads AX/NSWorkspace state.
    unsafe { od_ax_frontmost_pid() }
}

pub(crate) fn ax_app_info(pid: i32) -> Option<Vec<u8>> {
    // SAFETY: `len` is a valid out-pointer for the duration of the call.
    json(|len| unsafe { od_ax_app_info(pid, len) })
}

pub(crate) fn ax_snapshot(
    pid: i32,
    max_depth: i32,
    max_elements: i32,
    visible_only: bool,
) -> Option<Vec<u8>> {
    // SAFETY: scalar arguments and a valid out-pointer.
    json(|len| unsafe { od_ax_snapshot(pid, max_depth, max_elements, visible_only, len) })
}

pub(crate) fn ax_read(handle: u64) -> Option<Vec<u8>> {
    // SAFETY: scalar argument and a valid out-pointer.
    json(|len| unsafe { od_ax_read(handle, len) })
}

pub(crate) fn ax_focused(pid: i32) -> Option<Vec<u8>> {
    // SAFETY: scalar argument and a valid out-pointer.
    json(|len| unsafe { od_ax_focused(pid, len) })
}

pub(crate) fn ax_hit_test(x: f64, y: f64) -> Option<Vec<u8>> {
    // SAFETY: scalar arguments and a valid out-pointer.
    json(|len| unsafe { od_ax_hit_test(x, y, len) })
}

/// Element operation codes understood by `od_ax_perform`.
pub(crate) enum AxOp<'a> {
    Press,
    Focus,
    SetValue(&'a str),
    InsertText(&'a str),
    ScrollBy(i32, i32),
    Raise,
}

/// 0 on success, -1 for an unknown handle, -2 for text with a NUL byte,
/// otherwise an AXError code.
pub(crate) fn ax_perform(handle: u64, op: AxOp<'_>) -> i32 {
    let (code, text, dx, dy) = match op {
        AxOp::Press => (0, None, 0, 0),
        AxOp::Focus => (1, None, 0, 0),
        AxOp::SetValue(t) => (2, Some(t), 0, 0),
        AxOp::InsertText(t) => (3, Some(t), 0, 0),
        AxOp::ScrollBy(dx, dy) => (4, None, dx, dy),
        AxOp::Raise => (5, None, 0, 0),
    };
    let text = match text.map(c_string) {
        Some(None) => return -2,
        Some(Some(c)) => Some(c),
        None => None,
    };
    let ptr = text.as_ref().map_or(std::ptr::null(), |c| c.as_ptr());
    // SAFETY: `ptr` is null or a NUL-terminated string that outlives the call.
    unsafe { od_ax_perform(handle, code, ptr, dx, dy) }
}

pub(crate) fn ax_open_app(name: &str) -> Option<Vec<u8>> {
    let name = c_string(name)?;
    // SAFETY: `name` is NUL-terminated and outlives the call.
    json(|len| unsafe { od_ax_open_app(name.as_ptr(), len) })
}

/// Why the secure fields could not be listed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SecureRectsError {
    /// Accessibility is not granted, or the window is gone.
    Unavailable,
    /// More fields kept appearing than the buffer had room for.
    Unsettled,
}

/// Secure text fields that can show in a capture of the region (of
/// `window` alone, if not 0), as `[x, y, w, h]` in global points.
///
/// The walk is the slow part of a screenshot, so it runs once into a
/// buffer with room to spare, and again only if more fields than that
/// turned up.
pub(crate) fn ax_secure_rects(
    [x, y, w, h]: [f64; 4],
    window: u32,
) -> Result<Vec<[f64; 4]>, SecureRectsError> {
    let mut buf = vec![[0f64; 4]; 64];
    for _ in 0..3 {
        let capacity = i32::try_from(buf.len()).map_err(|_| SecureRectsError::Unsettled)?;
        // SAFETY: `buf` holds `capacity` records of 4 f64s, and the bridge
        // writes at most `capacity` of them.
        let n =
            unsafe { od_ax_secure_rects(x, y, w, h, window, buf.as_mut_ptr().cast(), capacity) };
        let n = usize::try_from(n).map_err(|_| SecureRectsError::Unavailable)?;
        if n <= buf.len() {
            buf.truncate(n);
            return Ok(buf);
        }
        buf = vec![[0f64; 4]; n];
    }
    Err(SecureRectsError::Unsettled)
}

/// Receives (pid, notification name, element identity) on the AX thread.
pub(crate) type AxHandler = Box<dyn Fn(i32, &str, u64) + Send + Sync>;

extern "C" fn ax_trampoline(ctx: *mut c_void, pid: i32, name: *const c_char, identity: u64) {
    if ctx.is_null() || name.is_null() {
        return;
    }
    // SAFETY: `ctx` is the `Box<AxHandler>` leaked by `ax_watch`; it stays
    // alive until `od_ax_unwatch` has returned, after which Swift never
    // calls back. `name` is a NUL-terminated string valid for this call.
    let (handler, name) = unsafe { (&*ctx.cast::<AxHandler>(), CStr::from_ptr(name)) };
    let name = name.to_string_lossy();
    let _ = catch_unwind(AssertUnwindSafe(|| handler(pid, &name, identity)));
}

/// A running AX observer; stopping it (or dropping it) unregisters it.
pub(crate) struct AxWatch {
    id: u64,
    ctx: *mut AxHandler,
}

// SAFETY: the context is only touched by the AX thread (through the
// trampoline) and by `drop`, which runs after Swift stopped calling back;
// the handler itself is `Send + Sync`.
unsafe impl Send for AxWatch {}

pub(crate) fn ax_watch(pid: i32, handler: AxHandler) -> Option<AxWatch> {
    let ctx = Box::into_raw(Box::new(handler));
    // SAFETY: `ctx` is a valid leaked Box that outlives the watch (it is
    // freed in `AxWatch::drop` after `od_ax_unwatch`).
    let id = unsafe { od_ax_watch(pid, Some(ax_trampoline), ctx.cast()) };
    if id == 0 {
        // SAFETY: the watch was not created, so Swift holds no reference.
        drop(unsafe { Box::from_raw(ctx) });
        return None;
    }
    Some(AxWatch { id, ctx })
}

impl Drop for AxWatch {
    fn drop(&mut self) {
        // SAFETY: `id` came from `od_ax_watch`; when this returns the
        // callback can no longer run.
        unsafe { od_ax_unwatch(self.id) };
        // SAFETY: `ctx` was leaked in `ax_watch` and nothing references it now.
        drop(unsafe { Box::from_raw(self.ctx) });
    }
}

// ------------------------------------------------------------------- input

fn status(code: i32) -> Result<(), i32> {
    if code == 0 { Ok(()) } else { Err(code) }
}

pub(crate) fn post_key(keycode: u16, down: bool, pid: i32) -> Result<(), i32> {
    // SAFETY: scalar arguments.
    status(unsafe { od_input_post_key(keycode, down, pid) })
}

pub(crate) fn post_text(text: &str, pid: i32) -> Result<(), i32> {
    let c = c_string(text).ok_or(-2)?;
    // SAFETY: `c` is NUL-terminated and outlives the call.
    status(unsafe { od_input_post_text(c.as_ptr(), pid) })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn post_mouse(
    kind: i32,
    button: i32,
    x: f64,
    y: f64,
    clicks: i32,
    mods: u8,
    pid: i32,
) -> Result<(), i32> {
    // SAFETY: scalar arguments.
    status(unsafe { od_input_post_mouse(kind, button, x, y, clicks, mods, pid) })
}

pub(crate) fn post_scroll(x: f64, y: f64, dx: i32, dy: i32, pid: i32) -> Result<(), i32> {
    // SAFETY: scalar arguments.
    status(unsafe { od_input_post_scroll(x, y, dx, dy, pid) })
}

pub(crate) fn cursor() -> Option<(f64, f64)> {
    let mut out = [0f64; 2];
    // SAFETY: `out` has room for the two doubles the bridge writes.
    unsafe { od_input_cursor(out.as_mut_ptr()) }.then_some((out[0], out[1]))
}

/// Test support: an untagged key event, as another process would post it.
pub(crate) fn post_untagged_key(keycode: u16, down: bool, pid: i32) -> Result<(), i32> {
    // SAFETY: scalar arguments.
    status(unsafe { od_test_post_untagged_key(keycode, down, pid) })
}

/// One event from the tap, as the bridge reports it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TapEvent {
    pub kind: i32,
    pub keycode: i32,
    pub autorepeat: bool,
    pub x: f64,
    pub y: f64,
    pub at_ns: u64,
    pub synthetic: bool,
}

pub(crate) type TapHandler = Box<dyn FnMut(TapEvent) + Send>;

#[allow(clippy::too_many_arguments)]
extern "C" fn tap_trampoline(
    ctx: *mut c_void,
    kind: i32,
    keycode: i32,
    autorepeat: bool,
    x: f64,
    y: f64,
    at_ns: u64,
    synthetic: bool,
) {
    if ctx.is_null() {
        return;
    }
    // SAFETY: `ctx` is the `Mutex<TapHandler>` leaked by `tap_start`; it
    // stays alive until `od_input_tap_stop` has returned.
    let handler = unsafe { &*ctx.cast::<Mutex<TapHandler>>() };
    let ev = TapEvent {
        kind,
        keycode,
        autorepeat,
        x,
        y,
        at_ns,
        synthetic,
    };
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let mut h = handler.lock().unwrap_or_else(|e| e.into_inner());
        h(ev);
    }));
}

/// A running tap; dropping it removes the tap.
pub(crate) struct Tap {
    id: u64,
    ctx: *mut Mutex<TapHandler>,
}

// SAFETY: the context is only used by the tap thread (via the trampoline,
// under the mutex) and by `drop` after the tap stopped.
unsafe impl Send for Tap {}

pub(crate) fn tap_start(pid: i32, handler: TapHandler) -> Option<Tap> {
    let ctx = Box::into_raw(Box::new(Mutex::new(handler)));
    // SAFETY: `ctx` is a valid leaked Box that outlives the tap.
    let id = unsafe { od_input_tap_start(pid, Some(tap_trampoline), ctx.cast()) };
    if id == 0 {
        // SAFETY: no tap was created, so Swift holds no reference to `ctx`.
        drop(unsafe { Box::from_raw(ctx) });
        return None;
    }
    Some(Tap { id, ctx })
}

impl Drop for Tap {
    fn drop(&mut self) {
        // SAFETY: `id` came from `od_input_tap_start`; afterwards the
        // callback cannot run.
        unsafe { od_input_tap_stop(self.id) };
        // SAFETY: `ctx` was leaked in `tap_start` and is unreferenced now.
        drop(unsafe { Box::from_raw(self.ctx) });
    }
}

// ----------------------------------------------------------------- capture

/// One callback from a capture stream.
pub(crate) enum CaptureFrame<'a> {
    /// New luma pixels (`stride` bytes per row) with the compositor's dirty
    /// rects in frame pixels (`None`: unknown).
    Luma {
        data: &'a [u8],
        width: u32,
        height: u32,
        stride: usize,
        dirty: Option<&'a [[i32; 4]]>,
    },
    /// Identical to the previous frame.
    Unchanged,
    /// The stream ended on its own.
    Stopped,
}

pub(crate) type FrameHandler = Box<dyn FnMut(CaptureFrame<'_>) + Send>;

#[allow(clippy::too_many_arguments)]
extern "C" fn frame_trampoline(
    ctx: *mut c_void,
    luma: *const u8,
    width: i32,
    height: i32,
    stride: isize,
    rects: *const i32,
    rect_count: i32,
    _at_ns: u64,
    kind: i32,
) {
    if ctx.is_null() {
        return;
    }
    // SAFETY: `ctx` is the `Mutex<FrameHandler>` leaked by `capture_start`;
    // it stays alive until `od_capture_stop` has returned.
    let handler = unsafe { &*ctx.cast::<Mutex<FrameHandler>>() };
    let frame = match kind {
        0 => {
            let (Ok(w), Ok(h), Ok(stride)) = (
                u32::try_from(width),
                u32::try_from(height),
                usize::try_from(stride),
            ) else {
                return;
            };
            if luma.is_null() || w == 0 || h == 0 || stride < w as usize {
                return;
            }
            // SAFETY: the bridge passes the locked Y plane of the frame:
            // `height` rows of `stride` bytes, valid until we return.
            let data = unsafe { std::slice::from_raw_parts(luma, stride * h as usize) };
            let dirty = match usize::try_from(rect_count) {
                Ok(0) => Some(&[][..]),
                Ok(n) if !rects.is_null() => {
                    // SAFETY: `rects` holds `rect_count` quads of i32,
                    // valid until we return.
                    Some(unsafe { std::slice::from_raw_parts(rects.cast::<[i32; 4]>(), n) })
                }
                _ => None,
            };
            CaptureFrame::Luma {
                data,
                width: w,
                height: h,
                stride,
                dirty,
            }
        }
        1 => CaptureFrame::Unchanged,
        _ => CaptureFrame::Stopped,
    };
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let mut h = handler.lock().unwrap_or_else(|e| e.into_inner());
        h(frame);
    }));
}

/// A bridge error as `(code, message)`.
fn bridge_err(p: *mut u8, len: isize) -> (String, String) {
    let fallback = || ("backend".to_string(), "unknown capture error".to_string());
    let Some(bytes) = take(p, len) else {
        return fallback();
    };
    #[derive(serde::Deserialize)]
    struct E {
        code: String,
        message: String,
    }
    #[derive(serde::Deserialize)]
    struct W {
        error: E,
    }
    serde_json::from_slice::<W>(&bytes)
        .map_or_else(|_| fallback(), |w| (w.error.code, w.error.message))
}

/// A running capture stream; dropping it stops the stream.
pub(crate) struct CaptureStream {
    id: i64,
    ctx: *mut Mutex<FrameHandler>,
}

// SAFETY: the context is only used by the capture queue (via the
// trampoline, under the mutex) and by `drop` after the stream stopped.
unsafe impl Send for CaptureStream {}

/// Start streaming; returns the stream and the global-point region the
/// frames cover.
pub(crate) fn capture_start(
    display_id: u32,
    window_id: u32,
    analysis_width: i32,
    max_fps: i32,
    exclude: &[String],
    handler: FrameHandler,
) -> Result<(CaptureStream, [f64; 4]), (String, String)> {
    let exclude = c_string(&exclude.join(",")).ok_or_else(|| {
        (
            "backend".to_string(),
            "bundle id with a NUL byte".to_string(),
        )
    })?;
    let ctx = Box::into_raw(Box::new(Mutex::new(handler)));
    let mut info = [0f64; 4];
    let mut err: *mut u8 = std::ptr::null_mut();
    let mut err_len: isize = 0;
    // SAFETY: `ctx` is a valid leaked Box that outlives the stream; `exclude`
    // is NUL-terminated; `info` has room for 4 doubles; the error
    // out-pointers are valid for the call.
    let id = unsafe {
        od_capture_start(
            display_id,
            window_id,
            analysis_width,
            max_fps,
            exclude.as_ptr(),
            Some(frame_trampoline),
            ctx.cast(),
            info.as_mut_ptr(),
            &mut err,
            &mut err_len,
        )
    };
    if id == 0 {
        // SAFETY: no stream was created, so Swift holds no reference to `ctx`.
        drop(unsafe { Box::from_raw(ctx) });
        return Err(bridge_err(err, err_len));
    }
    Ok((CaptureStream { id, ctx }, info))
}

impl Drop for CaptureStream {
    fn drop(&mut self) {
        // SAFETY: `id` came from `od_capture_start`; once stop returns no
        // callback is running and none will start.
        unsafe { od_capture_stop(self.id) };
        // SAFETY: `ctx` was leaked in `capture_start` and is unreferenced now.
        drop(unsafe { Box::from_raw(self.ctx) });
    }
}

/// BGRA pixels of a screenshot.
pub(crate) struct Bgra {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub stride: usize,
}

pub(crate) fn capture_screenshot(
    display_id: u32,
    window_id: u32,
    region: [f64; 4],
    scale: f64,
    exclude: &[String],
) -> Result<Bgra, (String, String)> {
    let exclude = c_string(&exclude.join(",")).ok_or_else(|| {
        (
            "backend".to_string(),
            "bundle id with a NUL byte".to_string(),
        )
    })?;
    let mut geom = [0isize; 3];
    let mut err: *mut u8 = std::ptr::null_mut();
    let mut err_len: isize = 0;
    // SAFETY: `exclude` is NUL-terminated; `geom` has room for 3 values;
    // the error out-pointers are valid for the call.
    let p = unsafe {
        od_capture_screenshot(
            display_id,
            window_id,
            region[0],
            region[1],
            region[2],
            region[3],
            scale,
            exclude.as_ptr(),
            geom.as_mut_ptr(),
            &mut err,
            &mut err_len,
        )
    };
    if p.is_null() {
        return Err(bridge_err(err, err_len));
    }
    let (w, h, stride) = (
        usize::try_from(geom[0]).unwrap_or(0),
        usize::try_from(geom[1]).unwrap_or(0),
        usize::try_from(geom[2]).unwrap_or(0),
    );
    // `take` copies `stride * h` bytes (what the bridge allocated) and frees.
    let len = isize::try_from(stride * h).unwrap_or(0);
    let data = take(p, len).unwrap_or_default();
    Ok(Bgra {
        data,
        width: u32::try_from(w).unwrap_or(0),
        height: u32::try_from(h).unwrap_or(0),
        stride,
    })
}

/// Clip a global-point region to the display holding its center.
pub(crate) fn capture_clip_region(r: [f64; 4]) -> Option<[f64; 4]> {
    let mut r = r;
    // SAFETY: `r` holds the 4 doubles the bridge reads and rewrites.
    unsafe { od_capture_clip_region(r.as_mut_ptr()) }.then_some(r)
}

// --------------------------------------------------------------------- ocr

/// Vision text recognition over `pixels` (BGRA when `!gray`).
pub(crate) fn ocr_recognize(
    pixels: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    gray: bool,
    fast: bool,
) -> Option<Vec<u8>> {
    let bpp = if gray { 1 } else { 4 };
    let rows_ok = height > 0
        && stride >= width as usize * bpp
        && pixels.len() >= stride * (height as usize - 1) + width as usize * bpp;
    // Vision reads whole rows of `stride` bytes.
    if !rows_ok || pixels.len() < stride * height as usize {
        return None;
    }
    let (w, h, st) = (
        i32::try_from(width).ok()?,
        i32::try_from(height).ok()?,
        isize::try_from(stride).ok()?,
    );
    // SAFETY: `pixels` holds `height` rows of `stride` bytes (checked above)
    // and outlives the call; Vision does not retain it.
    json(|len| unsafe { od_ocr_recognize(pixels.as_ptr(), w, h, st, i32::from(gray), fast, len) })
}

// ----------------------------------------------------------------- overlay

pub(crate) type OverlayHandler = std::sync::Arc<dyn Fn(i32, u64, Option<&str>) + Send + Sync>;

/// The overlay is a process-wide singleton (AppKit's NSApplication is), so
/// its handler lives in a static rather than a leaked context.
static OVERLAY_HANDLER: Mutex<Option<OverlayHandler>> = Mutex::new(None);

extern "C" fn overlay_trampoline(_ctx: *mut c_void, kind: i32, id: u64, text: *const c_char) {
    let handler = OVERLAY_HANDLER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let Some(handler) = handler else { return };
    let text = if text.is_null() {
        None
    } else {
        // SAFETY: a non-null `text` is a NUL-terminated string the bridge
        // keeps alive for the duration of this call.
        Some(
            unsafe { CStr::from_ptr(text) }
                .to_string_lossy()
                .into_owned(),
        )
    };
    let _ = catch_unwind(AssertUnwindSafe(|| handler(kind, id, text.as_deref())));
}

/// Route every overlay event to `handler` (replacing any previous one).
pub(crate) fn overlay_set_handler(handler: OverlayHandler) {
    *OVERLAY_HANDLER.lock().unwrap_or_else(|e| e.into_inner()) = Some(handler);
    // SAFETY: the trampoline ignores its context and reads the static.
    unsafe { od_overlay_set_callback(Some(overlay_trampoline), std::ptr::null_mut()) };
}

/// Run AppKit on the calling (main) thread until `overlay_quit`.
pub(crate) fn overlay_run(flags: u32) -> bool {
    // SAFETY: scalar argument; the bridge refuses to run off the main thread.
    unsafe { od_overlay_run(flags) }
}

pub(crate) fn overlay_quit() {
    // SAFETY: no arguments; schedules the stop on the main queue.
    unsafe { od_overlay_quit() }
}

/// 0 applied (or queued), -1 rejected, -2 the main loop did not respond.
pub(crate) fn overlay_apply(json: &str) -> i32 {
    let Some(c) = c_string(json) else { return -1 };
    // SAFETY: `c` is NUL-terminated and outlives the call (it is parsed
    // before the call returns).
    unsafe { od_overlay_apply(c.as_ptr()) }
}

pub(crate) fn overlay_guard_rects() -> Vec<[f64; 4]> {
    // SAFETY: a null buffer only counts; nothing is written.
    let n = unsafe { od_overlay_guard_rects(std::ptr::null_mut(), 0) };
    let Ok(n) = usize::try_from(n) else {
        return Vec::new();
    };
    let mut buf = vec![[0f64; 4]; n];
    let cap = i32::try_from(n).unwrap_or(0);
    // SAFETY: `buf` holds `n` records of 4 f64s; at most `cap` are written.
    let m = unsafe { od_overlay_guard_rects(buf.as_mut_ptr().cast(), cap) };
    buf.truncate(usize::try_from(m).unwrap_or(0).min(n));
    buf
}

/// Doubles written by `od_overlay_stats`.
pub(crate) const OVERLAY_STATS: usize = 11;

pub(crate) fn overlay_stats(reset: bool) -> [f64; OVERLAY_STATS] {
    let mut out = [0f64; OVERLAY_STATS];
    // SAFETY: `out` has room for the OVERLAY_STATS doubles the bridge writes.
    unsafe { od_overlay_stats(out.as_mut_ptr(), reset) };
    out
}

pub(crate) fn overlay_measure_idle_cpu(ms: i32) -> f64 {
    // SAFETY: scalar argument; blocks this thread for the window.
    unsafe { od_overlay_measure_idle_cpu(ms) }
}

pub(crate) fn overlay_command_bar(show: bool) {
    // SAFETY: scalar argument.
    unsafe { od_overlay_command_bar(show) }
}

pub(crate) fn overlay_set_paused(paused: bool) {
    // SAFETY: scalar argument.
    unsafe { od_overlay_set_paused(paused) }
}

pub(crate) fn overlay_status_item_present() -> bool {
    // SAFETY: no arguments.
    unsafe { od_overlay_status_item_present() }
}

pub(crate) fn overlay_test_menu(index: i32) {
    // SAFETY: scalar argument; out-of-range indices are ignored.
    unsafe { od_overlay_test_menu(index) }
}

pub(crate) fn overlay_test_click(which: i32, tagged: bool) -> bool {
    // SAFETY: scalar arguments.
    unsafe { od_overlay_test_click(which, tagged) }
}

pub(crate) fn overlay_canvas_window() -> u32 {
    // SAFETY: no arguments.
    unsafe { od_overlay_canvas_window() }
}

// ------------------------------------------------------------------- audio

/// The clock of audio timestamps and of the input tap (ns).
pub(crate) fn audio_now_ns() -> u64 {
    // SAFETY: no arguments; reads CLOCK_UPTIME_RAW.
    unsafe { od_audio_now_ns() }
}

/// 0 not determined, 1 restricted, 2 denied, 3 granted. Never prompts.
pub(crate) fn audio_mic_status() -> i32 {
    // SAFETY: no arguments; reads the TCC status.
    unsafe { od_audio_mic_status() }
}

/// Prompts only while the permission is undetermined; blocks this thread
/// (never the main one) for the answer, at most `timeout_ms`.
pub(crate) fn audio_request_mic(timeout_ms: i32) -> i32 {
    // SAFETY: scalar argument.
    unsafe { od_audio_request_mic(timeout_ms) }
}

/// 1 muted, 0 not, -1 no output or no mute control.
pub(crate) fn audio_output_muted() -> i32 {
    // SAFETY: no arguments; reads a CoreAudio property.
    unsafe { od_audio_output_muted() }
}

// ---------------------------------------------------------------- keychain

/// A read-only keychain lookup.
pub(crate) enum KeychainFind {
    /// The item's bytes (the caller wipes them).
    Found(Vec<u8>),
    Missing,
    /// It exists, but reading it needs the user's approval.
    NeedsApproval,
    /// Another failure, with its OSStatus.
    Failed(i32),
}

/// The generic password `service` / `account`, never prompting.
pub(crate) fn keychain_find(service: &str, account: &str) -> KeychainFind {
    const ERR_SEC_PARAM: i32 = -50;
    let (Some(service), Some(account)) = (c_string(service), c_string(account)) else {
        return KeychainFind::Failed(ERR_SEC_PARAM);
    };
    let mut out: *mut u8 = std::ptr::null_mut();
    let mut len: isize = 0;
    let mut status: i32 = 0;
    // SAFETY: both strings are NUL-terminated and outlive the call; the
    // three out-pointers are valid locals the bridge writes once each.
    let r = unsafe {
        od_keychain_find(
            service.as_ptr(),
            account.as_ptr(),
            &mut out,
            &mut len,
            &mut status,
        )
    };
    match r {
        1 if !out.is_null() => {
            let n = usize::try_from(len).unwrap_or(0);
            // SAFETY: the bridge malloc'd `out` with `n` initialized bytes,
            // and nothing else refers to it.
            let raw = unsafe { std::slice::from_raw_parts_mut(out, n) };
            let bytes = raw.to_vec();
            // Volatile writes, which no optimizer (LTO included) may drop,
            // wipe the secret before the buffer goes back to the allocator.
            raw.zeroize();
            // SAFETY: `out` came from the bridge's malloc, `raw` is no
            // longer used, and it is freed once.
            unsafe { od_free(out.cast()) };
            KeychainFind::Found(bytes)
        }
        0 => KeychainFind::Missing,
        -1 => KeychainFind::NeedsApproval,
        _ => KeychainFind::Failed(status),
    }
}

/// 1 changed, 0 already so, -1 no mute control, -2 read-only, -3 failed.
pub(crate) fn audio_set_output_muted(muted: bool) -> i32 {
    // SAFETY: scalar argument; writes a CoreAudio property only if it
    // differs.
    unsafe { od_audio_set_output_muted(muted) }
}

/// Microphone samples (channel 0), their rate, and the time of the first.
pub(crate) type AudioInput = Box<dyn FnMut(&[f32], f64, u64) + Send>;
/// Fill the buffer; the time is when its first sample leaves the speaker.
/// Returns how many samples came from the queue.
pub(crate) type AudioOutput = Box<dyn FnMut(&mut [f32], u64) -> usize + Send>;

/// The real-time callbacks of one stream. The bridge runs every callback
/// of a stream under one lock, so they never overlap.
pub(crate) struct AudioCallbacks {
    pub input: Option<AudioInput>,
    pub output: Option<AudioOutput>,
}

extern "C" fn audio_input_trampoline(
    ctx: *mut c_void,
    samples: *const f32,
    frames: i32,
    rate: f64,
    at_ns: u64,
) {
    let Ok(n) = usize::try_from(frames) else {
        return;
    };
    if ctx.is_null() || samples.is_null() || n == 0 {
        return;
    }
    // SAFETY: `ctx` is the `AudioCallbacks` leaked by `audio_start`, alive
    // until `od_audio_stop` has returned; the bridge never runs two
    // callbacks of a stream at once, so this is the only reference.
    let cbs = unsafe { &mut *ctx.cast::<AudioCallbacks>() };
    // SAFETY: the bridge passes `frames` samples, valid until we return.
    let data = unsafe { std::slice::from_raw_parts(samples, n) };
    if let Some(f) = cbs.input.as_mut() {
        let _ = catch_unwind(AssertUnwindSafe(|| f(data, rate, at_ns)));
    }
}

extern "C" fn audio_output_trampoline(
    ctx: *mut c_void,
    out: *mut f32,
    frames: i32,
    at_ns: u64,
) -> i32 {
    let Ok(n) = usize::try_from(frames) else {
        return 0;
    };
    if ctx.is_null() || out.is_null() || n == 0 {
        return 0;
    }
    // SAFETY: as in `audio_input_trampoline`.
    let cbs = unsafe { &mut *ctx.cast::<AudioCallbacks>() };
    // SAFETY: the bridge passes a buffer of `frames` samples for us to
    // fill, valid and unaliased until we return.
    let buf = unsafe { std::slice::from_raw_parts_mut(out, n) };
    let Some(f) = cbs.output.as_mut() else {
        return 0;
    };
    catch_unwind(AssertUnwindSafe(|| f(buf, at_ns)))
        .map_or(0, |filled| i32::try_from(filled.min(n)).unwrap_or(0))
}

/// What a started stream reports.
#[derive(Clone, Copy, Debug)]
pub(crate) struct AudioStreamInfo {
    pub input_rate: f64,
    pub input_channels: u32,
    pub output_rate: f64,
    pub output_latency_ns: u64,
    pub voice_processing: bool,
}

/// A running voice stream; dropping it stops the engine.
pub(crate) struct AudioStreamFfi {
    id: i64,
    ctx: *mut AudioCallbacks,
}

// SAFETY: the context is only used by the audio threads (through the
// trampolines, one at a time) and by `drop` after the stream stopped.
unsafe impl Send for AudioStreamFfi {}

/// Bits of `od_audio_start`'s flags.
pub(crate) const AUDIO_CAPTURE: u32 = 1;
pub(crate) const AUDIO_VOICE_PROCESSING: u32 = 2;
pub(crate) const AUDIO_PLAY: u32 = 4;
pub(crate) const AUDIO_DUCK_OTHERS: u32 = 8;

pub(crate) fn audio_start(
    flags: u32,
    playback_rate: f64,
    io_frames: u32,
    callbacks: AudioCallbacks,
) -> Result<(AudioStreamFfi, AudioStreamInfo), (String, String)> {
    let on_input = callbacks
        .input
        .is_some()
        .then_some(audio_input_trampoline as AudioInputCallback);
    let on_output = callbacks
        .output
        .is_some()
        .then_some(audio_output_trampoline as AudioOutputCallback);
    let ctx = Box::into_raw(Box::new(callbacks));
    let mut info = [0f64; 5];
    let mut err: *mut u8 = std::ptr::null_mut();
    let mut err_len: isize = 0;
    // SAFETY: `ctx` is a valid leaked Box that outlives the stream; `info`
    // has room for the 5 doubles written; the error out-pointers are valid
    // for the call.
    let id = unsafe {
        od_audio_start(
            flags,
            playback_rate,
            io_frames,
            on_input,
            on_output,
            ctx.cast(),
            info.as_mut_ptr(),
            &mut err,
            &mut err_len,
        )
    };
    if id == 0 {
        // SAFETY: no stream was created, so Swift holds no reference to `ctx`.
        drop(unsafe { Box::from_raw(ctx) });
        return Err(bridge_err(err, err_len));
    }
    let info = AudioStreamInfo {
        input_rate: info[0],
        input_channels: info[1] as u32,
        output_rate: info[2],
        output_latency_ns: info[3] as u64,
        voice_processing: info[4] != 0.0,
    };
    Ok((AudioStreamFfi { id, ctx }, info))
}

impl Drop for AudioStreamFfi {
    fn drop(&mut self) {
        // SAFETY: `id` came from `od_audio_start`; once stop returns no
        // callback is running and none will start.
        unsafe { od_audio_stop(self.id) };
        // SAFETY: `ctx` was leaked in `audio_start` and is unreferenced now.
        drop(unsafe { Box::from_raw(self.ctx) });
    }
}

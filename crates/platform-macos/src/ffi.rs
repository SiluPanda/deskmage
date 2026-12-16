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

/// Doubles per record written by `od_displays`.
pub(crate) const DISPLAY_RECORD: usize = 8;

type AxCallback = extern "C" fn(*mut c_void, i32, *const c_char, u64);
type TapCallback = extern "C" fn(*mut c_void, i32, i32, bool, f64, f64, u64, bool);

unsafe extern "C" {
    fn od_free(p: *mut c_void);
    fn od_permissions() -> u32;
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
    fn od_ax_secure_rects(x: f64, y: f64, w: f64, h: f64, out: *mut f64, capacity: i32) -> i32;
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
}

// ------------------------------------------------------------------ system

pub(crate) fn permission_bits() -> u32 {
    // SAFETY: takes no arguments and only calls TCC preflight functions.
    unsafe { od_permissions() }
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

/// Secure text fields in on-screen windows of other processes that
/// intersect the region, as `[x, y, w, h]` in global points.
pub(crate) fn ax_secure_rects(x: f64, y: f64, w: f64, h: f64) -> Option<Vec<[f64; 4]>> {
    // SAFETY: a null buffer only counts; nothing is written.
    let n = unsafe { od_ax_secure_rects(x, y, w, h, std::ptr::null_mut(), 0) };
    let n = usize::try_from(n).ok()?;
    let mut buf = vec![[0f64; 4]; n];
    let capacity = i32::try_from(n).ok()?;
    // SAFETY: `buf` holds `n` records of 4 f64s; at most `capacity` are written.
    let m = unsafe { od_ax_secure_rects(x, y, w, h, buf.as_mut_ptr().cast(), capacity) };
    // The UI may have changed between the calls; keep what was written.
    buf.truncate(usize::try_from(m).ok()?.min(n));
    Some(buf)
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

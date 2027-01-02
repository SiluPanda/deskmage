//! Raw bindings to the Swift bridge (`swift/*.swift`). The only `unsafe`
//! code in the crate lives here, and each block states why it is sound.
//!
//! Ownership rules of the bridge:
//! * buffers returned by `od_*` functions are malloc'd by Swift; they are
//!   copied out here and returned with `od_free` exactly once;
//! * a callback context is an `Arc` whose raw pointer the bridge holds
//!   until the matching stop function returns, after which Swift never
//!   calls back. Each call holds a count of its own for as long as it
//!   runs, so a handle a callback drops from inside that callback (a
//!   one-shot watcher) frees the context only once the call has returned.
//!   The real-time audio callbacks are the exception: their contexts are
//!   `Box`es that only this crate's own closures reach, and those never
//!   stop their stream;
//! * a Rust panic never unwinds into Swift: callbacks catch it.

#![allow(unsafe_code)]

use std::ffi::{CStr, CString, c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};

use deskmage_core::platform::{SliderRange, Taken};

use zeroize::Zeroize;

/// Doubles per record written by `od_displays`.
pub(crate) const DISPLAY_RECORD: usize = 8;

type AxCallback = extern "C" fn(*mut c_void, i32, *const c_char, u64);
type TapCallback = extern "C" fn(*mut c_void, i32, i32, bool, f64, f64, u64, bool);
type OverlayCallback = extern "C" fn(*mut c_void, i32, u64, *const c_char);
type FrameCallback =
    extern "C" fn(*mut c_void, *const u8, i32, i32, isize, *const i32, i32, u64, i32);
type AudioInputCallback = extern "C" fn(*mut c_void, *const f32, i32, i32, f64, u64);
type AudioOutputCallback = extern "C" fn(*mut c_void, *mut f32, i32, u64) -> i32;

unsafe extern "C" {
    fn od_free(p: *mut c_void);
    fn od_permissions() -> u32;
    fn od_accessibility_name() -> *const c_char;
    fn od_ask_permissions(wanted: u32) -> i32;
    fn od_alert(title: *const c_char, text: *const c_char) -> bool;
    fn od_displays(out: *mut f64, capacity: i32) -> i32;
    fn od_on_a_display(x: f64, y: f64) -> bool;

    fn od_ax_frontmost_pid() -> i32;
    fn od_ax_app_info(pid: i32, len: *mut isize) -> *mut u8;
    fn od_ax_snapshot(
        pid: i32,
        max_depth: i32,
        max_elements: i32,
        visible_only: bool,
        len: *mut isize,
    ) -> *mut u8;
    fn od_ax_menus(pid: i32, len: *mut isize) -> *mut u8;
    fn od_ax_read(handle: u64, len: *mut isize) -> *mut u8;
    fn od_ax_read_box(handle: u64, len: *mut isize) -> *mut u8;
    fn od_ax_focused(pid: i32, len: *mut isize) -> *mut u8;
    fn od_ax_default_button(near: u64, pid: i32, len: *mut isize) -> *mut u8;
    fn od_ax_hit_test(x: f64, y: f64, len: *mut isize) -> *mut u8;
    fn od_ax_holders(handle: u64, len: *mut isize) -> *mut u8;
    fn od_ax_perform(handle: u64, op: i32, text: *const c_char, dx: i32, dy: i32) -> i32;
    fn od_ax_show(handle: u64) -> i32;
    fn od_ax_inserts(handle: u64) -> i32;
    fn od_ax_takes_value(handle: u64, lines: i32) -> i32;
    fn od_ax_taken(handle: u64) -> i32;
    fn od_ax_draws_at_once(handle: u64) -> i32;
    fn od_ax_range(handle: u64, out: *mut f64) -> i32;
    fn od_ax_open_app(name: *const c_char, len: *mut isize) -> *mut u8;
    fn od_ax_open_url(url: *const c_char, len: *mut isize) -> *mut u8;
    fn od_ax_apps(len: *mut isize) -> *mut u8;
    fn od_ax_installed(len: *mut isize) -> *mut u8;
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
        covered: *mut f64,
        err: *mut *mut u8,
        err_len: *mut isize,
    ) -> *mut u8;
    fn od_capture_clip_region(r: *mut f64, window_id: u32) -> bool;

    fn od_overlay_set_callback(callback: Option<OverlayCallback>, context: *mut c_void);
    fn od_overlay_run(flags: u32) -> bool;
    fn od_overlay_quit();
    fn od_overlay_apply(json: *const c_char) -> i32;
    fn od_overlay_guard_rects(out: *mut f64, capacity: i32) -> i32;
    fn od_overlay_stats(out: *mut f64, reset: bool);
    fn od_overlay_measure_idle_cpu(ms: i32) -> f64;
    fn od_overlay_command_bar(show: bool);
    fn od_overlay_set_answering(yes: bool);
    fn od_overlay_set_paused(paused: bool);
    fn od_overlay_status_item_present() -> bool;
    fn od_overlay_test_menu(index: i32);
    fn od_overlay_test_shortcut(down: bool);
    fn od_overlay_test_click(which: i32, tagged: bool) -> bool;
    fn od_overlay_canvas_window() -> u32;
    fn od_overlay_test_screen_change();
    fn od_overlay_test_registrations() -> i32;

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
    fn od_speech_status() -> i32;
    #[cfg(test)]
    fn od_speech_test_words(results: *const c_char, timed: bool, len: *mut isize) -> *mut u8;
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
        input_context: *mut c_void,
        output_context: *mut c_void,
        info: *mut f64,
        err: *mut *mut u8,
        err_len: *mut isize,
    ) -> i64;
    fn od_audio_stop(id: i64);
}

// Hooks the unit tests drive the bridge's own logic through, with no device
// or keychain behind it.
#[cfg(test)]
unsafe extern "C" {
    fn od_test_audio_gates(
        on_input: Option<AudioInputCallback>,
        on_output: Option<AudioOutputCallback>,
        input_context: *mut c_void,
        output_context: *mut c_void,
    ) -> u32;
    fn od_test_keychain_ui_guard() -> i32;
    fn od_test_capture_start_race() -> i32;
    fn od_test_secure_walk() -> i32;
    fn od_test_out_of_view() -> i32;
    fn od_test_watch() -> i32;
    fn od_test_text_changes(old: *const c_char, new: *const c_char) -> i32;
    fn od_test_app_around(executable: *const c_char) -> i32;
    fn od_test_age(pid: i32) -> i64;
    fn od_test_in_digits(text: *const c_char, n: f64, digits: *const c_char) -> i32;
}

// ------------------------------------------------------------------ system

pub(crate) fn permission_bits() -> u32 {
    // SAFETY: takes no arguments and only calls TCC preflight functions.
    unsafe { od_permissions() }
}

/// What this macOS calls the permission to use other apps.
pub(crate) fn accessibility_name() -> &'static str {
    // SAFETY: takes no arguments and returns a NUL-terminated string that
    // lives as long as the program.
    let name = unsafe { CStr::from_ptr(od_accessibility_name()) };
    name.to_str().unwrap_or("Accessibility")
}

/// Ask for permissions in a window, until they are granted or the user
/// quits (the codes are `od_ask_permissions`'s; -1 off the main thread).
pub(crate) fn ask_permissions(wanted: u32) -> i32 {
    // SAFETY: scalar argument. It checks that it is on the main thread
    // before it touches AppKit.
    unsafe { od_ask_permissions(wanted) }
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

/// Whether any display shows this place.
pub(crate) fn on_a_display(x: f64, y: f64) -> bool {
    // SAFETY: scalar arguments.
    unsafe { od_on_a_display(x, y) }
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

pub(crate) fn ax_menus(pid: i32) -> Option<Vec<u8>> {
    // SAFETY: scalar argument and a valid out-pointer.
    json(|len| unsafe { od_ax_menus(pid, len) })
}

pub(crate) fn ax_read(handle: u64) -> Option<Vec<u8>> {
    // SAFETY: scalar argument and a valid out-pointer.
    json(|len| unsafe { od_ax_read(handle, len) })
}

pub(crate) fn ax_read_box(handle: u64) -> Option<Vec<u8>> {
    // SAFETY: scalar argument and a valid out-pointer.
    json(|len| unsafe { od_ax_read_box(handle, len) })
}

pub(crate) fn ax_focused(pid: i32) -> Option<Vec<u8>> {
    // SAFETY: scalar argument and a valid out-pointer.
    json(|len| unsafe { od_ax_focused(pid, len) })
}

pub(crate) fn ax_default_button(near: u64, pid: i32) -> Option<Vec<u8>> {
    // SAFETY: scalar arguments and a valid out-pointer.
    json(|len| unsafe { od_ax_default_button(near, pid, len) })
}

pub(crate) fn ax_hit_test(x: f64, y: f64) -> Option<Vec<u8>> {
    // SAFETY: scalar arguments and a valid out-pointer.
    json(|len| unsafe { od_ax_hit_test(x, y, len) })
}

pub(crate) fn ax_holders(handle: u64) -> Option<Vec<u8>> {
    // SAFETY: scalar argument and a valid out-pointer.
    json(|len| unsafe { od_ax_holders(handle, len) })
}

/// Element operation codes understood by `od_ax_perform`.
pub(crate) enum AxOp<'a> {
    Press,
    Focus,
    SetValue(&'a str),
    InsertText(&'a str),
    ScrollBy(i32, i32),
    Raise,
    Open,
    ShowMenu,
}

/// 0 on success, 1 for an action that was delivered but not acknowledged,
/// -1 for an unknown handle, -2 for text with a NUL byte, -3 for an element
/// that is covered, -4 for one with another control in its middle, -5 for a
/// value that is no number where one is needed, otherwise an AXError code.
pub(crate) fn ax_perform(handle: u64, op: AxOp<'_>) -> i32 {
    let (code, text, dx, dy) = match op {
        AxOp::Press => (0, None, 0, 0),
        AxOp::Focus => (1, None, 0, 0),
        AxOp::SetValue(t) => (2, Some(t), 0, 0),
        AxOp::InsertText(t) => (3, Some(t), 0, 0),
        AxOp::ScrollBy(dx, dy) => (4, None, dx, dy),
        AxOp::Raise => (5, None, 0, 0),
        AxOp::Open => (6, None, 0, 0),
        AxOp::ShowMenu => (7, None, 0, 0),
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

/// Has the app been told to bring an element into view? Not each one offers it.
pub(crate) fn ax_show(handle: u64) -> bool {
    // SAFETY: Takes a plain number; an unknown one is a no.
    unsafe { od_ax_show(handle) == 1 }
}

/// Whether a text can be put in at the cursor of an element.
pub(crate) fn ax_inserts(handle: u64) -> bool {
    // SAFETY: Takes a plain number; an unknown one is a no.
    unsafe { od_ax_inserts(handle) == 1 }
}

/// Whether an element takes a value, or one of several `lines`. One that does
/// not is typed into.
pub(crate) fn ax_takes_value(handle: u64, lines: bool) -> bool {
    // SAFETY: Takes plain numbers; for an unknown handle it is a yes.
    unsafe { od_ax_takes_value(handle, lines.into()) == 1 }
}

/// What may have come of a text that an empty field took.
pub(crate) fn ax_taken(handle: u64) -> Taken {
    // SAFETY: Takes a plain number; for an unknown handle it is 0.
    match unsafe { od_ax_taken(handle) } {
        1 => Taken::MayBeUnheard,
        2 => Taken::MayBeUndone,
        _ => Taken::Heard,
    }
}

/// Whether a text field in a page shows at once what a key does to it.
pub(crate) fn ax_draws_at_once(handle: u64) -> bool {
    // SAFETY: Takes a plain number; for an unknown handle it is a no.
    unsafe { od_ax_draws_at_once(handle) == 1 }
}

/// How far a slider goes, and where it stands.
pub(crate) fn ax_range(handle: u64) -> Option<SliderRange> {
    let mut out = [f64::NAN; 3];
    // SAFETY: `out` has room for the three numbers that are written.
    let told = unsafe { od_ax_range(handle, out.as_mut_ptr()) == 1 };
    let [from, to, at] = out;
    told.then_some(SliderRange {
        from,
        to,
        at: Some(at).filter(|at| at.is_finite()),
    })
}

pub(crate) fn ax_open_app(name: &str) -> Option<Vec<u8>> {
    let name = c_string(name)?;
    // SAFETY: `name` is NUL-terminated and outlives the call.
    json(|len| unsafe { od_ax_open_app(name.as_ptr(), len) })
}

pub(crate) fn ax_open_url(url: &str) -> Option<Vec<u8>> {
    let url = c_string(url)?;
    // SAFETY: `url` is NUL-terminated and outlives the call.
    json(|len| unsafe { od_ax_open_url(url.as_ptr(), len) })
}

pub(crate) fn ax_apps() -> Option<Vec<u8>> {
    // SAFETY: a valid out-pointer.
    json(|len| unsafe { od_ax_apps(len) })
}

pub(crate) fn ax_installed() -> Option<Vec<u8>> {
    // SAFETY: a valid out-pointer.
    json(|len| unsafe { od_ax_installed(len) })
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

/// Another count of the `Arc<T>` whose raw pointer the bridge holds, for
/// the length of one callback.
///
/// # Safety
///
/// `ctx` must come from `Arc::<T>::into_raw`, and that count must still be
/// held: the bridge calls back only before its stop function returns, and
/// the handle gives the count back only after that.
unsafe fn hold<T>(ctx: *mut c_void) -> Arc<T> {
    let p = ctx.cast_const().cast::<T>();
    // SAFETY: by the contract `p` is a live `Arc<T>`'s pointer: adding a
    // count and taking it as an `Arc` leaves the bridge's count as it was.
    unsafe {
        Arc::increment_strong_count(p);
        Arc::from_raw(p)
    }
}

/// Receives (pid, notification name, element identity) on the AX thread.
pub(crate) type AxHandler = Box<dyn Fn(i32, &str, u64) + Send + Sync>;

extern "C" fn ax_trampoline(ctx: *mut c_void, pid: i32, name: *const c_char, identity: u64) {
    if ctx.is_null() || name.is_null() {
        return;
    }
    // SAFETY: `ctx` is the `Arc<AxHandler>` `ax_watch` gave the bridge,
    // whose count the watch holds until `od_ax_unwatch` has returned; Swift
    // calls back only before that. `name` is NUL-terminated and valid for
    // this call.
    let (handler, name) = unsafe { (hold::<AxHandler>(ctx), CStr::from_ptr(name)) };
    let name = name.to_string_lossy();
    let _ = catch_unwind(AssertUnwindSafe(|| handler(pid, &name, identity)));
    // `handler` is the last count if the call dropped its own watch.
}

/// A running AX observer; stopping it (or dropping it) unregisters it,
/// from any thread, its own callback's included.
pub(crate) struct AxWatch {
    id: u64,
    ctx: *const AxHandler,
}

// SAFETY: the context is an `Arc` of a `Send + Sync` handler; this handle
// only gives its count back, in `drop`.
unsafe impl Send for AxWatch {}

pub(crate) fn ax_watch(pid: i32, handler: AxHandler) -> Option<AxWatch> {
    let ctx = Arc::into_raw(Arc::new(handler));
    // SAFETY: `ctx` is a live `Arc` whose count the watch keeps until after
    // `od_ax_unwatch` (in `AxWatch::drop`).
    let id = unsafe { od_ax_watch(pid, Some(ax_trampoline), ctx.cast_mut().cast()) };
    if id == 0 {
        // SAFETY: the watch was not created, so Swift holds no reference;
        // this is the count `into_raw` gave.
        drop(unsafe { Arc::from_raw(ctx) });
        return None;
    }
    Some(AxWatch { id, ctx })
}

impl Drop for AxWatch {
    fn drop(&mut self) {
        // SAFETY: `id` came from `od_ax_watch`; when this returns the
        // callback cannot start again (one running on this thread, which
        // is dropping its own watch, finishes on its own count).
        unsafe { od_ax_unwatch(self.id) };
        // SAFETY: the count `ax_watch` took with `into_raw`, given back
        // once.
        drop(unsafe { Arc::from_raw(self.ctx) });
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
    // SAFETY: `ctx` is the `Arc<Mutex<TapHandler>>` `tap_start` gave the
    // bridge, whose count the tap holds until `od_input_tap_stop` has
    // returned; Swift calls back only before that.
    let handler = unsafe { hold::<Mutex<TapHandler>>(ctx) };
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
    // `handler` is the last count if the call dropped its own tap.
}

/// A running tap; dropping it removes the tap, from any thread, its own
/// callback's included.
pub(crate) struct Tap {
    id: u64,
    ctx: *const Mutex<TapHandler>,
}

// SAFETY: the context is an `Arc` of a `Mutex` of a `Send` handler; this
// handle only gives its count back, in `drop`.
unsafe impl Send for Tap {}

pub(crate) fn tap_start(pid: i32, handler: TapHandler) -> Option<Tap> {
    let ctx = Arc::into_raw(Arc::new(Mutex::new(handler)));
    // SAFETY: `ctx` is a live `Arc` whose count the tap keeps until after
    // `od_input_tap_stop` (in `Tap::drop`).
    let id = unsafe { od_input_tap_start(pid, Some(tap_trampoline), ctx.cast_mut().cast()) };
    if id == 0 {
        // SAFETY: no tap was created, so Swift holds no reference; this is
        // the count `into_raw` gave.
        drop(unsafe { Arc::from_raw(ctx) });
        return None;
    }
    Some(Tap { id, ctx })
}

impl Drop for Tap {
    fn drop(&mut self) {
        // SAFETY: `id` came from `od_input_tap_start`; afterwards the
        // callback cannot start again (one running on this thread, which
        // is dropping its own tap, finishes on its own count).
        unsafe { od_input_tap_stop(self.id) };
        // SAFETY: the count `tap_start` took with `into_raw`, given back
        // once.
        drop(unsafe { Arc::from_raw(self.ctx) });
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
    // SAFETY: `ctx` is the `Arc<Mutex<FrameHandler>>` `capture_start` gave
    // the bridge, whose count the stream holds until `od_capture_stop` has
    // returned; Swift calls back only before that.
    let handler = unsafe { hold::<Mutex<FrameHandler>>(ctx) };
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

/// A running capture stream; dropping it stops the stream, from any
/// thread, its own callback's included.
pub(crate) struct CaptureStream {
    id: i64,
    ctx: *const Mutex<FrameHandler>,
}

// SAFETY: the context is an `Arc` of a `Mutex` of a `Send` handler; this
// handle only gives its count back, in `drop`.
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
    let ctx = Arc::into_raw(Arc::new(Mutex::new(handler)));
    let mut info = [0f64; 4];
    let mut err: *mut u8 = std::ptr::null_mut();
    let mut err_len: isize = 0;
    // SAFETY: `ctx` is a live `Arc` whose count the stream keeps until after
    // `od_capture_stop`; `exclude` is NUL-terminated; `info` has room for 4
    // doubles; the error out-pointers are valid for the call.
    let id = unsafe {
        od_capture_start(
            display_id,
            window_id,
            analysis_width,
            max_fps,
            exclude.as_ptr(),
            Some(frame_trampoline),
            ctx.cast_mut().cast(),
            info.as_mut_ptr(),
            &mut err,
            &mut err_len,
        )
    };
    if id == 0 {
        // SAFETY: no stream was created, so Swift holds no reference; this
        // is the count `into_raw` gave.
        drop(unsafe { Arc::from_raw(ctx) });
        return Err(bridge_err(err, err_len));
    }
    Ok((CaptureStream { id, ctx }, info))
}

impl Drop for CaptureStream {
    fn drop(&mut self) {
        // SAFETY: `id` came from `od_capture_start`; once stop returns no
        // callback starts again (one running on this thread, which is
        // stopping its own stream, finishes on its own count).
        unsafe { od_capture_stop(self.id) };
        // SAFETY: the count `capture_start` took with `into_raw`, given back
        // once.
        drop(unsafe { Arc::from_raw(self.ctx) });
    }
}

/// BGRA pixels of a screenshot.
pub(crate) struct Bgra {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    /// The region the pixels show, in global points.
    pub covered: [f64; 4],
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
    let mut covered = [0f64; 4];
    let mut err: *mut u8 = std::ptr::null_mut();
    let mut err_len: isize = 0;
    // SAFETY: `exclude` is NUL-terminated; `geom` has room for 3 values and
    // `covered` for 4; the error out-pointers are valid for the call.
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
            covered.as_mut_ptr(),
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
        covered,
    })
}

/// Clip a global-point region to the display a screenshot of it uses: the
/// one holding `window`'s center for a window's, else the region's.
pub(crate) fn capture_clip_region(r: [f64; 4], window: u32) -> Option<[f64; 4]> {
    let mut r = r;
    // SAFETY: `r` holds the 4 doubles the bridge reads and rewrites.
    unsafe { od_capture_clip_region(r.as_mut_ptr(), window) }.then_some(r)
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

pub(crate) fn overlay_set_answering(yes: bool) {
    // SAFETY: scalar argument.
    unsafe { od_overlay_set_answering(yes) }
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

pub(crate) fn overlay_test_shortcut(down: bool) {
    // SAFETY: scalar argument.
    unsafe { od_overlay_test_shortcut(down) }
}

pub(crate) fn overlay_test_click(which: i32, tagged: bool) -> bool {
    // SAFETY: scalar arguments.
    unsafe { od_overlay_test_click(which, tagged) }
}

pub(crate) fn overlay_canvas_window() -> u32 {
    // SAFETY: no arguments.
    unsafe { od_overlay_canvas_window() }
}

pub(crate) fn overlay_test_screen_change() {
    // SAFETY: no arguments; it only queues a notification on the main
    // thread.
    unsafe { od_overlay_test_screen_change() }
}

pub(crate) fn overlay_test_registrations() -> i32 {
    // SAFETY: no arguments.
    unsafe { od_overlay_test_registrations() }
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

/// 0 not determined, 1 denied, 2 restricted, 3 granted, 4 not needed. Never
/// prompts.
pub(crate) fn speech_status() -> i32 {
    // SAFETY: no arguments; reads the TCC status.
    unsafe { od_speech_status() }
}

/// Test support: what a run of speech results, one per line, adds up to.
/// `timed`: each says when its words were said.
#[cfg(test)]
pub(crate) fn speech_words(results: &str, timed: bool) -> String {
    let results = CString::new(results).expect("no NUL in a test");
    let mut len = 0;
    // SAFETY: a NUL-terminated string that outlives the call, and a length
    // the bridge writes.
    let p = unsafe { od_speech_test_words(results.as_ptr(), timed, &raw mut len) };
    String::from_utf8(take(p, len).expect("a buffer")).expect("UTF-8")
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

/// `errSecUnimplemented`: the bridge cannot turn keychain prompts off on
/// this macOS, so it did not look.
pub(crate) const KEYCHAIN_UNGUARDED: i32 = -4;

/// What a lookup that found nothing returned, by its OSStatus.
pub(crate) fn keychain_status(status: i32) -> KeychainFind {
    const ITEM_NOT_FOUND: i32 = -25300;
    // Each is what a lookup that may not ask gets for an item whose access
    // list does not include us: interaction not allowed (-25308), or
    // required (-25315), authorization failed (-25293), or canceled
    // (-128).
    const NEEDS_APPROVAL: [i32; 4] = [-25308, -25315, -25293, -128];
    match status {
        ITEM_NOT_FOUND => KeychainFind::Missing,
        s if NEEDS_APPROVAL.contains(&s) => KeychainFind::NeedsApproval,
        s => KeychainFind::Failed(s),
    }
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
        _ => keychain_status(status),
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

/// The real-time callbacks of one stream.
pub(crate) struct AudioCallbacks {
    pub input: Option<AudioInput>,
    pub output: Option<AudioOutput>,
}

/// Frames of channel 0 the capture side copies out of interleaved input
/// per call of its sink (more come in further calls).
const DEINTERLEAVE_FRAMES: usize = 4096;

/// The capture side's context. Capture and render run on threads of
/// their own (two IO threads when the devices differ), so each side has a
/// context, and a gate in the bridge, of its own: neither waits on the
/// other.
struct AudioIn {
    sink: AudioInput,
    /// Channel 0 of interleaved input; its capacity is reserved up front,
    /// so the real-time thread never allocates.
    scratch: Vec<f32>,
}

impl AudioIn {
    fn new(sink: AudioInput) -> Self {
        Self {
            sink,
            scratch: Vec::with_capacity(DEINTERLEAVE_FRAMES),
        }
    }

    /// `data` holds frames of `stride` interleaved samples (1: one channel
    /// of a deinterleaved buffer); the sink gets channel 0.
    fn deliver(&mut self, data: &[f32], stride: usize, rate: f64, at_ns: u64) {
        if stride == 1 {
            (self.sink)(data, rate, at_ns);
            return;
        }
        let mut frames = data.chunks_exact(stride).map(|f| f[0]).peekable();
        let mut done = 0usize;
        while frames.peek().is_some() {
            self.scratch.clear();
            self.scratch
                .extend(frames.by_ref().take(DEINTERLEAVE_FRAMES));
            let offset = (done as f64 * 1e9 / rate.max(1.0)) as u64;
            (self.sink)(&self.scratch, rate, at_ns.saturating_add(offset));
            done += self.scratch.len();
        }
    }
}

extern "C" fn audio_input_trampoline(
    ctx: *mut c_void,
    samples: *const f32,
    frames: i32,
    stride: i32,
    rate: f64,
    at_ns: u64,
) {
    let (Ok(n), Ok(stride)) = (usize::try_from(frames), usize::try_from(stride)) else {
        return;
    };
    let Some(len) = n.checked_mul(stride) else {
        return;
    };
    if ctx.is_null() || samples.is_null() || len == 0 {
        return;
    }
    // SAFETY: `ctx` is the capture side's `AudioIn`, leaked by
    // `audio_start` and alive until `od_audio_stop` has returned; the
    // bridge calls it only under that side's gate, so this is the only
    // reference.
    let cb = unsafe { &mut *ctx.cast::<AudioIn>() };
    // SAFETY: the bridge passes `frames` frames of `stride` samples, valid
    // until we return.
    let data = unsafe { std::slice::from_raw_parts(samples, len) };
    let _ = catch_unwind(AssertUnwindSafe(|| cb.deliver(data, stride, rate, at_ns)));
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
    // SAFETY: `ctx` is the render side's `AudioOutput`, leaked by
    // `audio_start` and alive until `od_audio_stop` has returned; the
    // bridge calls it only under that side's gate, so this is the only
    // reference.
    let render = unsafe { &mut *ctx.cast::<AudioOutput>() };
    // SAFETY: the bridge passes a buffer of `frames` samples for us to
    // fill, valid and unaliased until we return.
    let buf = unsafe { std::slice::from_raw_parts_mut(out, n) };
    catch_unwind(AssertUnwindSafe(|| render(buf, at_ns)))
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
    input: *mut AudioIn,
    output: *mut AudioOutput,
}

// SAFETY: each context is only used by its side's audio thread (through
// its trampoline, one call at a time) and by `drop` after the stream
// stopped; both hold only `Send` callbacks.
unsafe impl Send for AudioStreamFfi {}

/// Leak a side's context for the bridge (null if the side is off).
fn leak<T>(side: Option<T>) -> *mut T {
    side.map_or(std::ptr::null_mut(), |v| Box::into_raw(Box::new(v)))
}

/// Reclaim a context `leak` gave.
///
/// # Safety
///
/// `p` is null or came from `leak::<T>`, and nothing else uses it any more.
unsafe fn reclaim<T>(p: *mut T) {
    if !p.is_null() {
        // SAFETY: by the contract, a leaked Box no one else holds.
        drop(unsafe { Box::from_raw(p) });
    }
}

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
    let input = leak(callbacks.input.map(AudioIn::new));
    let output = leak(callbacks.output);
    let mut info = [0f64; 5];
    let mut err: *mut u8 = std::ptr::null_mut();
    let mut err_len: isize = 0;
    // SAFETY: each context is a leaked Box (or null with its callback None)
    // that outlives the stream; `info` has room for the 5 doubles written;
    // the error out-pointers are valid for the call.
    let id = unsafe {
        od_audio_start(
            flags,
            playback_rate,
            io_frames,
            on_input,
            on_output,
            input.cast(),
            output.cast(),
            info.as_mut_ptr(),
            &mut err,
            &mut err_len,
        )
    };
    if id == 0 {
        // SAFETY: no stream was created, so Swift holds no reference to the
        // contexts.
        unsafe {
            reclaim(input);
            reclaim(output);
        }
        return Err(bridge_err(err, err_len));
    }
    let info = AudioStreamInfo {
        input_rate: info[0],
        input_channels: info[1] as u32,
        output_rate: info[2],
        output_latency_ns: info[3] as u64,
        voice_processing: info[4] != 0.0,
    };
    Ok((AudioStreamFfi { id, input, output }, info))
}

impl Drop for AudioStreamFfi {
    fn drop(&mut self) {
        // SAFETY: `id` came from `od_audio_start`; once stop returns no
        // callback is running and none will start.
        unsafe { od_audio_stop(self.id) };
        // SAFETY: both were leaked in `audio_start` and are unreferenced now.
        unsafe {
            reclaim(self.input);
            reclaim(self.output);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    /// Sets its flag when dropped: dropped with a handler, it says when
    /// the handler's state was freed.
    struct Canary(&'static AtomicBool);

    impl Drop for Canary {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    // No watch, tap or stream has these ids, so the bridge's stop function
    // does nothing: the handle's own `drop` is what is tested.
    const NO_WATCH: u64 = u64::MAX;
    const NO_STREAM: i64 = i64::MAX;

    /// A one-shot handler drops its own handle; the flags say whether its
    /// state was freed during the call (never) and after it (always).
    fn check(gone: &AtomicBool, gone_mid_call: &AtomicBool) {
        assert!(
            !gone_mid_call.load(Ordering::SeqCst),
            "the handler was freed while it ran"
        );
        assert!(
            gone.load(Ordering::SeqCst),
            "the handler outlived its handle"
        );
    }

    #[test]
    fn a_tap_its_own_callback_drops_is_freed_only_after_the_call() {
        static GONE: AtomicBool = AtomicBool::new(false);
        static GONE_MID_CALL: AtomicBool = AtomicBool::new(false);
        let slot: Arc<Mutex<Option<Tap>>> = Arc::default();
        let mine = slot.clone();
        let canary = Canary(&GONE);
        let handler: TapHandler = Box::new(move |_| {
            let _alive = &canary;
            let tap = mine.lock().unwrap().take();
            drop(tap);
            GONE_MID_CALL.store(GONE.load(Ordering::SeqCst), Ordering::SeqCst);
        });
        let ctx = Arc::into_raw(Arc::new(Mutex::new(handler)));
        *slot.lock().unwrap() = Some(Tap { id: NO_WATCH, ctx });
        // As the bridge calls it.
        tap_trampoline(ctx.cast_mut().cast(), 0, 53, false, 0.0, 0.0, 1, false);
        check(&GONE, &GONE_MID_CALL);
    }

    #[test]
    fn an_ax_watch_its_own_callback_drops_is_freed_only_after_the_call() {
        static GONE: AtomicBool = AtomicBool::new(false);
        static GONE_MID_CALL: AtomicBool = AtomicBool::new(false);
        let slot: Arc<Mutex<Option<AxWatch>>> = Arc::default();
        let mine = slot.clone();
        let canary = Canary(&GONE);
        let handler: AxHandler = Box::new(move |_, _, _| {
            let _alive = &canary;
            let watch = mine.lock().unwrap().take();
            drop(watch);
            GONE_MID_CALL.store(GONE.load(Ordering::SeqCst), Ordering::SeqCst);
        });
        let ctx = Arc::into_raw(Arc::new(handler));
        *slot.lock().unwrap() = Some(AxWatch { id: NO_WATCH, ctx });
        ax_trampoline(ctx.cast_mut().cast(), 1, c"AXValueChanged".as_ptr(), 7);
        check(&GONE, &GONE_MID_CALL);
    }

    #[test]
    fn a_capture_stream_its_own_callback_drops_is_freed_only_after_the_call() {
        static GONE: AtomicBool = AtomicBool::new(false);
        static GONE_MID_CALL: AtomicBool = AtomicBool::new(false);
        let slot: Arc<Mutex<Option<CaptureStream>>> = Arc::default();
        let mine = slot.clone();
        let canary = Canary(&GONE);
        let handler: FrameHandler = Box::new(move |_| {
            let _alive = &canary;
            let stream = mine.lock().unwrap().take();
            drop(stream);
            GONE_MID_CALL.store(GONE.load(Ordering::SeqCst), Ordering::SeqCst);
        });
        let ctx = Arc::into_raw(Arc::new(Mutex::new(handler)));
        *slot.lock().unwrap() = Some(CaptureStream { id: NO_STREAM, ctx });
        // An "unchanged" frame: no pixels.
        frame_trampoline(
            ctx.cast_mut().cast(),
            std::ptr::null(),
            0,
            0,
            0,
            std::ptr::null(),
            0,
            1,
            1,
        );
        check(&GONE, &GONE_MID_CALL);
    }

    #[test]
    fn a_keychain_item_that_may_not_be_read_without_asking_needs_approval() {
        let approval = |s| matches!(keychain_status(s), KeychainFind::NeedsApproval);
        // errSecInteractionRequired, as a file-based keychain answers with
        // interaction off, included.
        for s in [-25308, -25315, -25293, -128] {
            assert!(approval(s), "{s}");
        }
        assert!(matches!(keychain_status(-25300), KeychainFind::Missing));
        assert!(matches!(
            keychain_status(KEYCHAIN_UNGUARDED),
            KeychainFind::Failed(KEYCHAIN_UNGUARDED)
        ));
        assert!(matches!(
            keychain_status(-25307),
            KeychainFind::Failed(-25307)
        ));
    }

    /// No keychain is touched: the hook stands in for the lookup itself.
    #[test]
    fn a_keychain_lookup_runs_with_prompts_off_and_puts_the_switch_back() {
        // SAFETY: no arguments; the hook restores what it changes.
        let bits = unsafe { od_test_keychain_ui_guard() };
        assert_ne!(bits, -1, "this macOS has no keychain interaction switch");
        assert_eq!(bits & 1, 1, "a lookup ran with keychain prompts allowed");
        assert_eq!(bits & 2, 2, "the switch was not put back");
        assert_eq!(bits & 4, 4, "a host's own setting was overwritten");
        assert_eq!(bits & 8, 8, "the lookup's answer was lost");
    }

    #[test]
    fn a_capture_stream_that_starts_after_its_caller_gave_up_is_stopped() {
        // SAFETY: no arguments, no state outside the hook.
        let bits = unsafe { od_test_capture_start_race() };
        assert_eq!(bits & 1, 1, "a late start was left running");
        assert_eq!(bits & 8, 8, "a timely start was stopped");
        assert_eq!(bits & 6, 6, "a completion just after the timeout was lost");
    }

    #[test]
    fn the_secure_field_walk_gives_an_app_up_whenever_it_cannot_see_all_of_it() {
        // SAFETY: no arguments; the hook walks trees of its own.
        let bits = unsafe { od_test_secure_walk() };
        let expect = [
            (1, "an app that cannot list its windows was trusted"),
            (2, "an app with no windows was given up on"),
            (4, "a looping tree was not walked once through"),
            (8, "a tree past the cap was trusted"),
            (16, "a tree of exactly the cap was given up on"),
            (32, "a secure field with no frame was passed over"),
            (64, "an element that could not be read was passed over"),
            (128, "a vanished element gave the app up"),
            (256, "the fields reported were not those in the region"),
            (
                512,
                "one in a part of a page that is out of view was missed",
            ),
            (
                1024,
                "it was missed in a page that does not tell of its fields",
            ),
        ];
        for (bit, what) in expect {
            assert_eq!(bits & bit, bit, "{what} ({bits:#b})");
        }
    }

    #[test]
    fn what_shows_in_a_part_of_a_page_that_does_not_is_found() {
        // SAFETY: no arguments; the hook looks through pages of its own.
        let bits = unsafe { od_test_out_of_view() };
        let expect = [
            (1, "what shows in a part out of view was not found"),
            (2, "what is further down in there was not found"),
            (4, "it looked in the long text before the page's end"),
            (8, "it went on looking"),
            (16, "what was found late was not put where it belongs"),
            (32, "a line at the edge was taken for what shows"),
        ];
        for (bit, what) in expect {
            assert_eq!(bits & bit, bit, "{what} ({bits:#b})");
        }
    }

    #[test]
    fn an_app_is_heard_only_once_macos_has_noted_all_that_it_is_to_tell() {
        // SAFETY: no arguments; the hook watches this process and asks no app.
        let bits = unsafe { od_test_watch() };
        let expect = [
            (1, "it was heard before the main queue had got to it"),
            (2, "it was not heard where nothing serves the main queue"),
            (4, "it was still heard after the watch was stopped"),
            (8, "a watch was let in after it was stopped"),
        ];
        for (bit, what) in expect {
            assert_eq!(bits & bit, bit, "{what} ({bits:#b})");
        }
    }

    #[test]
    fn of_a_text_only_what_differs_is_replaced() {
        let replaced = |old: &str, new: &str| {
            let (old, new) = (CString::new(old).unwrap(), CString::new(new).unwrap());
            // SAFETY: both strings end with a NUL and outlive the call, which
            // only reads them.
            unsafe { od_test_text_changes(old.as_ptr(), new.as_ptr()) }
        };
        for (old, new, units) in [
            ("hat\nsocks\nmap", "hat\nsandals\nmap", 3),
            ("hat\nsocks\nmap", "hat\nmap", 6),
            ("hat\nmap", "hat\nsocks\nmap", 0),
            ("hat", "hat\nmap\n", 0),
            ("same", "same", 0),
            ("", "new", 0),
            ("all of it", "", 9),
            // Two places far apart: not what is between them.
            (
                "Ana came.\nWe ate.\nAna left.",
                "Maria came.\nWe ate.\nMaria left.",
                4,
            ),
            ("a a a", "a a", 2),
            // One character for a reader, though several here.
            ("ok 👩‍👩‍👧 ok", "ok 👩‍👩‍👦 ok", 8),
            ("cafe\u{301}", "cafe\u{300}", 2),
            ("🇳🇴🇸🇪", "🇳🇴🇩🇰", 4),
            ("Straße 1", "Straße 12", 0),
            // Nor where there are more lines or fewer than before.
            ("socks.\none hat.\n", "sandals.\none hat.", 4),
            (
                "Ana came.\nWe ate.\nAna left.",
                "Maria came.\nIt was hot.\nWe ate.\nMaria left.",
                10,
            ),
            ("a\nb\nc\nd\ne", "b\nc\nx\nd", 4),
            ("a\nb", "x\ny\na\nb\nz", 0),
            ("\n\n\n", "\n", 2),
            ("a\n", "", 2),
        ] {
            assert_eq!(replaced(old, new), units, "{old:?} -> {new:?}");
        }
        // In a long text, and in one so long that it is not compared so.
        let lines = |of: std::ops::Range<u32>| {
            of.map(|n| format!("line {n}"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let old = lines(0..900);
        assert_eq!(replaced(&old, &format!("top\n{old}\nend")), 0);
        let other = lines(2_000..2_900).replace("line", "row");
        assert!(replaced(&old, &other) > 0);
        assert!(replaced(&old, &format!("{other}\n{other}")) > 0);
    }

    #[test]
    fn an_app_is_known_that_runs_from_a_copy_of_itself() {
        let app = |executable: &'static str| {
            let path = CString::new(executable).unwrap();
            // SAFETY: the string ends with a NUL and outlives the call, which
            // only reads it.
            let long = unsafe { od_test_app_around(path.as_ptr()) };
            usize::try_from(long).ok().map(|n| &executable[..n])
        };
        for (executable, its) in [
            (
                "/Applications/Notes.app/Contents/MacOS/Notes",
                Some("/Applications/Notes.app"),
            ),
            // As the system tells it of Chrome.
            (
                "/private/var/folders/2b/x/X/com.google.Chrome.code_sign_clone/code_sign_clone.g/\
                 Google Chrome.app.bundle/Contents/MacOS/Google Chrome",
                Some(
                    "/private/var/folders/2b/x/X/com.google.Chrome.code_sign_clone/\
                     code_sign_clone.g/Google Chrome.app.bundle",
                ),
            ),
            (
                "/Applications/A.app/Contents/Frameworks/A Helper (Renderer).app/Contents/MacOS/A",
                Some("/Applications/A.app/Contents/Frameworks/A Helper (Renderer).app"),
            ),
            ("/Library/QuickLook/Some.bundle/Contents/MacOS/some", None),
            ("/usr/bin/vim", None),
        ] {
            assert_eq!(app(executable), its, "{executable}");
        }
    }

    /// Chromium takes no number, only what a person would type for it.
    #[test]
    fn a_number_is_written_in_digits() {
        for (text, n, digits) in [
            (" 12 ", 12.0, "12"),
            ("3.50", 3.5, "3.50"),
            ("-7", -7.0, "-7"),
            ("50%", 0.5, "0.5"),
            ("50%", 50.0, "50"),
            ("on", 1.0, "1"),
            ("1e3", 1000.0, "1000"),
        ] {
            let (from, to) = (CString::new(text).unwrap(), CString::new(digits).unwrap());
            // SAFETY: both strings end with a NUL and outlive the call, which
            // only reads them.
            let same = unsafe { od_test_in_digits(from.as_ptr(), n, to.as_ptr()) };
            assert_eq!(same, 1, "{text}");
        }
    }

    /// An app that answers nothing is only starting if that was a moment ago.
    #[test]
    fn it_is_known_how_long_ago_a_program_was_started() {
        // SAFETY: takes a number and only reads what the system says of it.
        let age = |pid: u32| u64::try_from(unsafe { od_test_age(pid as i32) }).ok();
        let began = std::time::Instant::now();
        let mut cat = std::process::Command::new("/bin/cat")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let young = age(cat.id()).expect("it runs");
        assert!(u128::from(young) <= began.elapsed().as_millis() + 1_000);
        assert!(age(std::process::id()) >= Some(young));
        // It ends with what it reads.
        drop(cat.stdin.take());
        cat.wait().unwrap();
        assert_eq!(age(cat.id()), None);
    }

    type Delivered = Arc<Mutex<Vec<(Vec<f32>, f64, u64)>>>;

    fn recording_input() -> (AudioIn, Delivered) {
        let got = Delivered::default();
        let sink = got.clone();
        let input = AudioIn::new(Box::new(move |s: &[f32], rate, at| {
            sink.lock().unwrap().push((s.to_vec(), rate, at));
        }));
        (input, got)
    }

    #[test]
    fn capture_and_render_never_wait_on_each_other_or_on_stop() {
        let (input, got) = recording_input();
        let rendered: Arc<Mutex<Vec<u64>>> = Arc::default();
        let seen = rendered.clone();
        let output: AudioOutput = Box::new(move |buf: &mut [f32], at| {
            buf.fill(0.5);
            seen.lock().unwrap().push(at);
            buf.len()
        });
        let (i, o) = (leak(Some(input)), leak(Some(output)));
        // SAFETY: the contexts match the trampolines, and live until
        // `reclaim` below; the hook drops its callbacks before it returns.
        let bits = unsafe {
            od_test_audio_gates(
                Some(audio_input_trampoline),
                Some(audio_output_trampoline),
                i.cast(),
                o.cast(),
            )
        };
        // SAFETY: leaked above; the hook holds them no more.
        unsafe {
            reclaim(i);
            reclaim(o);
        }
        assert_eq!(bits & 1, 1, "render had to wait for the capture side");
        assert_eq!(bits & 2, 2, "capture waited for a gate held by stop");
        assert_eq!(bits & 8, 8, "render reached Rust after stop");
        // Capture reached Rust once: with its gate free, before the stop,
        // channel 0 of the interleaved frames.
        assert_eq!(
            *got.lock().unwrap(),
            vec![(vec![1.0, 2.0, 3.0, 4.0], 48_000.0, 3)]
        );
        assert_eq!(*rendered.lock().unwrap(), vec![1]);
    }

    #[test]
    fn interleaved_capture_hands_on_channel_0_in_bounded_chunks() {
        let (mut input, got) = recording_input();
        let frames = DEINTERLEAVE_FRAMES + 904;
        let data: Vec<f32> = (0..frames).flat_map(|f| [f as f32, -1.0, -2.0]).collect();
        input.deliver(&data, 3, 48_000.0, 1_000);
        let got = got.lock().unwrap();
        assert_eq!(got.len(), 2);
        let all: Vec<f32> = got.iter().flat_map(|(s, _, _)| s.clone()).collect();
        assert_eq!(all, (0..frames).map(|f| f as f32).collect::<Vec<_>>());
        assert_eq!(got[0].2, 1_000);
        // The second chunk starts DEINTERLEAVE_FRAMES frames later.
        assert_eq!(got[1].2, 1_000 + 85_333_333);
        // The scratch buffer never grew: the real-time thread did not
        // allocate.
        assert_eq!(input.scratch.capacity(), DEINTERLEAVE_FRAMES);
        drop(got);
        // One channel of a deinterleaved buffer passes straight through.
        let (mut mono, got) = recording_input();
        mono.deliver(&[0.25, 0.5], 1, 16_000.0, 7);
        assert_eq!(*got.lock().unwrap(), vec![(vec![0.25, 0.5], 16_000.0, 7)]);
    }
}

//! Synthetic input (`SendInput`, every event tagged with
//! [`SYNTHETIC_TAG`]) and the low-level hooks that watch the user's own
//! keyboard and mouse.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use deskmage_core::action::MouseButton;
use deskmage_core::geometry::Point;
use deskmage_core::keys::{Key, KeyCombo, Modifiers, NamedKey};
use deskmage_core::platform::{
    KeyDest, MouseEvent, MouseEventKind, PlatformError, PlatformFuture, PlatformInput,
    PlatformResult, RawEventHandler, StreamHandle,
};
use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayout, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, MOUSE_EVENT_FLAGS,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, MapVirtualKeyW,
    SendInput, VIRTUAL_KEY, VkKeyScanExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GUITHREADINFO, GetCursorPos, GetForegroundWindow,
    GetGUIThreadInfo, GetMessageW, GetSystemMetrics, GetWindowThreadProcessId, HC_ACTION,
    KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE, PeekMessageW, PostThreadMessageW,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_QUIT,
};
use windows::core::PCWSTR;

use crate::hook::{KeyWatch, SYNTHETIC_TAG, mouse_event};
use crate::keys::{
    COMES_WITHIN, Late, TextUnit, Turns, comes_late, is_extended, key_event_allowed, key_vk,
    keys_allowed, notch_goes, pointer_allowed, text_units, vertical_wheel_units, wheel_units,
};
use crate::screen::VirtualDesktop;

/// Synthetic keyboard and mouse input through `SendInput`.
///
/// Apps running as administrator do not receive it unless deskmage does
/// too (Windows' user interface privilege isolation); `SendInput` does
/// not say when that happens.
#[derive(Clone, Debug, Default)]
pub struct WinInput {
    scope: Option<i32>,
    late: Arc<Mutex<Late>>,
}

impl WinInput {
    pub fn new() -> Self {
        super::system::dpi_aware();
        WinInput::default()
    }

    /// Input for one process only: keys go out only while it owns the
    /// foreground window, and the pointer is never moved.
    pub fn scoped_to(pid: i32) -> Self {
        super::system::dpi_aware();
        WinInput {
            scope: Some(pid),
            ..Default::default()
        }
    }

    /// `key` (`None`: a letter) is about to go down. A box that comes to its
    /// keys late gets its time for each.
    fn in_time(&self, key: Option<Key>) -> PlatformResult<()> {
        if !types_late() {
            return Ok(());
        }
        let mut late = self.late.lock().unwrap_or_else(|e| e.into_inner());
        late.press(key, Instant::now())
    }
}

/// Is the cursor in a text box that comes to its keys late?
fn types_late() -> bool {
    let mut about = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: plain queries. `about` is a valid out pointer that says how
    // large it is; a window or thread that has gone just fails.
    let asked = unsafe {
        let thread = GetWindowThreadProcessId(GetForegroundWindow(), None);
        GetGUIThreadInfo(thread, &mut about)
    };
    asked.is_ok() && comes_late(&super::system::class_name(about.hwndFocus))
}

/// The virtual desktop now (monitors come and go).
pub fn desktop() -> VirtualDesktop {
    // SAFETY: plain queries with valid indices.
    unsafe {
        VirtualDesktop {
            left: GetSystemMetrics(SM_XVIRTUALSCREEN),
            top: GetSystemMetrics(SM_YVIRTUALSCREEN),
            width: GetSystemMetrics(SM_CXVIRTUALSCREEN),
            height: GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    }
}

fn key_input(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: SYNTHETIC_TAG,
            },
        },
    }
}

/// A virtual key going down or up, with its scan code (games and remote
/// desktops read that) and its extended flag.
fn vk_input(vk: u16, down: bool) -> INPUT {
    // SAFETY: a table lookup with no pointers.
    let scan = unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC) } as u16;
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    if is_extended(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    key_input(vk, scan, flags)
}

fn unicode_input(unit: u16, down: bool) -> INPUT {
    let mut flags = KEYEVENTF_UNICODE;
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    key_input(0, unit, flags)
}

fn mouse_input(dx: i32, dy: i32, data: i32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                // Signed wheel amounts travel in a DWORD.
                mouseData: data as u32,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: SYNTHETIC_TAG,
            },
        },
    }
}

/// An empty event of the mouse, which moves and presses nothing: the last
/// input is from this process then.
pub(super) fn touch() {
    let _ = send(&[mouse_input(0, 0, 0, MOUSE_EVENT_FLAGS(0))]);
}

/// Send `inputs` as one uninterruptible sequence.
fn send(inputs: &[INPUT]) -> PlatformResult<()> {
    if inputs.is_empty() {
        return Ok(());
    }
    // SAFETY: `inputs` is a slice of initialised INPUTs, and the size
    // passed is INPUT's own.
    let sent = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
    if sent as usize == inputs.len() {
        Ok(())
    } else {
        Err(PlatformError::Backend(format!(
            "SendInput sent {sent} of {} events: {}",
            inputs.len(),
            windows::core::Error::from_thread()
        )))
    }
}

/// The virtual key of a character in the foreground window's layout (its
/// shift state is the caller's to hold).
fn layout_vk(c: char) -> Option<u16> {
    let mut units = [0u16; 2];
    if c.encode_utf16(&mut units).len() != 1 {
        return None;
    }
    // SAFETY: plain queries; a missing foreground window gives thread 0,
    // whose layout is this thread's.
    let scan = unsafe {
        let thread = GetWindowThreadProcessId(GetForegroundWindow(), None);
        VkKeyScanExW(units[0], GetKeyboardLayout(thread))
    };
    (scan != -1).then_some((scan & 0xff) as u16)
}

fn modifier_inputs(mods: Modifiers, down: bool) -> Vec<INPUT> {
    let list: Vec<_> = if down {
        mods.iter().collect()
    } else {
        mods.iter().rev().collect()
    };
    list.into_iter()
        .filter_map(|m| key_vk(Key::Modifier(m)))
        .map(|vk| vk_input(vk, down))
        .collect()
}

fn button_flags(b: MouseButton, down: bool) -> MOUSE_EVENT_FLAGS {
    match (b, down) {
        (MouseButton::Left, true) => MOUSEEVENTF_LEFTDOWN,
        (MouseButton::Left, false) => MOUSEEVENTF_LEFTUP,
        (MouseButton::Right, true) => MOUSEEVENTF_RIGHTDOWN,
        (MouseButton::Right, false) => MOUSEEVENTF_RIGHTUP,
        (MouseButton::Middle, true) => MOUSEEVENTF_MIDDLEDOWN,
        (MouseButton::Middle, false) => MOUSEEVENTF_MIDDLEUP,
    }
}

const ABSOLUTE: MOUSE_EVENT_FLAGS =
    MOUSE_EVENT_FLAGS(MOUSEEVENTF_MOVE.0 | MOUSEEVENTF_ABSOLUTE.0 | MOUSEEVENTF_VIRTUALDESK.0);

impl PlatformInput for WinInput {
    fn post_key(&self, key: Key, down: bool, dest: KeyDest) -> PlatformResult<()> {
        // Releases are never refused: the kill switch's must all go out.
        key_event_allowed(down, dest, self.scope, super::system::foreground_pid)?;
        let vk = match key {
            Key::Char(c) => key_vk(key).or_else(|| layout_vk(c)),
            _ => key_vk(key),
        }
        .ok_or_else(|| PlatformError::unsupported(format!("{key:?} has no key on Windows")))?;
        if down {
            self.in_time(Some(key))?;
        }
        send(&[vk_input(vk, down)])
    }

    fn post_text(&self, text: &str, dest: KeyDest) -> PlatformResult<()> {
        keys_allowed(dest, self.scope, super::system::foreground_pid)?;
        self.in_time(None)?;
        let mut inputs = Vec::new();
        for unit in text_units(text) {
            match unit {
                TextUnit::Key(vk) => inputs.extend([vk_input(vk, true), vk_input(vk, false)]),
                TextUnit::Unicode(u) => {
                    inputs.extend([unicode_input(u, true), unicode_input(u, false)])
                }
            }
        }
        send(&inputs)
    }

    fn post_mouse(&self, ev: MouseEvent) -> PlatformResult<()> {
        pointer_allowed(self.scope)?;
        let (x, y) = desktop().normalize(ev.at);
        let mut inputs = Vec::new();
        match ev.kind {
            // A drag is a move with the button held (Windows tracks it).
            MouseEventKind::Move | MouseEventKind::Drag(_) => {
                inputs.push(mouse_input(x, y, 0, ABSOLUTE));
            }
            MouseEventKind::Down(b) => {
                inputs.extend(modifier_inputs(ev.modifiers, true));
                inputs.push(mouse_input(x, y, 0, ABSOLUTE));
                inputs.push(mouse_input(x, y, 0, ABSOLUTE | button_flags(b, true)));
            }
            MouseEventKind::Up(b) => {
                inputs.push(mouse_input(x, y, 0, ABSOLUTE | button_flags(b, false)));
                inputs.extend(modifier_inputs(ev.modifiers, false));
            }
        }
        send(&inputs)
    }

    fn post_scroll(&self, at: Point, dx: i32, dy: i32) -> PlatformResult<()> {
        let lines = super::system::wheel_lines();
        let scale = super::system::scale_at(at);
        self.post_wheel(at, dx, dy, notch_goes(Turns::Other, lines, scale, None))
    }

    fn post_wheel(&self, at: Point, dx: i32, dy: i32, click: f64) -> PlatformResult<()> {
        pointer_allowed(self.scope)?;
        let (x, y) = desktop().normalize(at);
        let mut inputs = vec![mouse_input(x, y, 0, ABSOLUTE)];
        // The wheel turns away from the user (positive) to scroll up.
        if dy != 0 {
            inputs.push(mouse_input(
                0,
                0,
                vertical_wheel_units(dy, click),
                MOUSEEVENTF_WHEEL,
            ));
        }
        if dx != 0 {
            let units = wheel_units(dx, click);
            inputs.push(mouse_input(0, 0, units, MOUSEEVENTF_HWHEEL));
        }
        send(&inputs)
    }

    fn reaches(&self, at: Point) -> PlatformResult<()> {
        match super::system::on_a_monitor(at) {
            true => Ok(()),
            false => Err(PlatformError::off_screen(at)),
        }
    }

    fn cursor_position(&self) -> PlatformResult<Point> {
        let mut p = POINT::default();
        // SAFETY: `p` is a valid out pointer for the call.
        unsafe { GetCursorPos(&mut p) }.map_err(super::com::err("GetCursorPos"))?;
        Ok(Point::new(f64::from(p.x), f64::from(p.y)))
    }

    fn caught_up(&self) -> PlatformFuture<'_, ()> {
        let by = self.late.lock().unwrap_or_else(|e| e.into_inner()).by();
        Box::pin(async move {
            if let Some(by) = by {
                tokio::time::sleep_until(by.into()).await;
            }
            Ok(())
        })
    }

    fn clear_command(&self) -> KeyCombo {
        KeyCombo::named(NamedKey::Escape)
    }

    fn types_exactly(&self) -> bool {
        !types_late()
    }

    fn shortcut_lasts(&self) -> Duration {
        if types_late() {
            COMES_WITHIN
        } else {
            Duration::ZERO
        }
    }

    /// One that is sent in two halves, of which such a box sees the second
    /// twice.
    fn has_no_key_for(&self, text: &str) -> Option<char> {
        let halves = text.chars().find(|c| c.len_utf16() > 1)?;
        types_late().then_some(halves)
    }

    fn watch_physical_input(&self, handler: RawEventHandler) -> PlatformResult<StreamHandle> {
        watch(handler)
    }
}

/// The hook thread's state: hook procedures are plain functions, called
/// on the thread that installed them.
struct HookState {
    handler: RawEventHandler,
    keys: KeyWatch,
}

thread_local! {
    static HOOK: RefCell<Option<HookState>> = const { RefCell::new(None) };
}

/// Hand one event to the handler. Never re-entered: the handler runs to
/// completion before the hook thread reads its next message.
fn deliver(f: impl FnOnce(&mut HookState)) {
    HOOK.with(|h| {
        if let Ok(mut state) = h.try_borrow_mut()
            && let Some(s) = state.as_mut()
        {
            f(s);
        }
    });
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, `lparam` points to this event's
        // KBDLLHOOKSTRUCT, valid for the duration of the call.
        let k = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let at = crate::clock::now_ns();
        deliver(|s| {
            if let Some(ev) = s.keys.event(
                wparam.0 as u32,
                k.vkCode as u16,
                k.flags.0,
                k.dwExtraInfo,
                at,
            ) {
                (s.handler)(&ev);
            }
        });
    }
    // SAFETY: the event goes on to the next hook unchanged: the watch only
    // looks.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, `lparam` points to this event's
        // MSLLHOOKSTRUCT, valid for the duration of the call.
        let m = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        let at = crate::clock::now_ns();
        if let Some(ev) = mouse_event(wparam.0 as u32, m.pt.x, m.pt.y, m.flags, m.dwExtraInfo, at) {
            deliver(|s| (s.handler)(&ev));
        }
    }
    // SAFETY: as in `keyboard_proc`.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// Install the low-level hooks on a thread of their own, which runs their
/// message loop until the handle drops. Windows removes a hook that keeps
/// it waiting, so the handler must not block (the core's never does).
fn watch(handler: RawEventHandler) -> PlatformResult<StreamHandle> {
    let (tx, rx) = mpsc::channel::<Result<u32, String>>();
    let thread = std::thread::Builder::new()
        .name("deskmage-input-hooks".into())
        .spawn(move || {
            HOOK.with(|h| {
                *h.borrow_mut() = Some(HookState {
                    handler,
                    keys: KeyWatch::default(),
                })
            });
            // SAFETY: the procedures are `extern "system"` functions of
            // this module, valid for the process's life; the module handle
            // is this executable's.
            let (kb, ms) = unsafe {
                let module = GetModuleHandleW(PCWSTR::null())
                    .ok()
                    .map(|m| HINSTANCE(m.0));
                (
                    SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), module, 0),
                    SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), module, 0),
                )
            };
            let (kb, ms) = match (kb, ms) {
                (Ok(kb), Ok(ms)) => (kb, ms),
                (kb, ms) => {
                    let why = [kb.as_ref().err(), ms.as_ref().err()]
                        .into_iter()
                        .flatten()
                        .map(|e| e.to_string())
                        .collect::<Vec<_>>()
                        .join("; ");
                    // SAFETY: unhooks only what was installed above.
                    unsafe {
                        if let Ok(h) = kb {
                            let _ = UnhookWindowsHookEx(h);
                        }
                        if let Ok(h) = ms {
                            let _ = UnhookWindowsHookEx(h);
                        }
                    }
                    let _ = tx.send(Err(why));
                    return;
                }
            };
            let mut msg = MSG::default();
            // SAFETY: `msg` is a valid out pointer. Peeking makes the
            // thread's message queue, so a quit posted to it is kept.
            let thread = unsafe {
                let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
                GetCurrentThreadId()
            };
            let _ = tx.send(Ok(thread));
            // SAFETY: this thread's own message loop: GetMessage fills
            // `msg`, which is dispatched while valid; the hooks installed
            // above are removed once it ends.
            unsafe {
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                    DispatchMessageW(&msg);
                }
                let _ = UnhookWindowsHookEx(kb);
                let _ = UnhookWindowsHookEx(ms);
            }
            HOOK.with(|h| *h.borrow_mut() = None);
        })
        .map_err(|e| PlatformError::Backend(format!("input hooks: {e}")))?;
    let id = match rx.recv() {
        Ok(Ok(id)) => id,
        Ok(Err(why)) => {
            let _ = thread.join();
            return Err(PlatformError::Backend(format!(
                "the low-level input hooks: {why}"
            )));
        }
        Err(_) => {
            let _ = thread.join();
            return Err(PlatformError::Backend("the input hook thread ended".into()));
        }
    };
    Ok(StreamHandle::new(move || {
        // SAFETY: posts WM_QUIT to the hook thread's queue (made above).
        let _ = unsafe { PostThreadMessageW(id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        // Dropped from the handler itself, the loop ends after it returns.
        if std::thread::current().id() != thread.thread().id() {
            let _ = thread.join();
        }
    }))
}

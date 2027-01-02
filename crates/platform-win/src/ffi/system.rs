//! Process-wide setup and lookups: DPI awareness, which process owns a
//! window, a process's name, and the doctor's facts.

#![allow(unsafe_code)]

use std::sync::OnceLock;

use deskmage_core::geometry::Point;
use deskmage_core::snapshot::AppContext;
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, HWND, LPARAM, POINT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MonitorFromPoint,
};
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, IsValidSid, TOKEN_ELEVATION,
    TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenElevation, TokenIntegrityLevel,
};
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW,
};
use windows::Win32::System::SystemInformation::{
    GetLocalTime, GetSystemTimeAsFileTime, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetProcessTimes, OpenProcess, OpenProcessToken,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW, SetEvent,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
    SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, GA_ROOT, GetAncestor, GetClassNameW, GetForegroundWindow,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    SPI_GETWHEELSCROLLLINES, SW_RESTORE, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetForegroundWindow,
    ShowWindowAsync, SystemParametersInfoW,
};
use windows::core::{HSTRING, PCWSTR, PWSTR, w};

/// Make this process per-monitor DPI aware (v2), once: every coordinate
/// Windows gives it is then in physical pixels. A process whose manifest
/// already chose keeps that choice.
pub fn dpi_aware() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        // SAFETY: a plain call with a predefined context; failure (already
        // set) is harmless and ignored.
        let _ =
            unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    });
}

fn in_pixels(at: Point) -> POINT {
    POINT {
        x: at.x.round() as i32,
        y: at.y.round() as i32,
    }
}

/// Is `at` on any monitor?
pub fn on_a_monitor(at: Point) -> bool {
    // SAFETY: a plain query; the handle is only compared with none.
    !unsafe { MonitorFromPoint(in_pixels(at), MONITOR_DEFAULTTONULL) }.is_invalid()
}

/// The scale of the monitor that `at` is on, or is nearest to (1.0 at 96 DPI).
pub fn scale_at(at: Point) -> f64 {
    let at = in_pixels(at);
    let (mut x, mut y) = (0u32, 0u32);
    // SAFETY: a monitor's handle and out pointers valid for the call.
    let ok = unsafe {
        let m = MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST);
        GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut x, &mut y).is_ok()
    };
    crate::screen::dpi_scale(if ok { x } else { 96 })
}

/// How many lines the wheel turns for each notch, as a person has chosen in
/// Windows' settings ([`crate::keys::A_SCREEN`]: a whole screen).
pub fn wheel_lines() -> u32 {
    let mut lines = crate::keys::LINES;
    // SAFETY: this query writes one UINT, into `lines`, during the call.
    let asked = unsafe {
        SystemParametersInfoW(
            SPI_GETWHEELSCROLLLINES,
            0,
            Some((&raw mut lines).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    asked.map_or(crate::keys::LINES, |()| lines)
}

/// Today's date where the user is, written out.
pub fn today() -> String {
    // SAFETY: a plain query without arguments.
    let t = unsafe { GetLocalTime() };
    crate::clock::written_out(t.wYear, t.wMonth, t.wDay, t.wDayOfWeek)
}

/// How much memory this computer has, in bytes, if Windows says.
pub fn memory() -> Option<u64> {
    let mut m = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `m` is a valid out pointer for the call, and says its own size,
    // as the call asks for.
    unsafe { GlobalMemoryStatusEx(&mut m) }.ok()?;
    (m.ullTotalPhys != 0).then_some(m.ullTotalPhys)
}

/// The process that owns a window (its top-level window's).
pub fn window_pid(hwnd: HWND) -> Option<i32> {
    if hwnd.is_invalid() {
        return None;
    }
    let mut pid = 0u32;
    // SAFETY: plain queries on a window handle (a stale handle just
    // fails); `pid` is a valid out pointer.
    unsafe {
        let root = GetAncestor(hwnd, GA_ROOT);
        let top = if root.is_invalid() { hwnd } else { root };
        GetWindowThreadProcessId(top, Some(&mut pid));
    }
    (pid != 0).then_some(pid as i32)
}

/// How many frames are looked at for the app in them.
const MAX_FRAMES: usize = 64;

/// The app that a frame shows. Windows' own calculator and settings, and
/// other apps made for its Store, have no window of their own on the desktop:
/// each is inside one of a process that has all of these. None: this is no
/// such frame, or it is still empty.
fn inside(frame: HWND) -> Option<i32> {
    if frame.is_invalid() || class_name(frame) != "ApplicationFrameWindow" {
        return None;
    }
    let mut pid = 0u32;
    // SAFETY: plain queries on window handles (a stale one just fails); `pid`
    // is a valid out pointer.
    unsafe {
        let shown =
            FindWindowExW(Some(frame), None, w!("Windows.UI.Core.CoreWindow"), None).ok()?;
        GetWindowThreadProcessId(shown, Some(&mut pid));
    }
    (pid != 0).then_some(pid as i32)
}

/// The process of the app that a window is of, or that it shows.
pub fn app_of(window: HWND) -> Option<i32> {
    inside(window).or_else(|| window_pid(window))
}

/// Of an app in a frame, or of the frames' own process: that one, which gets
/// the keys, and the app. Where the latter is not said, it is the one in front.
pub fn framed(pid: i32) -> Option<(i32, i32)> {
    // SAFETY: a plain query.
    let front = unsafe { GetForegroundWindow() };
    if let (Some(host), Some(app)) = (window_pid(front), inside(front))
        && (pid == host || pid == app)
    {
        return Some((host, app));
    }
    let mut last = None;
    for _ in 0..MAX_FRAMES {
        // SAFETY: a plain query; a window that is gone by now ends the search.
        let next = unsafe { FindWindowExW(None, last, w!("ApplicationFrameWindow"), None) };
        let frame = next.ok()?;
        if inside(frame) == Some(pid) {
            return Some((window_pid(frame)?, pid));
        }
        last = Some(frame);
    }
    None
}

/// The Application User Model ID of an app from the Store.
pub fn app_id(pid: i32) -> Option<String> {
    let mut id = [0u16; 512];
    let mut len = id.len() as u32;
    // SAFETY: the handle is opened for a limited query and closed on every
    // path; the buffer's length is passed in and updated with the length
    // written, its NUL included.
    let told = unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid as u32).ok()?;
        let told = GetApplicationUserModelId(h, &mut len, Some(PWSTR(id.as_mut_ptr())));
        let _ = CloseHandle(h);
        told
    };
    let long = (len as usize).saturating_sub(1).min(id.len());
    told.is_ok().then(|| String::from_utf16_lossy(&id[..long]))
}

/// A window's class.
pub fn class_name(hwnd: HWND) -> String {
    let mut class = [0u16; 64];
    // SAFETY: a query on a window handle (a stale one just fails), into a
    // buffer whose length it knows.
    let n = unsafe { GetClassNameW(hwnd, &mut class) };
    String::from_utf16_lossy(&class[..n.max(0) as usize])
}

/// The process that owns the foreground window.
pub fn foreground_pid() -> Option<i32> {
    // SAFETY: a plain query.
    window_pid(unsafe { GetForegroundWindow() })
}

/// The foreground window's title.
pub fn foreground_title() -> Option<String> {
    // SAFETY: a plain query.
    title(unsafe { GetForegroundWindow() })
}

/// A window's title.
pub fn title(hwnd: HWND) -> Option<String> {
    // SAFETY: plain queries; the buffer is as long as the length asked.
    unsafe {
        let n = GetWindowTextLengthW(hwnd);
        if n <= 0 {
            return None;
        }
        let mut buf = vec![0u16; n as usize + 1];
        let got = GetWindowTextW(hwnd, &mut buf);
        Some(String::from_utf16_lossy(&buf[..got.max(0) as usize]))
    }
}

/// The topmost window on the desktop that `is` true of.
pub fn window_where<F: Fn(HWND) -> bool>(is: F) -> Option<HWND> {
    struct Search<F> {
        is: F,
        found: Option<HWND>,
    }
    unsafe extern "system" fn visit<F: Fn(HWND) -> bool>(
        hwnd: HWND,
        lparam: LPARAM,
    ) -> windows_core::BOOL {
        // SAFETY: `lparam` is the address of the `Search` that `window_where`
        // keeps alive for the enumeration.
        let search = unsafe { &mut *(lparam.0 as *mut Search<F>) };
        // SAFETY: a plain query on a window being enumerated.
        let visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
        if visible && (search.is)(hwnd) {
            search.found = Some(hwnd);
        }
        search.found.is_none().into()
    }
    let mut search = Search { is, found: None };
    // SAFETY: `search` outlives the synchronous enumeration that receives
    // its address, and `visit` takes it for what it is.
    let _ = unsafe {
        EnumWindows(
            Some(visit::<F>),
            LPARAM(&mut search as *mut Search<F> as isize),
        )
    };
    search.found
}

/// The windows that are shown on the desktop, the topmost first.
pub fn windows() -> Vec<HWND> {
    let all = std::cell::RefCell::new(Vec::new());
    window_where(|w| {
        all.borrow_mut().push(w);
        false
    });
    all.into_inner()
}

/// Does Windows keep a window out of sight that is shown? One on another of
/// the user's desktops is, and one of an app from the Store that sleeps.
pub fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: a query on a window handle (a stale one just fails), into a
    // DWORD whose size it is told.
    let told = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        )
    };
    told.is_ok() && cloaked != 0
}

/// The time now, and when a process began: both in units of 100 ns.
pub fn now() -> u64 {
    // SAFETY: a plain query without arguments.
    units(unsafe { GetSystemTimeAsFileTime() })
}

pub fn began(pid: i32) -> Option<u64> {
    let mut times = [FILETIME::default(); 4];
    let [created, ended, kernel, user] = &mut times;
    // SAFETY: the handle is opened for a limited query and closed on every
    // path; the four times are valid out pointers.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid as u32).ok()?;
        let told = GetProcessTimes(h, created, ended, kernel, user);
        let _ = CloseHandle(h);
        told.ok()?;
    }
    Some(units(times[0]))
}

fn units(t: FILETIME) -> u64 {
    u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime)
}

/// Bring a window to the front. Windows allows that only to a program that is
/// being worked with, or that the last input is from: if it has to, this sends
/// an empty one before, as Microsoft's own PowerToys do. An app that does not
/// respond is not waited for.
pub fn bring_to_front(window: HWND) -> bool {
    // SAFETY: window calls on a handle that the system gave (a stale one
    // fails harmlessly).
    unsafe {
        let root = GetAncestor(window, GA_ROOT);
        let top = if root.is_invalid() { window } else { root };
        if IsIconic(top).as_bool() {
            let _ = ShowWindowAsync(top, SW_RESTORE);
        }
        let _ = SetForegroundWindow(top);
        if GetForegroundWindow() == top {
            return true;
        }
        super::input::touch();
        let _ = SetForegroundWindow(top);
        GetForegroundWindow() == top
    }
}

/// A process's executable file name ("notepad.exe").
pub fn process_exe(pid: i32) -> Option<String> {
    // SAFETY: the handle is opened for a limited query and closed on every
    // path.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid as u32).ok()?;
        let exe = exe_of(h);
        let _ = CloseHandle(h);
        exe
    }
}

/// The same of a process that the caller has a handle of.
pub fn exe_of(process: HANDLE) -> Option<String> {
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: a query on a handle of the caller's (a stale one just fails);
    // the buffer's length is passed in and updated with the length written.
    unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    }
    .ok()?;
    let path = String::from_utf16_lossy(&buf[..len as usize]);
    path.rsplit(['\\', '/']).next().map(str::to_string)
}

/// A process's mandatory integrity level: its token label's last RID
/// (0x2000 medium, 0x3000 high, 0x4000 system). `None` when it cannot be
/// read.
pub fn integrity_level(pid: i32) -> Option<u32> {
    let pid = u32::try_from(pid).ok().filter(|p| *p != 0)?;
    // SAFETY: a limited-query handle (enough for its token), closed on
    // every path.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let level = token_integrity(h);
        let _ = CloseHandle(h);
        level
    }
}

/// This process's integrity level.
pub fn own_integrity_level() -> Option<u32> {
    // SAFETY: this process's pseudo-handle, which needs no closing.
    token_integrity(unsafe { GetCurrentProcess() })
}

fn token_integrity(process: HANDLE) -> Option<u32> {
    // SAFETY: the token is closed on every path; its label is read into an
    // 8-byte-aligned buffer of the size asked for, used only once a whole
    // label is in it; its SID, inside that live buffer, is checked valid
    // before its sub-authority count and then its last sub-authority are read.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
        let mut len = 0u32;
        let _ = GetTokenInformation(token, TokenIntegrityLevel, None, 0, &mut len);
        let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
        let got = GetTokenInformation(
            token,
            TokenIntegrityLevel,
            Some(buf.as_mut_ptr().cast()),
            (buf.len() * 8) as u32,
            &mut len,
        );
        let _ = CloseHandle(token);
        got.ok()?;
        if (len as usize) < size_of::<TOKEN_MANDATORY_LABEL>() {
            return None;
        }
        let label = &*buf.as_ptr().cast::<TOKEN_MANDATORY_LABEL>();
        let sid = label.Label.Sid;
        if sid.is_invalid() || !IsValidSid(sid).as_bool() {
            return None;
        }
        let count = GetSidSubAuthorityCount(sid).as_ref().copied()?;
        let last = u32::from(count.checked_sub(1)?);
        GetSidSubAuthority(sid, last).as_ref().copied()
    }
}

/// An app's context: its executable's name is its identity (what the
/// firewall's app lists name), and the name without `.exe` its name. The
/// process is the one that gets the keys ([`framed`]).
pub fn app_context(pid: i32, window_title: Option<String>) -> AppContext {
    let (pid, app) = framed(pid).unwrap_or((pid, pid));
    let exe = process_exe(app);
    let name = exe
        .as_deref()
        .map(|e| {
            e.strip_suffix(".exe")
                .or(e.strip_suffix(".EXE"))
                .unwrap_or(e)
                .to_string()
        })
        .unwrap_or_else(|| format!("pid {pid}"));
    AppContext {
        bundle_id: exe.map(|e| e.to_lowercase()),
        name,
        pid: Some(pid),
        window_title,
        url: None,
    }
}

/// Is this process elevated (run as administrator)?
pub fn elevated() -> bool {
    // SAFETY: the token is opened for query and closed; the out buffer is
    // a TOKEN_ELEVATION of the size passed.
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut e = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut e as *mut _ as *mut core::ffi::c_void),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        );
        let _ = CloseHandle(token);
        ok.is_ok() && e.TokenIsElevated != 0
    }
}

/// A string value from the registry.
pub fn reg_string(root: HKEY, key: &str, value: &str) -> Option<String> {
    let (key, value) = (HSTRING::from(key), HSTRING::from(value));
    let mut buf = vec![0u16; 512];
    let mut len = (buf.len() * 2) as u32;
    // SAFETY: the strings outlive the call; the buffer's byte length is
    // passed in and updated with what was written.
    let r = unsafe {
        RegGetValueW(
            root,
            PCWSTR(key.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
            Some(&mut len),
        )
    };
    if r.is_err() {
        return None;
    }
    let units = (len as usize / 2).min(buf.len());
    Some(
        String::from_utf16_lossy(&buf[..units])
            .trim_end_matches('\0')
            .to_string(),
    )
}

/// A 32-bit value from the registry.
pub fn reg_dword(root: HKEY, key: &str, value: &str) -> Option<u32> {
    let (key, value) = (HSTRING::from(key), HSTRING::from(value));
    let mut v = 0u32;
    let mut len = 4u32;
    // SAFETY: as in `reg_string`, with a 4-byte buffer.
    let r = unsafe {
        RegGetValueW(
            root,
            PCWSTR(key.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut core::ffi::c_void),
            Some(&mut len),
        )
    };
    r.is_ok().then_some(v)
}

/// Windows' version from the registry: major, minor, build.
pub fn version() -> Option<(u32, u32, u32)> {
    const KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    let major = reg_dword(HKEY_LOCAL_MACHINE, KEY, "CurrentMajorVersionNumber")?;
    let minor = reg_dword(HKEY_LOCAL_MACHINE, KEY, "CurrentMinorVersionNumber").unwrap_or(0);
    let build = reg_string(HKEY_LOCAL_MACHINE, KEY, "CurrentBuildNumber")?
        .trim()
        .parse()
        .ok()?;
    Some((major, minor, build))
}

/// The microphone privacy switches (Settings › Privacy & security ›
/// Microphone).
pub fn microphone_access() -> deskmage_core::platform::MicAccess {
    const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone";
    let device = reg_string(
        HKEY_LOCAL_MACHINE,
        &KEY.replacen("Software", "SOFTWARE", 1),
        "Value",
    );
    let user = reg_string(HKEY_CURRENT_USER, KEY, "Value");
    let desktop = reg_string(HKEY_CURRENT_USER, &format!(r"{KEY}\NonPackaged"), "Value");
    crate::doctor::mic_access(device.as_deref(), user.as_deref(), desktop.as_deref())
}

/// A Win32 event, closed when dropped.
pub struct Event(HANDLE);

// SAFETY: an event handle names a kernel object; any thread may wait on,
// set or close it.
unsafe impl Send for Event {}
// SAFETY: as above: setting and waiting are thread-safe kernel calls.
unsafe impl Sync for Event {}

impl Event {
    /// An unnamed event: `manual` stays set once set (a stop every waiter
    /// sees); otherwise each wait takes the signal (a device's, a wake's).
    pub fn new(manual: bool) -> deskmage_core::platform::PlatformResult<Event> {
        // SAFETY: default security, no name.
        unsafe { CreateEventW(None, manual, false, None) }
            .map(Event)
            .map_err(super::com::err("an event"))
    }

    pub fn set(&self) {
        // SAFETY: the handle is open until drop.
        let _ = unsafe { SetEvent(self.0) };
    }

    /// The handle, to wait on; open while `self` lives.
    pub fn handle(&self) -> HANDLE {
        self.0
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: closes the handle this owns, once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

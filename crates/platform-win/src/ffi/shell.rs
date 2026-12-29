//! Opening apps and web pages through the shell ([`crate::apps`] says
//! which names and URLs).

#![allow(unsafe_code)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use deskmage_core::platform::{PlatformError, PlatformResult};
use deskmage_core::snapshot::AppContext;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Threading::{
    GetCurrentThreadId, GetProcessId, WaitForInputIdle, WaitForSingleObject,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, KF_FLAG_DEFAULT,
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    SHGetKnownFolderItem, SIGDN, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EVENT_SYSTEM_FOREGROUND, GetForegroundWindow, GetMessageW, KillTimer, MSG,
    PostThreadMessageW, SW_SHOWNORMAL, SetTimer, WINEVENT_OUTOFCONTEXT, WM_APP,
};
use windows::core::{HSTRING, PCWSTR, w};

use super::com::Com;
use super::system;
use crate::{apps, uia};

/// How long a launched app has to become ready for input, ms.
const SETTLE_MS: u32 = 10_000;

/// How long an app that was running already has to bring a window to the
/// front, ms. It takes a fraction of a second, or it was in front before.
const FRONT_MS: u32 = 3_000;

/// How often the window in front is looked at, ms, while nothing says that it
/// is another one: an app from the Store is not in its frame at once.
const LOOK_MS: u32 = 100;

/// How many of the shell's apps are asked for their names.
const MAX_APPS: usize = 5_000;

/// Open an app by name: as the Start menu does, or what Windows finds by
/// that name.
pub async fn open_app(name: String) -> PlatformResult<AppContext> {
    on_shell_thread(move || launch_app(&name)).await
}

/// The names of the apps in the Start menu.
pub async fn installed() -> PlatformResult<Vec<String>> {
    on_shell_thread(|| Ok(apps::names(&[start_menu(), store_apps()].concat()))).await
}

/// Every shortcut in the Start menu, by name.
fn start_menu() -> Vec<(String, PathBuf)> {
    apps::shortcuts(&apps::start_menu_dirs(
        std::env::var_os("APPDATA").map(Into::into),
        std::env::var_os("ProgramData").map(Into::into),
    ))
}

/// The apps from the Store, by name; none if the shell does not tell them.
fn store_apps() -> Vec<(String, PathBuf)> {
    let text = |item: &IShellItem, kind: SIGDN| -> Option<String> {
        // SAFETY: a call on a live object; its answer is a text with a NUL at
        // its end that this caller frees, once, after it was copied.
        unsafe {
            let told = item.GetDisplayName(kind).ok()?;
            let text = told.to_string().ok();
            CoTaskMemFree(Some(told.0 as *const core::ffi::c_void));
            text
        }
    };
    let mut out = Vec::new();
    // SAFETY: calls on live objects of this thread, which is an apartment as
    // the shell wants; `next` has room for the one item asked for.
    unsafe {
        let folder: Result<IShellItem, _> =
            SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None);
        let Ok(items) =
            folder.and_then(|f| f.BindToHandler::<_, IEnumShellItems>(None, &BHID_EnumItems))
        else {
            return out;
        };
        for _ in 0..MAX_APPS {
            let mut next = [None];
            let told = items.Next(&mut next, None);
            let (Ok(()), [Some(item)]) = (told, &next) else {
                break;
            };
            let name = text(item, SIGDN_NORMALDISPLAY);
            let id = text(item, SIGDN_PARENTRELATIVEPARSING);
            out.extend(name.zip(id).and_then(|(n, id)| apps::store_app(&n, &id)));
        }
    }
    out
}

/// What the shell opens for the app that `name` means. The apps from the Store
/// are only asked for where no shortcut has just that name.
fn target_of(name: &str) -> String {
    let path = |p: &Path| p.to_string_lossy().into_owned();
    let mut all = start_menu();
    if let Some(link) = apps::named(name, &all) {
        return path(link);
    }
    let store = store_apps();
    if let Some(app) = apps::named(name, &store) {
        // Notepad is from the Store too. Started by its old name, Windows
        // says which process it is.
        return match is_a_system_program(name) {
            true => name.trim().into(),
            false => path(app),
        };
    }
    all.extend(store);
    apps::best_shortcut(name, &all).map_or_else(|| name.into(), path)
}

/// Is there a program of this name in Windows' own folder?
fn is_a_system_program(name: &str) -> bool {
    let folder = std::env::var_os("SystemRoot").map(|r| Path::new(&r).join("System32"));
    folder.is_some_and(|f| f.join(format!("{}.exe", name.trim())).is_file())
}

/// Open a web page in the default browser.
pub async fn open_url(url: String) -> PlatformResult<()> {
    on_shell_thread(move || {
        if !apps::url_ok(&url) {
            return Err(PlatformError::PermissionDenied(format!(
                "deskmage opens only web pages (http and https), not {url:?}"
            )));
        }
        if let Some(h) = shell_execute(&url)? {
            // SAFETY: the handle ShellExecuteEx gave this caller.
            let _ = unsafe { CloseHandle(h) };
        }
        Ok(())
    })
    .await
}

/// Run `f` on a thread of its own in a single-threaded apartment, as the
/// shell wants, and await its answer.
async fn on_shell_thread<T: Send + 'static>(
    f: impl FnOnce() -> PlatformResult<T> + Send + 'static,
) -> PlatformResult<T> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("deskmage-shell".into())
        .spawn(move || {
            let _com = Com::sta();
            let _ = tx.send(f());
        })
        .map_err(|e| PlatformError::Backend(format!("the shell thread: {e}")))?;
    rx.await
        .map_err(|_| PlatformError::Backend("the shell thread ended".into()))?
}

fn launch_app(name: &str) -> PlatformResult<AppContext> {
    if !apps::app_name_ok(name) {
        return Err(PlatformError::PermissionDenied(format!(
            "{name:?} is not an app's name: deskmage opens apps by name only"
        )));
    }
    let target = target_of(name);
    // SAFETY: a plain query.
    let before = unsafe { GetForegroundWindow() };
    let launched = shell_execute(&target).map_err(|e| match e {
        PlatformError::NotFound(_) => PlatformError::NotFound(format!("no app named {name:?}")),
        e => e,
    })?;
    let started = launched.and_then(system::exe_of);
    let pid = launched.and_then(|h| {
        // SAFETY: waits on, queries and closes the process handle
        // ShellExecuteEx returned to this caller.
        unsafe {
            WaitForInputIdle(h, SETTLE_MS);
            let pid = GetProcessId(h) as i32;
            let ended = WaitForSingleObject(h, 0) == WAIT_OBJECT_0;
            let _ = CloseHandle(h);
            (!ended && pid != 0).then_some(pid)
        }
    });
    let no_window = || PlatformError::Backend(format!("{name:?} opened no window"));
    if let Some(id) = apps::store_id(&target) {
        let window = store_window(id, before).ok_or_else(no_window)?;
        let pid = system::window_pid(window).ok_or_else(no_window)?;
        return Ok(system::app_context(pid, system::title(window)));
    }
    // A single-instance app hands over to its copy already running and the
    // launched process ends: the app is then whatever comes forward.
    let own = pid.filter(|p| system::has_visible_window(*p));
    let comes = |w: HWND| match own {
        Some(_) => system::window_pid(w) == own,
        None => is_new(w, before),
    };
    // Its window was in front before, or Windows leaves it behind the others.
    let is_there = |w: HWND| {
        let exe = system::window_pid(w).and_then(system::process_exe);
        let its = |title: String| {
            let exe = exe.as_deref().unwrap_or_default();
            apps::may_be_of(name, started.as_deref(), exe, &title)
        };
        match own {
            Some(_) => comes(w),
            None => system::title(w).is_some_and(its) && !is_the_desktops(w),
        }
    };
    let window = front_window(FRONT_MS, comes)
        .or_else(|| brought(is_there))
        .or_else(|| front_window(SETTLE_MS, comes))
        .ok_or_else(no_window)?;
    let pid = system::window_pid(window).ok_or_else(no_window)?;
    Ok(system::app_context(pid, system::title(window)))
}

/// The topmost window that `is` true of, brought to the front. Whoever waits
/// for the app sees whether it has come.
fn brought(is: impl Fn(HWND) -> bool) -> Option<HWND> {
    let window = system::window_where(is)?;
    system::bring_to_front(window);
    Some(window)
}

/// Is it the taskbar, or the like? None of these is an app that was opened.
fn is_the_desktops(window: HWND) -> bool {
    uia::is_the_shells(&system::class_name(window))
}

/// Is this another window than the one that was in front `before`, and none of
/// the desktop's own?
fn is_new(window: HWND, before: HWND) -> bool {
    window != before && !is_the_desktops(window)
}

/// The window of the app from the Store with this `id`, once it is in front:
/// the shell says nothing of the process it starts. An app that had the window
/// in front `before` may bring another one, or keep that. Windows may leave it
/// behind the others. A web page that is an app of its own has a browser's
/// window: after [`FRONT_MS`], any new one is taken for the app's.
fn store_window(id: &str, before: HWND) -> Option<HWND> {
    let its = |w: HWND| {
        let app = system::app_of(w).and_then(system::app_id);
        app.is_some_and(|app| app.eq_ignore_ascii_case(id))
    };
    let had_it = its(before);
    front_window(FRONT_MS, |w| w != before && its(w)).or_else(|| match had_it {
        true => front_window(0, |w| w == before || is_new(w, before)),
        false => brought(its).or_else(|| front_window(SETTLE_MS, |w| is_new(w, before))),
    })
}

/// The window in front, once it is one that `is` true of: Windows says when it
/// is another one. None when there is none such in `ms`.
fn front_window(ms: u32, is: impl Fn(HWND) -> bool) -> Option<HWND> {
    unsafe extern "system" fn changed(
        _: HWINEVENTHOOK,
        _: u32,
        _: HWND,
        _: i32,
        _: i32,
        _: u32,
        _: u32,
    ) {
        // SAFETY: a message without data to this thread, which called this
        // while it waited for messages.
        let _ = unsafe { PostThreadMessageW(GetCurrentThreadId(), WM_APP, WPARAM(0), LPARAM(0)) };
    }
    let until = Instant::now() + Duration::from_millis(ms.into());
    // SAFETY: the hook and the timer belong to this thread, whose messages
    // are read here, and both are gone before this returns; `msg` is valid
    // for the calls that fill and read it; the rest are plain queries.
    unsafe {
        let hook = SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(changed),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        );
        let timer = SetTimer(None, 0, LOOK_MS, None);
        let mut msg = MSG::default();
        // Without a timer nothing would end the wait.
        let found = loop {
            let front = GetForegroundWindow();
            if !front.is_invalid() && is(front) {
                break Some(front);
            }
            if timer == 0 || Instant::now() >= until || GetMessageW(&mut msg, None, 0, 0).0 <= 0 {
                break None;
            }
            DispatchMessageW(&msg);
        };
        if timer != 0 {
            let _ = KillTimer(None, timer);
        }
        if !hook.is_invalid() {
            let _ = UnhookWinEvent(hook);
        }
        found
    }
}

/// `ShellExecuteEx` with the "open" verb, no error dialogs; the process's
/// handle when there is one (the caller closes it).
fn shell_execute(file: &str) -> PlatformResult<Option<HANDLE>> {
    let file = HSTRING::from(file);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC,
        lpVerb: w!("open"),
        lpFile: PCWSTR(file.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: `info` is initialised, its size given; the strings it points
    // to outlive the call.
    unsafe { ShellExecuteExW(&mut info) }.map_err(|e| match e.code().0 as u32 {
        // ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_NO_ASSOCIATION.
        0x8007_0002 | 0x8007_0003 | 0x8007_0483 => PlatformError::NotFound(e.message()),
        // ERROR_CANCELLED: the user said no (to an elevation prompt).
        0x8007_04C7 => {
            PlatformError::PermissionDenied(format!("the user cancelled: {}", e.message()))
        }
        _ => PlatformError::Backend(format!("the shell: {}", e.message())),
    })?;
    Ok((!info.hProcess.is_invalid()).then_some(info.hProcess))
}

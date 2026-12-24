//! Opening apps and web pages through the shell ([`crate::apps`] says
//! which names and URLs).

#![allow(unsafe_code)]

use deskmage_core::platform::{PlatformError, PlatformResult};
use deskmage_core::snapshot::AppContext;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::Threading::{
    GetCurrentThreadId, GetProcessId, WaitForInputIdle, WaitForSingleObject,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Shell::{
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EVENT_SYSTEM_FOREGROUND, GetForegroundWindow, GetMessageW, KillTimer, MSG,
    PostThreadMessageW, SW_SHOWNORMAL, SetTimer, WINEVENT_OUTOFCONTEXT, WM_APP, WM_TIMER,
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

/// Open an app by name: its Start menu shortcut, or what Windows finds by
/// that name.
pub async fn open_app(name: String) -> PlatformResult<AppContext> {
    on_shell_thread(move || launch_app(&name)).await
}

/// The names of the apps in the Start menu.
pub async fn installed() -> PlatformResult<Vec<String>> {
    on_shell_thread(|| Ok(apps::names(&start_menu()))).await
}

/// Every shortcut in the Start menu, by name.
fn start_menu() -> Vec<(String, std::path::PathBuf)> {
    apps::shortcuts(&apps::start_menu_dirs(
        std::env::var_os("APPDATA").map(Into::into),
        std::env::var_os("ProgramData").map(Into::into),
    ))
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
    let target = apps::best_shortcut(name, &start_menu())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| name.to_string());
    // SAFETY: a plain query.
    let before = unsafe { GetForegroundWindow() };
    let launched = shell_execute(&target).map_err(|e| match e {
        PlatformError::NotFound(_) => PlatformError::NotFound(format!("no app named {name:?}")),
        e => e,
    })?;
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
    // A single-instance app hands over to its copy already running and the
    // launched process ends: the app is then whatever comes forward.
    let pid = pid
        .filter(|p| system::has_visible_window(*p))
        .or_else(|| comes_to_front(before))
        .or_else(system::foreground_pid)
        .ok_or_else(|| PlatformError::Backend(format!("{name:?} opened no window")))?;
    let title = (system::foreground_pid() == Some(pid))
        .then(system::foreground_title)
        .flatten();
    Ok(system::app_context(pid, title))
}

/// The app whose window comes to the front in place of `before`: Windows
/// says when that changes. None when it does not in [`FRONT_MS`].
fn comes_to_front(before: HWND) -> Option<i32> {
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
        let timer = SetTimer(None, 0, FRONT_MS, None);
        let mut msg = MSG::default();
        // Without a timer nothing would end the wait.
        let found = loop {
            let front = GetForegroundWindow();
            if front != before
                && !front.is_invalid()
                && !uia::is_the_shells(&system::class_name(front))
            {
                break system::window_pid(front);
            }
            if timer == 0
                || GetMessageW(&mut msg, None, 0, 0).0 <= 0
                || (msg.message == WM_TIMER && msg.wParam.0 == timer)
            {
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

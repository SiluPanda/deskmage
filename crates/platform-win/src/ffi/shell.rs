//! Opening apps and web pages through the shell ([`crate::apps`] says
//! which names and URLs).

#![allow(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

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
use crate::apps::{self, Next};
use crate::uia;

/// How long a launched app has to become ready for input, ms.
const SETTLE_MS: u32 = 10_000;

/// How often the window in front is looked at, ms, while nothing says that it
/// is another one: an app from the Store is not in its frame at once.
const LOOK_MS: u32 = 100;

/// How many of the shell's apps are asked for their names.
const MAX_APPS: usize = 5_000;

/// Open an app by name: as the Start menu does, or what Windows finds by
/// that name.
pub async fn open_app(name: String) -> PlatformResult<AppContext> {
    on_shell_thread(move |wanted| launch_app(&name, wanted)).await
}

/// The names of the apps in the Start menu.
pub async fn installed() -> PlatformResult<Vec<String>> {
    on_shell_thread(|_| Ok(apps::names(&[start_menu(), store_apps()].concat()))).await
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
    on_shell_thread(move |_| {
        if !apps::url_ok(&url) {
            return Err(PlatformError::PermissionDenied(format!(
                "deskmage opens only web pages (http and https), not {url:?}"
            )));
        }
        shell_execute(&url).map(drop)
    })
    .await
}

/// Run `f` on a thread of its own in a single-threaded apartment, as the
/// shell wants, and await its answer. `f` can ask whether anybody still does:
/// a batch may have been stopped meanwhile.
async fn on_shell_thread<T: Send + 'static>(
    f: impl FnOnce(&dyn Fn() -> bool) -> PlatformResult<T> + Send + 'static,
) -> PlatformResult<T> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("deskmage-shell".into())
        .spawn(move || {
            let _com = Com::sta();
            let told = f(&|| !tx.is_closed());
            let _ = tx.send(told);
        })
        .map_err(|e| PlatformError::Backend(format!("the shell thread: {e}")))?;
    rx.await
        .map_err(|_| PlatformError::Backend("the shell thread ended".into()))?
}

fn launch_app(name: &str, wanted: &dyn Fn() -> bool) -> PlatformResult<AppContext> {
    if !apps::app_name_ok(name) {
        return Err(PlatformError::PermissionDenied(format!(
            "{name:?} is not an app's name: deskmage opens apps by name only"
        )));
    }
    let target = target_of(name);
    let before = Before::now();
    let started = match wanted() {
        true => shell_execute(&target),
        false => Err(PlatformError::Backend("it was stopped".into())),
    };
    let started = started.map_err(|e| match e {
        PlatformError::NotFound(_) => PlatformError::NotFound(format!("no app named {name:?}")),
        e => e,
    })?;
    let exe = started.as_ref().and_then(|p| system::exe_of(p.0));
    if let Some(process) = &started {
        // SAFETY: waits on a process handle that is open here.
        unsafe { WaitForInputIdle(process.0, SETTLE_MS) };
    }
    let window = match apps::store_id(&target) {
        Some(id) => store_window(id, &before, wanted),
        None => {
            let app = apps::Opened::new(name, &target, exe);
            app_window(&app, started.as_ref(), &before, wanted)
        }
    };
    let there = window.and_then(|w| Some((system::window_pid(w)?, w)));
    let (pid, window) =
        there.ok_or_else(|| PlatformError::Backend(format!("{name:?} opened no window")))?;
    Ok(system::app_context(pid, system::title(window)))
}

/// A process that was started from here: its handle, closed in the end.
struct Process(HANDLE);

impl Process {
    /// Its id, while it runs.
    fn runs(&self) -> Option<i32> {
        // SAFETY: queries on a process handle that is open here.
        let (ended, pid) = unsafe {
            (
                WaitForSingleObject(self.0, 0) == WAIT_OBJECT_0,
                GetProcessId(self.0),
            )
        };
        (!ended && pid != 0).then_some(pid as i32)
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // SAFETY: the handle that ShellExecuteEx gave this caller, once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// The desktop before an app was opened: the window in front, all that could
/// be seen, and the time.
struct Before {
    front: HWND,
    shown: HashSet<isize>,
    at: u64,
}

/// What does not change of a window, and since when it can be seen.
struct Known {
    pid: Option<i32>,
    exe: String,
    young: bool,
    since: Option<Instant>,
}

impl Before {
    fn now() -> Self {
        let mut shown = system::windows();
        shown.retain(|w| !system::is_cloaked(*w));
        Before {
            // SAFETY: a plain query.
            front: unsafe { GetForegroundWindow() },
            shown: shown.iter().map(|w| w.0 as isize).collect(),
            at: system::now(),
        }
    }

    /// The windows of apps on the desktop now, the topmost first, and what is
    /// `known` of each. `started` is the process that was started, while it
    /// runs.
    fn look(
        &self,
        started: Option<i32>,
        known: &mut HashMap<isize, Known>,
    ) -> (Vec<HWND>, Vec<apps::Shown>) {
        let mine = std::process::id() as i32;
        let mut windows = system::windows();
        // An own window would be asked for its title through its thread.
        windows.retain(|w| !is_the_desktops(*w) && system::window_pid(*w) != Some(mine));
        // SAFETY: a plain query.
        let front = unsafe { GetForegroundWindow() };
        let shown = windows.iter().map(|&w| {
            let key = w.0 as isize;
            let it = known.entry(key).or_insert_with(|| {
                let pid = system::window_pid(w);
                Known {
                    pid,
                    exe: pid.and_then(system::process_exe).unwrap_or_default(),
                    young: pid.and_then(system::began).is_some_and(|at| at >= self.at),
                    since: None,
                }
            });
            let away = system::is_cloaked(w);
            if !away {
                it.since.get_or_insert_with(Instant::now);
            }
            apps::Shown {
                exe: it.exe.clone(),
                title: system::title(w).unwrap_or_default(),
                front: w == front,
                had_front: w == self.front,
                is_new: !self.shown.contains(&key),
                young: it.young,
                own: started.is_some() && it.pid == started,
                away,
                seen: it.since.map(|at| at.elapsed()).unwrap_or_default(),
            }
        });
        let shown = shown.collect();
        (windows, shown)
    }
}

/// The window of an `app` that was opened, once it is in front. An app that
/// was running already takes over from the process that was `started`, which
/// ends then. Windows may leave the window behind the others: it is brought to
/// the front. Whoever waits for the app sees whether it has come.
fn app_window(
    app: &apps::Opened,
    started: Option<&Process>,
    before: &Before,
    wanted: &dyn Fn() -> bool,
) -> Option<HWND> {
    let began = Instant::now();
    let mut known = HashMap::new();
    watch(|| {
        let runs = started.and_then(Process::runs);
        let (windows, shown) = before.look(runs, &mut known);
        match app.next(&shown, began.elapsed(), runs.is_some()) {
            _ if !wanted() => Some(None),
            Next::There(i) => Some(Some(windows[i])),
            Next::Bring(i) => {
                system::bring_to_front(windows[i]);
                Some(Some(windows[i]))
            }
            Next::Wait => None,
            Next::GiveUp => Some(None),
        }
    })
    .flatten()
}

/// Is it the taskbar, or the like? None of these is an app that was opened.
fn is_the_desktops(window: HWND) -> bool {
    uia::is_the_shells(&system::class_name(window))
}

/// The window of the app from the Store with this `id`, once it is in front:
/// the shell says nothing of the process it starts. An app that had the window
/// in front `before` may bring another one, or keep that. Windows may leave it
/// behind the others. A web page that is an app of its own has a browser's
/// window: after [`apps::FRONT`], any other one is taken for the app's.
fn store_window(id: &str, before: &Before, wanted: &dyn Fn() -> bool) -> Option<HWND> {
    let its = |w: HWND| {
        let app = system::app_of(w).and_then(system::app_id);
        app.is_some_and(|app| app.eq_ignore_ascii_case(id))
    };
    let had_front = its(before.front);
    let began = Instant::now();
    let mut behind = None;
    watch(|| {
        // SAFETY: a plain query.
        let front = unsafe { GetForegroundWindow() };
        let since = began.elapsed();
        if !wanted() || since >= apps::GIVES_UP {
            return Some(None);
        }
        let other = !front.is_invalid() && front != before.front;
        let app = other && !is_the_desktops(front);
        if other && its(front)
            || had_front && since >= apps::STAYS && (app || front == before.front)
        {
            return Some(Some(front));
        }
        if had_front {
            return None;
        }
        if let Some(window) = system::window_where(its) {
            let seen = !system::is_cloaked(window);
            let first = seen.then(|| *behind.get_or_insert_with(Instant::now));
            let waited = first.is_some_and(|at: Instant| at.elapsed() >= apps::KEPT_BACK);
            if waited || since >= apps::FRONT {
                system::bring_to_front(window);
                return Some(Some(window));
            }
        }
        (since >= apps::FRONT && app).then_some(Some(front))
    })
    .flatten()
}

/// What `look` finds: it looks now, whenever another window comes to the front
/// (Windows says so), and every [`LOOK_MS`], until there is something.
fn watch<T>(mut look: impl FnMut() -> Option<T>) -> Option<T> {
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
    // for the calls that fill and read it.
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
        let found = loop {
            let found = look();
            // Without a timer nothing would end the wait.
            if found.is_some() || timer == 0 || GetMessageW(&mut msg, None, 0, 0).0 <= 0 {
                break found;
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

/// `ShellExecuteEx` with the "open" verb, no error dialogs; the process that
/// it started, when it says so.
fn shell_execute(file: &str) -> PlatformResult<Option<Process>> {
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
    Ok((!info.hProcess.is_invalid()).then(|| Process(info.hProcess)))
}

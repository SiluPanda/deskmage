//! [`PlatformAccessibility`] over AXUIElement.
//!
//! * Snapshots walk the target app's windows in the bridge (one IPC round
//!   trip per element) and come back as JSON with an opaque handle per
//!   element.
//! * Every app that is snapshotted gets an AX observer, so value, layout,
//!   window and focus changes reach the [`EventRouter`] (and invalidate
//!   tokens) as they happen.
//! * The commands in an app's closed menus are read only where a snapshot
//!   is to have them, and nothing opens for it.
//! * AX calls block on IPC with the target app, so they run on tokio's
//!   blocking pool, never on the async workers.

use std::sync::{Arc, Mutex};

use deskmage_core::events::{AxNotification, EventRouter};
use deskmage_core::geometry::{Point, Rect};
use deskmage_core::menus::{MenuBar, add_commands};
use deskmage_core::platform::{
    ElementOp, Holder, LiveElement, ObserveScope, PlatformAccessibility, PlatformError,
    PlatformFuture, PlatformResult, SliderRange, StreamHandle, Taken, date_command,
};
use deskmage_core::snapshot::{
    AppContext, ElementSource, NativeHandle, RawElement, RawSnapshot, Role, shown_name,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::ffi;

/// Most apps that are watched at once; the least recently observed is
/// dropped first.
const MAX_WATCHED: usize = 8;

#[derive(Debug, Deserialize)]
struct AppJson {
    pid: i32,
    name: String,
    bundle_id: Option<String>,
    #[serde(default)]
    window_title: Option<String>,
    /// The page, in an app that shows one.
    #[serde(default)]
    url: Option<String>,
}

impl AppJson {
    fn context(self) -> AppContext {
        AppContext {
            bundle_id: self.bundle_id,
            name: self.name,
            pid: Some(self.pid),
            window_title: self.window_title,
            url: self.url,
        }
    }
}

#[derive(Debug, Deserialize)]
struct ElementJson {
    handle: u64,
    identity: u64,
    role: String,
    subrole: Option<String>,
    label: String,
    value: Option<String>,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    enabled: bool,
    focused: bool,
    #[serde(default)]
    selected: bool,
    secure: bool,
    parent: i64,
    #[serde(default)]
    parent_label: Option<String>,
    #[serde(default)]
    by_keys: bool,
    #[serde(default)]
    number: bool,
    #[serde(default)]
    app: Option<AppJson>,
}

impl ElementJson {
    fn role(&self) -> Role {
        Role::from_ax(&self.role, self.subrole.as_deref())
    }

    fn frame(&self) -> Rect {
        Rect::new(self.x, self.y, self.w, self.h)
    }

    fn raw(self) -> RawElement {
        RawElement {
            handle: NativeHandle(self.handle),
            identity: self.identity,
            role: self.role(),
            label: shown_name(&self.role(), self.label.clone()),
            value: if self.secure {
                None
            } else {
                self.value.clone()
            },
            frame: self.frame(),
            enabled: self.enabled,
            focused: self.focused,
            selected: self.selected,
            secure: self.secure,
            parent: u32::try_from(self.parent).ok(),
        }
    }

    fn live(self) -> PlatformResult<LiveElement> {
        let role = self.role();
        let frame = self.frame();
        let label = shown_name(&role, self.label);
        let app = self
            .app
            .ok_or_else(|| PlatformError::Backend("live element without its app".into()))?
            .context();
        Ok(LiveElement {
            role,
            label,
            value: if self.secure { None } else { self.value },
            frame,
            placed: true,
            enabled: self.enabled,
            focused: self.focused,
            secure: self.secure,
            parent_label: self.parent_label,
            autocomplete: None,
            input_type: self.number.then(|| "number".into()),
            by_keys: self.by_keys,
            identity: self.identity,
            handle: NativeHandle(self.handle),
            app,
        })
    }
}

/// An element among those that hold each other.
#[derive(Debug, Deserialize)]
struct HolderJson {
    handle: u64,
    identity: u64,
    role: String,
    subrole: Option<String>,
}

#[derive(Debug, Deserialize)]
struct HoldersJson {
    holders: Vec<HolderJson>,
}

#[derive(Debug, Deserialize)]
struct SnapshotJson {
    app: AppJson,
    elements: Vec<ElementJson>,
    #[allow(dead_code)]
    truncated: bool,
}

#[derive(Debug, Deserialize)]
struct AppOnly {
    app: AppJson,
}

#[derive(Debug, Deserialize)]
struct AppsJson {
    apps: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct BridgeError {
    code: String,
    message: String,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Reply<T> {
    Err { error: BridgeError },
    Ok(T),
}

fn bridge_error(e: BridgeError) -> PlatformError {
    match e.code.as_str() {
        "permission" => PlatformError::PermissionDenied(e.message),
        "gone" => PlatformError::ElementGone,
        "timeout" => PlatformError::Timeout(e.message),
        "starting" => PlatformError::Starting(e.message),
        "unsupported" => PlatformError::Unsupported(e.message),
        "not_found" => PlatformError::NotFound(e.message),
        _ => PlatformError::Backend(e.message),
    }
}

fn parse<T: DeserializeOwned>(bytes: Option<Vec<u8>>) -> PlatformResult<T> {
    let bytes = bytes.ok_or_else(|| PlatformError::Backend("bridge returned nothing".into()))?;
    match serde_json::from_slice::<Reply<T>>(&bytes) {
        Ok(Reply::Ok(v)) => Ok(v),
        Ok(Reply::Err { error }) => Err(bridge_error(error)),
        Err(e) => Err(PlatformError::Backend(format!("bad bridge reply: {e}"))),
    }
}

/// `od_ax_perform` result codes → errors.
fn perform_error(code: i32) -> PlatformError {
    match code {
        -1 | -25202 => PlatformError::ElementGone,
        -2 => PlatformError::Backend("text contains a NUL byte".into()),
        -3 => PlatformError::Backend("something else in the app is on top of it".into()),
        -4 => PlatformError::Backend(
            "there is another control in the middle of it: use that one".into(),
        ),
        -5 => PlatformError::NotTaken("it takes a number, a percentage, or on or off".into()),
        -25201 => PlatformError::Unsupported("the element takes no such value".into()),
        -25211 => PlatformError::PermissionDenied("Accessibility".into()),
        -25204 => PlatformError::Timeout("the app does not answer".into()),
        -25205 | -25206 | -25208 => {
            PlatformError::Unsupported("the element does not support this operation".into())
        }
        other => PlatformError::Backend(format!("AXError {other}")),
    }
}

/// Run blocking bridge work off the async workers.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> PlatformResult<T> + Send + 'static,
) -> PlatformResult<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| PlatformError::Backend(format!("bridge task failed: {e}")))?
}

/// The macOS accessibility backend.
pub struct MacAccessibility {
    /// Only this process (tests, "work in this app"); `None` follows the
    /// frontmost app.
    scope: Option<i32>,
    max_depth: i32,
    max_elements: i32,
    router: Mutex<Option<Arc<EventRouter>>>,
    watches: Mutex<Vec<(i32, ffi::AxWatch)>>,
}

impl std::fmt::Debug for MacAccessibility {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MacAccessibility")
            .field("scope", &self.scope)
            .finish_non_exhaustive()
    }
}

impl Default for MacAccessibility {
    fn default() -> Self {
        Self::new()
    }
}

impl MacAccessibility {
    /// Follows the frontmost app.
    pub fn new() -> Self {
        Self {
            scope: None,
            max_depth: 64,
            max_elements: 5000,
            router: Mutex::new(None),
            watches: Mutex::new(Vec::new()),
        }
    }

    /// Only ever observes and acts in `pid`.
    pub fn scoped_to(pid: i32) -> Self {
        Self {
            scope: Some(pid),
            ..Self::new()
        }
    }

    pub fn scope(&self) -> Option<i32> {
        self.scope
    }

    /// Deliver AX notifications of every app this backend observes to
    /// `router` (token invalidation, `ax_changed`, runner wake-ups).
    pub fn attach(&self, router: Arc<EventRouter>) {
        *self.router.lock().unwrap_or_else(|e| e.into_inner()) = Some(router);
        if let Some(pid) = self.scope {
            self.ensure_watch(pid);
        }
    }

    /// Start observing `pid` if a router is attached and it is not watched.
    fn ensure_watch(&self, pid: i32) {
        let Some(router) = self
            .router
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        else {
            return;
        };
        let mut watches = self.watches.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = watches.iter().position(|(p, _)| *p == pid) {
            // Most recently used last.
            let w = watches.remove(i);
            watches.push(w);
            return;
        }
        let handler: ffi::AxHandler = Box::new(move |pid, name, identity| {
            router.ax_notification(
                ElementSource::Ax,
                AxNotification::from_ax_name(name),
                Some(identity),
                Some(pid),
            );
        });
        if let Some(w) = ffi::ax_watch(pid, handler) {
            if watches.len() >= MAX_WATCHED {
                watches.remove(0);
            }
            watches.push((pid, w));
        }
    }

    fn target_pid(&self) -> i32 {
        self.scope.unwrap_or(0)
    }
}

/// Watch `pid`'s notifications into `router` until the handle is dropped.
pub fn watch_app(pid: i32, router: Arc<EventRouter>) -> PlatformResult<StreamHandle> {
    let handler: ffi::AxHandler = Box::new(move |pid, name, identity| {
        router.ax_notification(
            ElementSource::Ax,
            AxNotification::from_ax_name(name),
            Some(identity),
            Some(pid),
        );
    });
    let watch = ffi::ax_watch(pid, handler).ok_or_else(|| {
        PlatformError::Backend(format!("could not observe pid {pid} (is it running?)"))
    })?;
    Ok(StreamHandle::new(move || drop(watch)))
}

/// Secure text fields that can show in a capture of `region`: those of
/// other apps' on-screen windows within it or, for a capture of `window`
/// alone (a CGWindowID), those of that window's app.
pub fn secure_field_rects(region: Rect, window: Option<u32>) -> PlatformResult<Vec<Rect>> {
    match ffi::ax_secure_rects(
        [region.x, region.y, region.w, region.h],
        window.unwrap_or(0),
    ) {
        Ok(v) => Ok(v
            .into_iter()
            .map(|r| Rect::new(r[0], r[1], r[2], r[3]))
            .collect()),
        Err(ffi::SecureRectsError::Unavailable)
            if window.is_some() && crate::system::Permissions::current().accessibility =>
        {
            Err(PlatformError::NotFound(
                "the window to capture is gone".into(),
            ))
        }
        Err(ffi::SecureRectsError::Unavailable) => {
            Err(PlatformError::PermissionDenied("Accessibility".into()))
        }
        Err(ffi::SecureRectsError::Unsettled) => Err(PlatformError::Backend(
            "secure fields kept appearing while they were being listed".into(),
        )),
    }
}

/// The bridge's raw snapshot reply for `pid`: tests use it to prove what
/// does (and does not) cross from the app into deskmage's process.
#[doc(hidden)]
pub fn raw_snapshot_json(pid: i32) -> Vec<u8> {
    ffi::ax_snapshot(pid, 64, 5000, true).unwrap_or_default()
}

/// The frontmost app's pid (0 if none).
pub fn frontmost_pid() -> i32 {
    ffi::ax_frontmost_pid()
}

impl PlatformAccessibility for MacAccessibility {
    fn name(&self) -> &'static str {
        "macos-ax"
    }

    /// TextEdit lost 10 of 16 commands to save that came at once, on macOS 26
    /// and 27, and none of 64 that came 50 ms or more later.
    fn change_rests(&self) -> std::time::Duration {
        std::time::Duration::from_millis(200)
    }

    fn snapshot<'a>(&'a self, scope: &'a ObserveScope) -> PlatformFuture<'a, Vec<RawSnapshot>> {
        let pid = scope.pid.or(self.scope).unwrap_or(0);
        let depth = scope
            .max_depth
            .map_or(self.max_depth, |d| i32::try_from(d).unwrap_or(i32::MAX));
        let max = self.max_elements;
        let visible = scope.visible_only;
        let menus = scope.menus.clone();
        Box::pin(async move {
            let raw = blocking(move || {
                let snap: SnapshotJson = parse(ffi::ax_snapshot(pid, depth, max, visible))?;
                let pid = snap.app.pid;
                let mut elements = snap.elements.into_iter().map(ElementJson::raw).collect();
                if let Some(look) = &menus {
                    // Without its menus the snapshot is still true.
                    let read = || parse::<Option<MenuBar>>(ffi::ax_menus(pid)).ok().flatten();
                    add_commands(look, &mut elements, read);
                }
                Ok(RawSnapshot {
                    source: ElementSource::Ax,
                    app: snap.app.context(),
                    elements,
                })
            })
            .await?;
            if let Some(pid) = raw.app.pid {
                self.ensure_watch(pid);
            }
            Ok(vec![raw])
        })
    }

    fn has_closed_menus(&self) -> bool {
        true
    }

    fn read_live(&self, handle: NativeHandle) -> PlatformFuture<'_, LiveElement> {
        Box::pin(async move {
            let el: ElementJson = blocking(move || parse(ffi::ax_read(handle.0))).await?;
            el.live()
        })
    }

    fn read_box(&self, handle: NativeHandle) -> PlatformFuture<'_, LiveElement> {
        Box::pin(async move {
            let el: ElementJson = blocking(move || parse(ffi::ax_read_box(handle.0))).await?;
            el.live()
        })
    }

    fn offers<'a>(&'a self, handle: NativeHandle, op: &'a ElementOp) -> PlatformFuture<'a, bool> {
        match op {
            ElementOp::InsertText(_) => Box::pin(blocking(move || Ok(ffi::ax_inserts(handle.0)))),
            ElementOp::SetValue(v) => {
                let lines = v.contains(['\n', '\r']);
                Box::pin(blocking(move || Ok(ffi::ax_takes_value(handle.0, lines))))
            }
            _ => Box::pin(async { Ok(true) }),
        }
    }

    /// A browser puts it in the middle right away.
    fn bring_into_view(&self, handle: NativeHandle, clear: bool) -> PlatformFuture<'_, bool> {
        Box::pin(blocking(move || Ok(!clear && ffi::ax_show(handle.0))))
    }

    fn taken(&self, handle: NativeHandle) -> PlatformFuture<'_, Taken> {
        Box::pin(blocking(move || Ok(ffi::ax_taken(handle.0))))
    }

    fn draws_at_once(&self, handle: NativeHandle) -> PlatformFuture<'_, bool> {
        Box::pin(blocking(move || Ok(ffi::ax_draws_at_once(handle.0))))
    }

    fn range(&self, handle: NativeHandle) -> PlatformFuture<'_, Option<SliderRange>> {
        Box::pin(blocking(move || Ok(ffi::ax_range(handle.0))))
    }

    fn perform(&self, handle: NativeHandle, op: ElementOp) -> PlatformFuture<'_, ()> {
        Box::pin(async move {
            blocking(move || {
                let code = match &op {
                    ElementOp::Press => ffi::ax_perform(handle.0, ffi::AxOp::Press),
                    ElementOp::Open => ffi::ax_perform(handle.0, ffi::AxOp::Open),
                    ElementOp::ShowMenu => ffi::ax_perform(handle.0, ffi::AxOp::ShowMenu),
                    ElementOp::Focus => ffi::ax_perform(handle.0, ffi::AxOp::Focus),
                    ElementOp::SetValue(v) => ffi::ax_perform(handle.0, ffi::AxOp::SetValue(v)),
                    ElementOp::InsertText(t) => ffi::ax_perform(handle.0, ffi::AxOp::InsertText(t)),
                    ElementOp::ScrollBy { dx, dy } => {
                        ffi::ax_perform(handle.0, ffi::AxOp::ScrollBy(*dx, *dy))
                    }
                    ElementOp::Raise => ffi::ax_perform(handle.0, ffi::AxOp::Raise),
                };
                // 1: it was delivered and the app is handling it.
                if code == 0 || code == 1 {
                    Ok(())
                } else {
                    Err(perform_error(code))
                }
            })
            .await
        })
    }

    fn focused(&self) -> PlatformFuture<'_, Option<LiveElement>> {
        let pid = self.target_pid();
        Box::pin(async move {
            let el: Option<ElementJson> = blocking(move || parse(ffi::ax_focused(pid))).await?;
            el.map(ElementJson::live).transpose()
        })
    }

    fn default_button(
        &self,
        near: Option<NativeHandle>,
        pid: Option<i32>,
    ) -> PlatformFuture<'_, Option<LiveElement>> {
        let near = near.map_or(0, |h| h.0);
        let pid = pid.unwrap_or_else(|| self.target_pid());
        Box::pin(async move {
            let el: Option<ElementJson> =
                blocking(move || parse(ffi::ax_default_button(near, pid))).await?;
            el.map(ElementJson::live).transpose()
        })
    }

    fn hit_test(&self, at: Point) -> PlatformFuture<'_, Option<LiveElement>> {
        Box::pin(async move {
            let el: Option<ElementJson> =
                blocking(move || parse(ffi::ax_hit_test(at.x, at.y))).await?;
            el.map(ElementJson::live).transpose()
        })
    }

    fn holders(&self, handle: NativeHandle) -> PlatformFuture<'_, Vec<Holder>> {
        Box::pin(async move {
            let all: HoldersJson = blocking(move || parse(ffi::ax_holders(handle.0))).await?;
            let holder = |h: HolderJson| Holder {
                handle: NativeHandle(h.handle),
                identity: h.identity,
                role: Role::from_ax(&h.role, h.subrole.as_deref()),
            };
            Ok(all.holders.into_iter().map(holder).collect())
        })
    }

    fn frontmost(&self) -> PlatformFuture<'_, AppContext> {
        let pid = self.target_pid();
        Box::pin(async move {
            let app: AppOnly = blocking(move || parse(ffi::ax_app_info(pid))).await?;
            Ok(app.app.context())
        })
    }

    fn open_app<'a>(&'a self, name: &'a str) -> PlatformFuture<'a, AppContext> {
        let name = name.to_string();
        Box::pin(async move {
            if self.scope.is_some() {
                return Err(PlatformError::Unsupported(
                    "open_app on a backend scoped to one process".into(),
                ));
            }
            let app: AppOnly = blocking(move || parse(ffi::ax_open_app(&name))).await?;
            // Watch before returning, so the activation is never missed.
            self.ensure_watch(app.app.pid);
            Ok(app.app.context())
        })
    }

    fn navigate<'a>(&'a self, url: &'a str) -> PlatformFuture<'a, Option<AppContext>> {
        let url = url.to_string();
        Box::pin(async move {
            if self.scope.is_some() {
                return Err(PlatformError::Unsupported(
                    "opening a page on a backend scoped to one process".into(),
                ));
            }
            let app: AppOnly = blocking(move || parse(ffi::ax_open_url(&url))).await?;
            // Watch before returning, so the activation is never missed.
            self.ensure_watch(app.app.pid);
            Ok(Some(app.app.context()))
        })
    }

    fn apps(&self) -> PlatformFuture<'_, Vec<String>> {
        Box::pin(async move {
            if self.scope.is_some() {
                return Err(PlatformError::Unsupported(
                    "listing apps on a backend scoped to one process".into(),
                ));
            }
            let open: AppsJson = blocking(move || parse(ffi::ax_apps())).await?;
            Ok(open.apps)
        })
    }

    fn today(&self) -> PlatformFuture<'_, Option<String>> {
        Box::pin(date_command())
    }

    fn installed(&self) -> PlatformFuture<'_, Vec<String>> {
        Box::pin(async move {
            let there: AppsJson = blocking(move || parse(ffi::ax_installed())).await?;
            Ok(there.apps)
        })
    }

    fn watch(&self, pid: i32, router: Arc<EventRouter>) -> PlatformResult<StreamHandle> {
        watch_app(pid, router)
    }
}

/// How many watches are active (diagnostics and tests).
pub fn watched_pids(ax: &MacAccessibility) -> Vec<i32> {
    ax.watches
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|(p, _)| *p)
        .collect()
}

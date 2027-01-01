//! A browser's tabs as one element source that follows the tab in front.
//!
//! A [`CdpAccessibility`] drives one page. [`BrowserTabs`] drives a whole
//! browser the way a person sees it: each snapshot is of the tab they are
//! looking at.
//!
//! **Which tab.** The one whose document is visible and has focus; if none
//! has focus (the address bar has it, or the browser is not the active
//! app), the most recently active visible tab. While the user stays on a
//! tab, checking costs one evaluation in it. After a switch, only the most
//! recently active tabs are checked, in the order `/json/list` reports
//! them (by last activity). The rest are never attached to, so a tab the
//! browser has discarded is never woken.
//!
//! **Handles name their tab.** Element handles and identities carry the
//! tab's slot. An element from a tab the user has since left is still
//! read and acted on in that tab, never in the tab now in front.
//!
//! **Events.** Only the active tab's DOM and navigation events reach the
//! router, and a switch voids every CDP token ([`ACTIVE_PAGE_CHANGED`]).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use deskmage_core::events::{ACTIVE_PAGE_CHANGED, EventRouter};
use deskmage_core::geometry::Point;
use deskmage_core::keys::KeyCombo;
use deskmage_core::platform::{
    ElementOp, Holder, LiveElement, ObserveScope, PlatformAccessibility, PlatformError,
    PlatformFuture, PlatformResult, SliderRange, StreamHandle,
};
use deskmage_core::snapshot::{AppContext, NativeHandle, RawSnapshot};
use futures_util::future::join_all;
use serde_json::Value;

use crate::access::{CdpAccessibility, Viewport};
use crate::browser::{Browser, Page};
use crate::discovery;
use crate::endpoint::LocalEndpoint;
use crate::transport::ClientError;

/// How many of the most recently active tabs are checked after a switch.
const CANDIDATES: usize = 8;
/// Without `/json/list` (no activity order), how many tabs are checked.
const UNORDERED_CANDIDATES: usize = 32;
/// Tabs kept attached, the active one included; the least recently used
/// is detached beyond this.
const MAX_SLOTS: usize = 16;
const LIST_TIMEOUT: Duration = Duration::from_secs(2);

/// `[visible, focused]` for a document.
const STATE_JS: &str = "[document.visibilityState === 'visible', document.hasFocus()]";

/// One attached tab.
struct Slot {
    target: String,
    page: Arc<CdpAccessibility>,
    used: u64,
}

#[derive(Default)]
struct Front {
    slot: Option<u32>,
    /// Slots start at 1 and are never reused.
    last_slot: u32,
    tick: u64,
    events: Option<StreamHandle>,
}

/// A session attached to look at a tab. Dropped, it detaches: a look that
/// stops part way (a cancelled request, a step's timeout, an error)
/// leaves no session behind in the browser. [`Probe::keep`] keeps it.
struct Probe(Option<Page>);

impl Probe {
    fn page(&self) -> &Page {
        self.0
            .as_ref()
            .expect("a probe holds its session until kept")
    }

    /// Keep the session (a slot holds it now): no longer detached.
    fn keep(mut self) {
        self.0 = None;
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            p.detach_now();
        }
    }
}

/// A candidate tab's session: one a slot keeps, or one attached to look.
enum Look {
    Kept(Page),
    Probe(Probe),
}

impl Look {
    fn page(&self) -> &Page {
        match self {
            Look::Kept(p) => p,
            Look::Probe(p) => p.page(),
        }
    }
}

/// What the positions on the screen count in, for the desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Screen {
    /// Points, as a page does (macOS).
    Points,
    /// Pixels, however much larger things are drawn (Windows, X11).
    Pixels,
    /// It tells no window where it is (Wayland).
    Untold,
}

impl Screen {
    /// What a page says of its place is so on this screen.
    fn has(self, vp: &Viewport) -> bool {
        match self {
            Screen::Points => vp.known,
            Screen::Pixels => vp.known && (vp.pixels - 1.0).abs() < 0.01,
            Screen::Untold => false,
        }
    }
}

/// Every tab of one browser, as one backend that follows the tab in front.
pub struct BrowserTabs {
    browser: Browser,
    endpoint: LocalEndpoint,
    app: AppContext,
    screen: Screen,
    router: Mutex<Option<Arc<EventRouter>>>,
    slots: Mutex<HashMap<u32, Slot>>,
    /// Finding the tab in front is serialized.
    front: tokio::sync::Mutex<Front>,
}

impl std::fmt::Debug for BrowserTabs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserTabs")
            .field("app", &self.app.name)
            .field("pid", &self.app.pid)
            .finish_non_exhaustive()
    }
}

fn map_err(e: ClientError) -> PlatformError {
    match e {
        ClientError::Timeout { what, ms } => PlatformError::Timeout(format!("{what} ({ms} ms)")),
        other => PlatformError::Backend(format!("DevTools: {other}")),
    }
}

/// Tabs a person could be looking at: pages, minus the browser's own UI
/// surfaces (`*.top-chrome`, DevTools).
fn is_tab(kind: &str, url: &str) -> bool {
    if kind != "page" || url.starts_with("devtools://") {
        return false;
    }
    let host = url
        .split_once("://")
        .map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or(""))
        .unwrap_or("");
    !host.ends_with(".top-chrome")
}

fn tag(slot: u32, raw: u64) -> PlatformResult<u64> {
    let raw = u32::try_from(raw)
        .map_err(|_| PlatformError::Backend(format!("node id {raw} does not fit a tab handle")))?;
    Ok((u64::from(slot) << 32) | u64::from(raw))
}

fn untag(h: NativeHandle) -> (u32, u64) {
    ((h.0 >> 32) as u32, h.0 & 0xffff_ffff)
}

impl BrowserTabs {
    /// Drive the browser behind `endpoint`. `app` names it (name, bundle
    /// id, and the pid the OS knows it by, so that it joins the snapshot
    /// when it is the frontmost app).
    pub fn new(browser: Browser, endpoint: LocalEndpoint, app: AppContext) -> Self {
        Self {
            browser,
            endpoint,
            app,
            screen: Screen::Points,
            router: Mutex::new(None),
            slots: Mutex::new(HashMap::new()),
            front: tokio::sync::Mutex::new(Front::default()),
        }
    }

    /// For a desktop that tells no window where it is (Wayland). A page
    /// takes its window to be in the screen's corner there.
    pub fn without_places(mut self) -> Self {
        self.screen = Screen::Untold;
        self
    }

    /// For a desktop that counts in pixels, which on a screen that is scaled
    /// are smaller than what a page counts in (Windows, X11).
    pub fn in_pixels(mut self) -> Self {
        self.screen = Screen::Pixels;
        self
    }

    pub fn app(&self) -> &AppContext {
        &self.app
    }

    /// Deliver the active tab's events to `router` from now on.
    pub fn attach(&self, router: Arc<EventRouter>) {
        *self.router.lock().unwrap_or_else(|e| e.into_inner()) = Some(router);
    }

    fn page_of(&self, slot: u32) -> Option<Arc<CdpAccessibility>> {
        self.slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&slot)
            .map(|s| s.page.clone())
    }

    /// The target of the tab in front, if one has been found.
    pub async fn active_target(&self) -> Option<String> {
        let slot = self.front.lock().await.slot?;
        self.slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&slot)
            .map(|s| s.target.clone())
    }

    /// Candidate tabs, most recently active first when the browser says.
    async fn candidates(&self) -> PlatformResult<Vec<String>> {
        match discovery::fetch_list(self.endpoint.addr, LIST_TIMEOUT).await {
            Ok(list) => Ok(list
                .into_iter()
                .filter(|t| is_tab(&t.kind, &t.url))
                .map(|t| t.id)
                .take(CANDIDATES)
                .collect()),
            // Endpoints without HTTP discovery: unordered, so check more.
            Err(_) => Ok(self
                .browser
                .pages()
                .await
                .map_err(map_err)?
                .into_iter()
                .filter(|t| is_tab(&t.kind, &t.url))
                .map(|t| t.target_id)
                .take(UNORDERED_CANDIDATES)
                .collect()),
        }
    }

    /// Attach to `target` to look at it. The attach runs to its end even
    /// if this call is dropped: a session the browser opens for a look
    /// that is gone is detached as soon as it is known.
    async fn probe(&self, target: &str) -> Result<Probe, ClientError> {
        let browser = self.browser.clone();
        let target = target.to_string();
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let attached = browser.attach(&target).await.map(|p| Probe(Some(p)));
            // With nobody waiting, the probe is dropped here (or with the
            // channel), and detaches.
            let _ = tx.send(attached);
        });
        rx.await.map_err(|_| ClientError::Closed)?
    }

    /// The tab in front, attached and with its events flowing.
    async fn front(&self) -> PlatformResult<(u32, Arc<CdpAccessibility>)> {
        let mut front = self.front.lock().await;
        front.tick += 1;
        let tick = front.tick;
        // Still on the same tab: one evaluation.
        if let Some(slot) = front.slot
            && let Some(page) = self.page_of(slot)
            && let Ok(v) = page.page().evaluate(STATE_JS).await
            && v == serde_json::json!([true, true])
        {
            self.touch(slot, tick);
            return Ok((slot, page));
        }
        let ids = self.candidates().await?;
        if ids.is_empty() {
            return Err(PlatformError::NotFound(
                "the browser has no open tabs".into(),
            ));
        }
        // Sessions for the candidates: reuse the attached ones.
        let known: HashMap<String, Arc<CdpAccessibility>> = self
            .slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|s| (s.target.clone(), s.page.clone()))
            .collect();
        // A look stopped from here on (this call dropped, or an error)
        // detaches every session it attached.
        let mut sessions: Vec<Option<Look>> = join_all(ids.iter().map(|id| {
            let known = known.get(id).map(|p| p.page().clone());
            async move {
                match known {
                    Some(p) => Some(Look::Kept(p)),
                    None => self.probe(id).await.ok().map(Look::Probe),
                }
            }
        }))
        .await;
        let states: Vec<(bool, bool)> = join_all(sessions.iter().map(|s| async move {
            let Some(s) = s else { return (false, false) };
            match s.page().evaluate(STATE_JS).await {
                Ok(Value::Array(v)) => (v[0] == true, v.get(1) == Some(&Value::Bool(true))),
                _ => (false, false),
            }
        }))
        .await;
        let chosen = states
            .iter()
            .position(|&(visible, focused)| visible && focused)
            .or_else(|| states.iter().position(|&(visible, _)| visible))
            .or_else(|| sessions.iter().position(Option::is_some))
            .ok_or_else(|| PlatformError::NotFound("no tab could be attached".into()))?;
        // Probe sessions that were not chosen detach as they are dropped.
        let look = sessions[chosen].take().expect("chosen tabs are attached");
        drop(sessions);
        let target = ids[chosen].clone();
        let existing = self
            .slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|(_, s)| s.target == target)
            .map(|(k, s)| (*k, s.page.clone()));
        let (slot, page) = match existing {
            Some(found) => found,
            None => {
                let page = Arc::new(
                    CdpAccessibility::new(look.page().clone(), self.app.clone())
                        .await
                        .map_err(map_err)?,
                );
                front.last_slot += 1;
                let slot = front.last_slot;
                let evicted = {
                    let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
                    slots.insert(
                        slot,
                        Slot {
                            target: target.clone(),
                            page: page.clone(),
                            used: tick,
                        },
                    );
                    let mut evicted = Vec::new();
                    while slots.len() > MAX_SLOTS {
                        let Some((&oldest, _)) = slots
                            .iter()
                            .filter(|(k, _)| **k != slot)
                            .min_by_key(|(_, s)| s.used)
                        else {
                            break;
                        };
                        if let Some(s) = slots.remove(&oldest) {
                            evicted.push(s.page);
                        }
                    }
                    evicted
                };
                // Its slot keeps the session now.
                if let Look::Probe(p) = look {
                    p.keep();
                }
                for p in evicted {
                    p.page().detach_now();
                }
                (slot, page)
            }
        };
        self.touch(slot, tick);
        let router = self
            .router
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let switched = front.slot.is_some_and(|s| s != slot);
        if (front.slot != Some(slot) || front.events.is_none())
            && let Some(router) = router
        {
            front.events = None;
            front.events = Some(page.attach(router.clone()).await?);
            if switched {
                router.cdp_event(ACTIVE_PAGE_CHANGED);
            }
        }
        front.slot = Some(slot);
        Ok((slot, page))
    }

    fn touch(&self, slot: u32, tick: u64) {
        if let Some(s) = self
            .slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&slot)
        {
            s.used = tick;
        }
    }

    /// An element of the tab in `slot`, for the engine.
    fn tag_live(&self, slot: u32, mut e: LiveElement) -> PlatformResult<LiveElement> {
        e.handle = NativeHandle(tag(slot, e.handle.0)?);
        e.identity = tag(slot, e.identity)?;
        let page = self.page_of(slot).and_then(|p| p.viewport());
        e.placed &= page.is_some_and(|vp| self.screen.has(&vp));
        Ok(e)
    }

    /// The tab a handle came from.
    fn tab_of(
        &self,
        h: NativeHandle,
    ) -> PlatformResult<(u32, Arc<CdpAccessibility>, NativeHandle)> {
        let (slot, raw) = untag(h);
        let page = self.page_of(slot).ok_or(PlatformError::ElementGone)?;
        Ok((slot, page, NativeHandle(raw)))
    }

    async fn snap(&self, scope: &ObserveScope) -> PlatformResult<Vec<RawSnapshot>> {
        if let (Some(asked), Some(mine)) = (scope.pid, self.app.pid)
            && asked != mine
        {
            return Err(PlatformError::NotFound(format!(
                "pid {asked} is not this browser (pid {mine})"
            )));
        }
        let (slot, page) = self.front().await?;
        let mut parts = page.snapshot(scope).await?;
        for part in &mut parts {
            for e in &mut part.elements {
                e.handle = NativeHandle(tag(slot, e.handle.0)?);
                e.identity = tag(slot, e.identity)?;
            }
        }
        Ok(parts)
    }
}

impl PlatformAccessibility for BrowserTabs {
    fn name(&self) -> &'static str {
        "cdp"
    }

    fn snapshot<'a>(&'a self, scope: &'a ObserveScope) -> PlatformFuture<'a, Vec<RawSnapshot>> {
        Box::pin(self.snap(scope))
    }

    fn read_live(&self, handle: NativeHandle) -> PlatformFuture<'_, LiveElement> {
        Box::pin(async move {
            let (slot, page, raw) = self.tab_of(handle)?;
            self.tag_live(slot, page.read_live(raw).await?)
        })
    }

    fn perform(&self, handle: NativeHandle, op: ElementOp) -> PlatformFuture<'_, ()> {
        Box::pin(async move {
            let (_, page, raw) = self.tab_of(handle)?;
            page.perform(raw, op).await
        })
    }

    fn range(&self, handle: NativeHandle) -> PlatformFuture<'_, Option<SliderRange>> {
        Box::pin(async move {
            let (_, page, raw) = self.tab_of(handle)?;
            page.range(raw).await
        })
    }

    fn draws_at_once(&self, handle: NativeHandle) -> PlatformFuture<'_, bool> {
        Box::pin(async move {
            let (_, page, raw) = self.tab_of(handle)?;
            page.draws_at_once(raw).await
        })
    }

    fn entry_for<'a>(
        &'a self,
        handle: NativeHandle,
        value: &'a str,
    ) -> PlatformFuture<'a, Option<String>> {
        Box::pin(async move {
            let (_, page, raw) = self.tab_of(handle)?;
            page.entry_for(raw, value).await
        })
    }

    fn focused(&self) -> PlatformFuture<'_, Option<LiveElement>> {
        Box::pin(async move {
            let (slot, page) = self.front().await?;
            page.focused()
                .await?
                .map(|e| self.tag_live(slot, e))
                .transpose()
        })
    }

    fn default_button(
        &self,
        near: Option<NativeHandle>,
        pid: Option<i32>,
    ) -> PlatformFuture<'_, Option<LiveElement>> {
        Box::pin(async move {
            let Some(h) = near else { return Ok(None) };
            let (slot, page, raw) = self.tab_of(h)?;
            page.default_button(Some(raw), pid)
                .await?
                .map(|e| self.tag_live(slot, e))
                .transpose()
        })
    }

    fn press_key(&self, near: Option<NativeHandle>, combo: KeyCombo) -> PlatformFuture<'_, ()> {
        Box::pin(async move {
            match near {
                Some(h) => {
                    let (_, page, raw) = self.tab_of(h)?;
                    page.press_key(Some(raw), combo).await
                }
                None => {
                    let (_, page) = self.front().await?;
                    page.press_key(None, combo).await
                }
            }
        })
    }

    fn holders(&self, handle: NativeHandle) -> PlatformFuture<'_, Vec<Holder>> {
        Box::pin(async move {
            let (slot, page, raw) = self.tab_of(handle)?;
            let mut all = page.holders(raw).await?;
            for h in &mut all {
                h.handle = NativeHandle(tag(slot, h.handle.0)?);
                h.identity = tag(slot, h.identity)?;
            }
            Ok(all)
        })
    }

    fn bring_into_view(&self, handle: NativeHandle, clear: bool) -> PlatformFuture<'_, bool> {
        Box::pin(async move {
            let (_, page, raw) = self.tab_of(handle)?;
            page.bring_into_view(raw, clear).await
        })
    }

    fn clicked_instead(
        &self,
        handle: NativeHandle,
        at: Point,
    ) -> PlatformFuture<'_, Option<String>> {
        Box::pin(async move {
            let (_, page, raw) = self.tab_of(handle)?;
            page.clicked_instead(raw, at).await
        })
    }

    fn hit_test(&self, at: Point) -> PlatformFuture<'_, Option<LiveElement>> {
        Box::pin(async move {
            let (slot, page) = self.front().await?;
            page.hit_test(at)
                .await?
                .map(|e| self.tag_live(slot, e))
                .transpose()
        })
    }

    fn sees_places(&self) -> PlatformFuture<'_, bool> {
        Box::pin(async {
            if self.screen == Screen::Untold {
                return Ok(false);
            }
            let (_, page) = self.front().await?;
            Ok(self.screen.has(&page.current_viewport().await?))
        })
    }

    fn frontmost(&self) -> PlatformFuture<'_, AppContext> {
        Box::pin(async move {
            let (_, page) = self.front().await?;
            page.frontmost().await
        })
    }

    fn navigate<'a>(&'a self, url: &'a str) -> PlatformFuture<'a, Option<AppContext>> {
        Box::pin(async move {
            let (_, page) = self.front().await?;
            page.navigate(url).await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// At 200%, a page counts 1 where Windows and X11 count 2 pixels.
    #[test]
    fn a_page_has_a_place_where_it_counts_as_the_screen_does() {
        let vp = |known, pixels| Viewport {
            origin: Point::new(100.0, 137.0),
            scale: 1.0,
            width: 1200.0,
            height: 813.0,
            known,
            pixels,
            scrolled: Point::default(),
        };
        let on = |s: Screen| [vp(true, 1.0), vp(true, 2.0), vp(false, 1.0)].map(|vp| s.has(&vp));
        assert_eq!(on(Screen::Points), [true, true, false]);
        assert_eq!(on(Screen::Pixels), [true, false, false]);
        assert_eq!(on(Screen::Untold), [false; 3]);
    }

    #[test]
    fn tabs_are_pages_but_not_browser_ui() {
        assert!(is_tab("page", "https://example.com/a"));
        assert!(is_tab("page", "chrome://settings/"));
        assert!(is_tab("page", "about:blank"));
        assert!(!is_tab("page", "chrome://omnibox-popup.top-chrome/"));
        assert!(!is_tab("page", "chrome://tab-search.top-chrome/?x"));
        assert!(!is_tab(
            "page",
            "devtools://devtools/bundled/inspector.html"
        ));
        assert!(!is_tab("service_worker", "https://example.com/sw.js"));
        assert!(!is_tab("iframe", "https://example.com/"));
    }

    use std::collections::HashSet;

    use futures_util::{SinkExt, StreamExt};
    use serde_json::json;
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;
    use tokio_tungstenite::accept_async;
    use tokio_tungstenite::tungstenite::Message;

    /// A browser on loopback with three tabs, scripted. It lists them and
    /// confirms detaches at once; it confirms attaches at once too, or,
    /// with `hold_attach`, when told to `release` them. It never answers
    /// a script. Every command it gets is passed on to `seen`.
    struct Peer {
        endpoint: LocalEndpoint,
        seen: mpsc::UnboundedReceiver<Value>,
        release: mpsc::UnboundedSender<()>,
    }

    async fn peer(hold_attach: bool) -> Peer {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (seen_tx, seen) = mpsc::unbounded_channel();
        let (release, mut released) = mpsc::unbounded_channel::<()>();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            // Later connections (`GET /json/list`) are closed at once: the
            // tabs are listed over the socket instead.
            tokio::spawn(async move {
                while let Ok((s, _)) = listener.accept().await {
                    drop(s);
                }
            });
            let mut ws = accept_async(stream).await.unwrap();
            let mut held: Vec<Value> = Vec::new();
            let mut sessions = 0;
            loop {
                tokio::select! {
                    msg = ws.next() => {
                        let Some(Ok(Message::Text(t))) = msg else { break };
                        let cmd: Value = serde_json::from_str(t.as_str()).unwrap();
                        let id = cmd["id"].clone();
                        let reply = match cmd["method"].as_str().unwrap_or_default() {
                            "Target.getTargets" => {
                                let tab = |n: u32| json!({
                                    "targetId": format!("T{n}"), "type": "page",
                                    "title": format!("Tab {n}"), "url": format!("https://t{n}.example/")
                                });
                                Some(json!({"id": id, "result": {"targetInfos": [tab(1), tab(2), tab(3)]}}))
                            }
                            "Target.attachToTarget" => {
                                sessions += 1;
                                let r = json!({"id": id, "result": {"sessionId": format!("S{sessions}")}});
                                if hold_attach {
                                    held.push(r);
                                    None
                                } else {
                                    Some(r)
                                }
                            }
                            "Runtime.evaluate" => None,
                            _ => Some(json!({"id": id, "result": {}})),
                        };
                        let _ = seen_tx.send(cmd);
                        if let Some(r) = reply {
                            ws.send(Message::text(r.to_string())).await.unwrap();
                        }
                    }
                    Some(()) = released.recv() => {
                        for r in held.drain(..) {
                            ws.send(Message::text(r.to_string())).await.unwrap();
                        }
                    }
                }
            }
        });
        Peer {
            endpoint: LocalEndpoint {
                addr,
                path: "/devtools/browser/test".into(),
            },
            seen,
            release,
        }
    }

    /// Finding the tab in front attaches to each candidate to look at it.
    /// A look stopped part way (a cancelled request, a timeout) leaves
    /// none of those sessions attached: not the ones it was looking
    /// through, nor the ones the browser opened after it had gone.
    #[tokio::test]
    async fn a_stopped_look_for_the_tab_in_front_leaves_no_tab_attached() {
        for hold_attach in [true, false] {
            let mut p = peer(hold_attach).await;
            let browser = Browser::connect(&p.endpoint).await.unwrap();
            let app = AppContext {
                name: "Browser".into(),
                ..AppContext::default()
            };
            let tabs = BrowserTabs::new(browser, p.endpoint.clone(), app);
            // Stopped while it waits: for the attaches, or for the looks.
            let waits_for = if hold_attach {
                "Target.attachToTarget"
            } else {
                "Runtime.evaluate"
            };
            {
                let look = tabs.front();
                tokio::pin!(look);
                let mut asked = 0;
                while asked < 3 {
                    tokio::select! {
                        r = &mut look => panic!("the look ended: {:?}", r.err()),
                        cmd = p.seen.recv() => {
                            if cmd.unwrap()["method"] == waits_for {
                                asked += 1;
                            }
                        }
                    }
                }
            }
            p.release.send(()).unwrap();
            let mut detached = HashSet::new();
            while detached.len() < 3 {
                let cmd = tokio::time::timeout(Duration::from_secs(10), p.seen.recv())
                    .await
                    .unwrap_or_else(|_| {
                        panic!("{waits_for}: still attached after a stop: {detached:?} detached")
                    })
                    .unwrap();
                if cmd["method"] == "Target.detachFromTarget" {
                    detached.insert(cmd["params"]["sessionId"].as_str().unwrap().to_string());
                }
            }
            let all: HashSet<String> = ["S1", "S2", "S3"].map(String::from).into();
            assert_eq!(detached, all, "{waits_for}");
        }
    }

    #[test]
    fn handles_carry_their_tab() {
        let h = tag(3, 1234).unwrap();
        assert_eq!(untag(NativeHandle(h)), (3, 1234));
        assert_ne!(tag(3, 1234).unwrap(), tag(4, 1234).unwrap());
        assert!(tag(1, u64::from(u32::MAX) + 1).is_err());
    }
}

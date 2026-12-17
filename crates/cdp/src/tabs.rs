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

use futures_util::future::join_all;
use opendive_core::events::{ACTIVE_PAGE_CHANGED, EventRouter};
use opendive_core::geometry::Point;
use opendive_core::keys::KeyCombo;
use opendive_core::platform::{
    ElementOp, LiveElement, ObserveScope, PlatformAccessibility, PlatformError, PlatformFuture,
    PlatformResult, StreamHandle,
};
use opendive_core::snapshot::{AppContext, NativeHandle, RawSnapshot};
use serde_json::Value;

use crate::access::CdpAccessibility;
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

/// Every tab of one browser, as one backend that follows the tab in front.
pub struct BrowserTabs {
    browser: Browser,
    endpoint: LocalEndpoint,
    app: AppContext,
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

fn tag_live(slot: u32, mut e: LiveElement) -> PlatformResult<LiveElement> {
    e.handle = NativeHandle(tag(slot, e.handle.0)?);
    e.identity = tag(slot, e.identity)?;
    Ok(e)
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
            router: Mutex::new(None),
            slots: Mutex::new(HashMap::new()),
            front: tokio::sync::Mutex::new(Front::default()),
        }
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
        let sessions: Vec<Option<Page>> = join_all(ids.iter().map(|id| {
            let known = known.get(id).map(|p| p.page().clone());
            async move {
                match known {
                    Some(p) => Some(p),
                    None => self.browser.attach(id).await.ok(),
                }
            }
        }))
        .await;
        let states: Vec<(bool, bool)> = join_all(sessions.iter().map(|p| async move {
            let Some(p) = p else { return (false, false) };
            match p.evaluate(STATE_JS).await {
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
        // Probe sessions that were not chosen and are not kept: detach.
        for (i, p) in sessions.iter().enumerate() {
            if i != chosen
                && let Some(p) = p
                && !known.contains_key(&ids[i])
            {
                let _ = p.detach().await;
            }
        }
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
                let session = sessions[chosen].clone().expect("chosen tabs are attached");
                let page = Arc::new(
                    CdpAccessibility::new(session, self.app.clone())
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
                for p in evicted {
                    let _ = p.page().detach().await;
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
            tag_live(slot, page.read_live(raw).await?)
        })
    }

    fn perform(&self, handle: NativeHandle, op: ElementOp) -> PlatformFuture<'_, ()> {
        Box::pin(async move {
            let (_, page, raw) = self.tab_of(handle)?;
            page.perform(raw, op).await
        })
    }

    fn focused(&self) -> PlatformFuture<'_, Option<LiveElement>> {
        Box::pin(async move {
            let (slot, page) = self.front().await?;
            page.focused().await?.map(|e| tag_live(slot, e)).transpose()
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

    fn hit_test(&self, at: Point) -> PlatformFuture<'_, Option<LiveElement>> {
        Box::pin(async move {
            let (slot, page) = self.front().await?;
            page.hit_test(at)
                .await?
                .map(|e| tag_live(slot, e))
                .transpose()
        })
    }

    fn frontmost(&self) -> PlatformFuture<'_, AppContext> {
        Box::pin(async move {
            let (_, page) = self.front().await?;
            page.frontmost().await
        })
    }

    fn navigate<'a>(&'a self, url: &'a str) -> PlatformFuture<'a, ()> {
        Box::pin(async move {
            let (_, page) = self.front().await?;
            page.navigate(url).await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn handles_carry_their_tab() {
        let h = tag(3, 1234).unwrap();
        assert_eq!(untag(NativeHandle(h)), (3, 1234));
        assert_ne!(tag(3, 1234).unwrap(), tag(4, 1234).unwrap());
        assert!(tag(1, u64::from(u32::MAX) + 1).is_err());
    }
}

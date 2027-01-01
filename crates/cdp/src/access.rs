//! A page's accessibility tree as a [`PlatformAccessibility`] backend.
//!
//! * **Snapshot.** One pipelined round trip fetches Chrome's full
//!   accessibility tree, the layout metrics and the page context. A second
//!   fetches every kept element's box (`DOM.getContentQuads`) and the input
//!   type of text fields. Handles and identities are DOM backend node ids:
//!   a handle names one node for its whole life, never a position.
//! * **Actions.** Actions are background actions in the page. They never
//!   touch the OS pointer or keyboard.
//!   - `Press` is a *trusted* mouse click (`Input.dispatchMouseEvent`). It
//!     is sent only after an in-page hit test shows the element itself
//!     (or its `<label>`) is what a click there would reach. A covered
//!     element is refused, not clicked through.
//!   - `SetValue` and `InsertText` go through `Input.insertText`, which
//!     fires real `beforeinput` / `input` events.
//!   - Keys (Return, Tab, shortcuts) are trusted `Input.dispatchKeyEvent`s
//!     (see [`crate::keys`]), so a headless tab or one behind others
//!     takes them. Reload, back and forward run only if the page leaves
//!     the key alone. Keys for "wherever focus is" go to the page only
//!     while it has focus. The browser's own shortcuts are refused.
//! * **Secure fields.** Chrome reports a password field's value as bullets.
//!   The typed text never crosses the wire (verified by the
//!   `password_never_crosses_the_wire` test). The backend marks such
//!   fields `secure` and drops their value.
//! * **Coordinates.** Frames are global points: CSS pixels relative to the
//!   viewport, mapped by a [`Viewport`]. By default the viewport origin is
//!   estimated from the window geometry the page reports, at 100% zoom, with
//!   all that the browser shows above the page. Where that cannot be so (the
//!   page is zoomed, or a side panel is open), no element has a place
//!   ([`Viewport::known`]): it is acted on in the page, never with the
//!   pointer. A platform layer that knows better calls
//!   [`CdpAccessibility::set_viewport`]. Only the main frame is walked
//!   (out-of-process iframes are other targets).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use deskmage_core::events::EventRouter;
use deskmage_core::firewall::{autocomplete_credential, autocomplete_payment};
use deskmage_core::geometry::{Point, Rect};
use deskmage_core::keys::KeyCombo;
use deskmage_core::platform::{
    ElementOp, Holder, LiveElement, ObserveScope, PlatformAccessibility, PlatformError,
    PlatformFuture, PlatformResult, SliderRange, StreamHandle,
};
use deskmage_core::snapshot::{
    AppContext, ElementSource, NativeHandle, RawElement, RawSnapshot, Role, shorten_value,
};
use futures_util::future::join_all;
use serde_json::{Value, json};

use crate::browser::Page;
use crate::keys::{self, BrowserAction, KeyPlan};
use crate::transport::{ClientError, EventListener, EventStream};

/// Where the page's viewport is on screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    /// Global position (points) of the viewport's top-left corner.
    pub origin: Point,
    /// Points per CSS pixel (page zoom).
    pub scale: f64,
    /// Visible size, CSS pixels.
    pub width: f64,
    pub height: f64,
    /// `origin` and `scale` are so, as far as the page can tell.
    pub known: bool,
    /// Pixels of the screen per CSS pixel (its scale, times the page's zoom).
    pub pixels: f64,
    /// How far the page is scrolled: what of it, in CSS pixels, is at the
    /// viewport's top-left corner.
    pub scrolled: Point,
}

/// Where the page of a browser's window begins: `[screenX, screenY,
/// outerWidth, outerHeight, innerWidth, innerHeight]`. What the browser shows
/// is above the page, which is as wide as the window but for its borders.
/// `false`: this one is not. It is zoomed, or something is beside it or under
/// it (a side panel, the developer tools), and nothing tells where.
fn origin_in([x, y, ow, oh, iw, ih]: [f64; 6]) -> (Point, bool) {
    /// The borders of a window. (Windows counts some that nobody sees, at
    /// its left, its right and its bottom.)
    const BESIDE: f64 = 40.0;
    /// Tabs, the address, the bookmarks, and two messages under these.
    const ABOVE: f64 = 220.0;
    let beside = ow - iw;
    let border = beside.max(0.0) / 2.0;
    let above = oh - ih - border;
    let known = (0.0..=BESIDE).contains(&beside) && (0.0..=ABOVE).contains(&above);
    (Point::new(x + border, y + above.max(0.0)), known)
}

impl Viewport {
    fn to_global(self, r: CssRect) -> Rect {
        Rect::new(
            self.origin.x + r.x * self.scale,
            self.origin.y + r.y * self.scale,
            r.w * self.scale,
            r.h * self.scale,
        )
    }

    /// A global point in viewport CSS pixels, if it is inside the viewport.
    fn to_css(self, p: Point) -> Option<(f64, f64)> {
        let x = (p.x - self.origin.x) / self.scale;
        let y = (p.y - self.origin.y) / self.scale;
        (x >= 0.0 && y >= 0.0 && x < self.width && y < self.height).then_some((x, y))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct CssRect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

/// The most elements one snapshot reports.
const MAX_ELEMENTS: usize = 5000;
/// Remote objects deskmage creates live in this group.
const OBJECT_GROUP: &str = "deskmage";

/// The page context in one expression: title, URL and window geometry.
const CONTEXT_JS: &str = "[document.title, location.href, screenX, screenY, \
     outerWidth, outerHeight, innerWidth, innerHeight, devicePixelRatio]";

/// The deepest focused element (through open shadow roots), or null. Only
/// while the page has keyboard focus: with the address bar focused, keys
/// go there, not to the page's last active element.
const FOCUSED_JS: &str = "(() => { if (!document.hasFocus()) return null; \
     let a = document.activeElement; \
     while (a && a.shadowRoot && a.shadowRoot.activeElement) a = a.shadowRoot.activeElement; \
     return a && a !== document.body && a !== document.documentElement ? a : null; })()";

/// The button that Return in this field presses: its form's default
/// button, which is the first one that submits it. (In text of several
/// lines, Return is a new line.)
const DEFAULT_BUTTON_JS: &str = "function () { \
     const el = this.nodeType === 1 ? this : this.parentElement; \
     if (!el || el.tagName !== 'INPUT' || !el.form) return null; \
     const b = [...el.form.getRootNode().querySelectorAll('button, input')] \
       .find(b => b.form === el.form && (b.type === 'submit' || b.type === 'image')); \
     return b && !b.disabled ? b : null; }";

/// Arms a one-shot look at the next keydown, which says whether the page
/// consumed it (a capture listener keeps the event, whose
/// `defaultPrevented` is final once dispatch is over).
const KEY_PROBE_ARM_JS: &str = "(() => { const k = Symbol.for('deskmage.keydown'); \
    const o = window[k] ??= { f: e => { o.ev = e; } }; o.ev = null; \
    addEventListener('keydown', o.f, true); })()";

/// Disarms it: `true` consumed, `false` not, `null` never seen.
const KEY_PROBE_READ_JS: &str = "(() => { const o = window[Symbol.for('deskmage.keydown')]; \
    if (!o) return null; removeEventListener('keydown', o.f, true); \
    const e = o.ev; o.ev = null; return e ? e.defaultPrevented : null; })()";

/// A function of a node, for [`CdpAccessibility::call_on`]. `el` is the node
/// (of a text: what it is in), `at(x, y)` what a click there goes to, and
/// `gets(hit)` whether that is a click on `el`: on itself, on something in it
/// (what is drawn in its shadow tree is), or on its label. Places are CSS
/// pixels of the viewport.
macro_rules! on_node {
    ($body:literal) => {
        concat!(
            r#"function (...args) {
  const el = this.nodeType === 1 ? this : this.parentElement;
  if (!el || !el.isConnected) return { ok: false, by: 'detached' };
  const at = (x, y) => {
    let hit = document.elementFromPoint(x, y);
    while (hit && hit.shadowRoot) {
      const inner = hit.shadowRoot.elementFromPoint(x, y);
      if (!inner || inner === hit) break;
      hit = inner;
    }
    return hit;
  };
  const holds = (a, n) => {
    for (; n; n = n.assignedSlot || n.parentNode || n.host) if (n === a) return true;
    return false;
  };
  const gets = hit => !!hit && (holds(el, hit) || Array.from(el.labels || []).some(l => holds(l, hit)));
  const name = hit => hit ? '<' + hit.tagName.toLowerCase() + '>' : 'nothing';
"#,
            $body,
            "}"
        )
    };
}

/// Bring the middle of the node into view, clear of what the page keeps at
/// its edges (a bar at the top, say). Returns where it is, `{ok, x, y, by,
/// moved}`, and whether a click there goes to the node, or `by` what.
const PRESS_JS: &str = on_node!(
    r#"
  const box = () => {
    if (this.nodeType === 1) return el.getBoundingClientRect();
    const r = document.createRange(); r.selectNodeContents(this); return r.getBoundingClientRect();
  };
  const vw = window.innerWidth, vh = window.innerHeight;
  const middle = r => [r.left + r.width / 2, r.top + r.height / 2];
  let r = box();
  if (r.width === 0 && r.height === 0) return { ok: false, by: 'not rendered' };
  let [x, y] = middle(r), moved = false;
  if (x < 0 || y < 0 || x >= vw || y >= vh || !gets(at(x, y))) {
    el.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
    const now = box();
    moved = now.left !== r.left || now.top !== r.top;
    [x, y] = middle(now);
    x = Math.min(Math.max(x, 0), vw - 1);
    y = Math.min(Math.max(y, 0), vh - 1);
  }
  const hit = at(x, y), ok = gets(hit);
  return { ok, x, y, moved, by: ok ? '' : 'covered by ' + name(hit) };
"#
);

/// Whether a click at a place (its `args`) goes to the node, or `by` what.
/// What the node itself is in does not lie over it.
const OVER_JS: &str = on_node!(
    r#"
  const hit = at(args[0], args[1]);
  return { ok: gets(hit) || (!!hit && holds(hit, el)), by: name(hit) };
"#
);

/// A function of an element and a value for it. `entry()` is the one that a
/// `<select>` has for that: the one of that name, or else the one that has it
/// as its value in the page, which nobody sees. `name(it)` is its name.
macro_rules! for_a_value {
    ($body:literal) => {
        concat!(
            r#"function (v) {
  const el = this;
  const name = o => (o.label || o.text).trim();
  const entry = () => {
    const all = Array.from(el.options), want = v.trim(), small = want.toLowerCase();
    const named = is => all.find(o => is(o.label.trim()) || is(o.text.trim()));
    return named(n => n === want) || named(n => n.toLowerCase() === small) || all.find(o => o.value === v);
  };
"#,
            $body,
            "}"
        )
    };
}

/// The name of the entry that [`SET_VALUE_JS`] would pick.
const ENTRY_JS: &str = for_a_value!(
    r#"
  const it = el instanceof HTMLSelectElement && entry();
  return it ? name(it) : null;
"#
);

/// How far a slider goes and where it stands: the browser's, or one that the
/// page made by itself and tells of.
const RANGE_JS: &str = r#"function () {
  const el = this;
  const number = (s, or) => s === null || s.trim() === '' || isNaN(s) ? or : +s;
  if (el instanceof HTMLInputElement && el.type === 'range') {
    const from = number(el.min, 0);
    return [from, Math.max(from, number(el.max, 100)), number(el.value, null)];
  }
  const told = a => el.getAttribute('aria-value' + a);
  return [number(told('min'), 0), number(told('max'), 100), number(told('now'), null)];
}"#;

/// Prepare a value change: pick a `<select>` option outright, or set what is
/// written in parts or drawn (a date, a colour), or else focus the field and
/// select its contents for the text that follows.
const SET_VALUE_JS: &str = for_a_value!(
    r#"
  if (el instanceof HTMLSelectElement) {
    const opt = entry();
    if (!opt) return { mode: 'none', has: Array.from(el.options, name) };
    el.focus();
    el.value = opt.value;
    el.dispatchEvent(new Event('input', { bubbles: true }));
    el.dispatchEvent(new Event('change', { bubbles: true }));
    return { mode: 'done' };
  }
  if (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement) {
    if (el.disabled || el.readOnly) return { mode: 'error', detail: 'not editable' };
    const parts = ['date', 'month', 'week', 'time', 'datetime-local', 'color', 'range'];
    if (parts.includes(el.type)) {
      const was = el.value;
      // Past the page's own tracking of it, which would take it for no change.
      const set = x => Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(el, x);
      const to = v.trim();
      el.focus();
      set(to);
      // What is no such value is left out, or a default comes in its place.
      const fits = el.type === 'range' ? to !== '' && !isNaN(to)
        : el.type === 'color' ? el.value === to.toLowerCase()
        : to === '' || el.value !== '';
      if (!fits) {
        set(was);
        return { mode: 'takes', type: el.type };
      }
      if (el.value !== was) {
        el.dispatchEvent(new Event('input', { bubbles: true }));
        el.dispatchEvent(new Event('change', { bubbles: true }));
      }
      return { mode: 'done' };
    }
    el.focus();
    el.select();
    return { mode: v === '' ? 'clear' : 'insert' };
  }
  if (el.isContentEditable) {
    el.focus();
    const r = document.createRange(); r.selectNodeContents(el);
    const s = getSelection(); s.removeAllRanges(); s.addRange(r);
    return { mode: v === '' ? 'clear' : 'insert' };
  }
  return { mode: 'error', detail: 'not editable' };
"#
);

fn gone(message: &str) -> bool {
    [
        "No node with given id",
        "Could not find node",
        "No node found",
        "Node is detached",
        "Cannot find context with specified id",
    ]
    .iter()
    .any(|m| message.contains(m))
}

fn map_err(e: ClientError) -> PlatformError {
    match e {
        ClientError::Cdp(c) if gone(&c.message) => PlatformError::ElementGone,
        ClientError::Cdp(c) => PlatformError::Backend(format!("CDP: {}", c.message)),
        ClientError::Timeout { what, ms } => PlatformError::Timeout(format!("{what} ({ms} ms)")),
        other => PlatformError::Backend(format!("DevTools: {other}")),
    }
}

fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn ax_str(v: &Value) -> Option<String> {
    match &v["value"] {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// One node of Chrome's accessibility tree.
#[derive(Clone, Debug)]
struct AxNode {
    id: String,
    parent: Option<String>,
    children: Vec<String>,
    ignored: bool,
    role: String,
    name: String,
    value: Option<String>,
    props: HashMap<String, Value>,
    backend: Option<u64>,
}

impl AxNode {
    fn parse(v: &Value) -> Option<AxNode> {
        let props = v["properties"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|p| {
                        Some((p["name"].as_str()?.to_string(), p["value"]["value"].clone()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(AxNode {
            id: v["nodeId"].as_str()?.to_string(),
            parent: v["parentId"].as_str().map(str::to_string),
            children: v["childIds"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|c| c.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
            ignored: v["ignored"].as_bool().unwrap_or(false),
            role: v["role"]["value"].as_str().unwrap_or_default().to_string(),
            name: norm(v["name"]["value"].as_str().unwrap_or_default()),
            value: ax_str(&v["value"]).map(shorten_value),
            props,
            backend: v["backendDOMNodeId"].as_u64(),
        })
    }

    fn prop_true(&self, name: &str) -> bool {
        matches!(self.props.get(name), Some(Value::Bool(true)))
            || matches!(self.props.get(name), Some(Value::String(s)) if s == "true")
    }

    fn checked(&self) -> Option<String> {
        match self.props.get("checked")? {
            Value::String(s) => Some(s.clone()),
            Value::Bool(b) => Some(b.to_string()),
            _ => None,
        }
    }

    /// Roles whose subtree is the control's own rendering (a text field's
    /// inner editor and its copy of the value).
    fn is_text_control(&self) -> bool {
        matches!(
            self.role.as_str(),
            "textbox" | "searchbox" | "combobox" | "spinbutton"
        )
    }

    /// Structural noise: kept out of snapshots, children kept.
    fn is_noise(&self) -> bool {
        match self.role.as_str() {
            "none" | "presentation" | "InlineTextBox" | "LineBreak" | "ListMarker" => true,
            "generic" | "LabelText" | "paragraph" | "div" | "section" => self.name.is_empty(),
            _ => false,
        }
    }
}

/// The DOM facts deskmage reads about an input (never its value).
#[derive(Clone, Debug, Default)]
struct DomFacts {
    input_type: Option<String>,
    autocomplete: Option<String>,
}

impl DomFacts {
    fn parse(described: &Value) -> DomFacts {
        let node = &described["node"];
        let mut f = DomFacts::default();
        let is_input = node["nodeName"].as_str() == Some("INPUT");
        if let Some(a) = node["attributes"].as_array() {
            for pair in a.chunks(2) {
                if let [Value::String(k), Value::String(v)] = pair {
                    match k.as_str() {
                        "type" if is_input => f.input_type = Some(v.to_ascii_lowercase()),
                        "autocomplete" => f.autocomplete = Some(v.to_ascii_lowercase()),
                        _ => {}
                    }
                }
            }
            if is_input && f.input_type.is_none() {
                f.input_type = Some("text".into());
            }
        }
        f
    }

    /// A field whose value is never read or shown: a password, or one the
    /// page marks as holding a one-time code or card details.
    fn secure(&self) -> bool {
        self.input_type.as_deref() == Some("password")
            || self
                .autocomplete
                .as_deref()
                .is_some_and(|a| autocomplete_credential(a) || autocomplete_payment(a))
    }
}

fn role_of(node: &AxNode, secure: bool) -> Role {
    if secure {
        return Role::SecureTextField;
    }
    Role::from_aria(&node.role)
}

fn value_of(node: &AxNode, secure: bool) -> Option<String> {
    if secure {
        return None;
    }
    node.checked().or_else(|| node.value.clone())
}

fn quads_rect(v: &Value) -> Option<CssRect> {
    let quads = v["quads"].as_array()?;
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for q in quads {
        let pts: Vec<f64> = q.as_array()?.iter().filter_map(Value::as_f64).collect();
        for p in pts.chunks(2) {
            if let [x, y] = p {
                x0 = x0.min(*x);
                y0 = y0.min(*y);
                x1 = x1.max(*x);
                y1 = y1.max(*y);
            }
        }
    }
    (x1 > x0 && y1 > y0).then_some(CssRect {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
    })
}

/// The page context: title, URL and window geometry.
struct PageContext {
    title: String,
    url: String,
    window: [f64; 6],
    pixels: f64,
}

impl PageContext {
    fn parse(v: &Value) -> PageContext {
        let a = v.as_array().cloned().unwrap_or_default();
        let s = |i: usize| {
            a.get(i)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let n = |i: usize| a.get(i).and_then(Value::as_f64).unwrap_or(0.0);
        PageContext {
            title: s(0),
            url: s(1),
            window: [n(2), n(3), n(4), n(5), n(6), n(7)],
            pixels: n(8),
        }
    }
}

/// The page backend.
pub struct CdpAccessibility {
    page: Page,
    app: AppContext,
    viewport: Mutex<Option<Viewport>>,
    pinned: Mutex<Option<(Point, f64)>>,
}

impl std::fmt::Debug for CdpAccessibility {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CdpAccessibility")
            .field("target", &self.page.target_id())
            .finish_non_exhaustive()
    }
}

impl CdpAccessibility {
    /// Drive `page`; `app` names the browser (name, bundle id, pid). The
    /// page's domains are enabled before this returns.
    pub async fn new(page: Page, app: AppContext) -> Result<Self, ClientError> {
        page.enable().await?;
        Ok(Self {
            page,
            app,
            viewport: Mutex::new(None),
            pinned: Mutex::new(None),
        })
    }

    pub fn page(&self) -> &Page {
        &self.page
    }

    /// Pin the viewport's global origin and zoom (points per CSS pixel),
    /// e.g. from the OS accessibility frame of the browser's web area.
    pub fn set_viewport(&self, origin: Point, scale: f64) {
        *self.pinned.lock().unwrap_or_else(|e| e.into_inner()) = Some((origin, scale));
    }

    /// The viewport as of the last snapshot or lookup. A window can be moved
    /// at any time, and a page scrolled.
    pub fn viewport(&self) -> Option<Viewport> {
        *self.viewport.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Forward the page's DOM and navigation events to `router` (they
    /// invalidate CDP tokens and satisfy change waits). Every node is
    /// requested first, so structural mutation events flow from the moment
    /// this returns.
    ///
    /// The router hears each event on the connection's reader, before any
    /// reply that came after it. An event the page sent before a read is
    /// therefore applied before that read's reply: it can invalidate the
    /// snapshot before, never the one made from the read, which already
    /// shows its change. (Forwarded by a task instead, a navigation's
    /// `DOM.documentUpdated` could land, under load, after the snapshot
    /// taken once the navigation had finished.)
    pub async fn attach(&self, router: Arc<EventRouter>) -> PlatformResult<StreamHandle> {
        let listener = route_events(&self.page, router);
        let events = self.page.events();
        self.request_document().await.map_err(map_err)?;
        let task = tokio::spawn(keep_document(self.page.clone(), events));
        Ok(StreamHandle::new(move || {
            task.abort();
            drop(listener);
        }))
    }

    async fn request_document(&self) -> Result<(), ClientError> {
        self.page
            .call("DOM.getDocument", whole_document())
            .await
            .map(drop)
    }

    fn context_call(&self) -> impl std::future::Future<Output = Result<Value, ClientError>> + '_ {
        self.page.call(
            "Runtime.evaluate",
            json!({ "expression": CONTEXT_JS, "returnByValue": true }),
        )
    }

    fn app_context(&self, ctx: &PageContext) -> AppContext {
        AppContext {
            window_title: Some(ctx.title.clone()),
            url: Some(ctx.url.clone()),
            ..self.app.clone()
        }
    }

    /// Work out (and remember) where the viewport is.
    fn update_viewport(&self, metrics: &Value, ctx: &PageContext) -> Viewport {
        let css = &metrics["cssVisualViewport"];
        let width = css["clientWidth"].as_f64().unwrap_or(0.0);
        let height = css["clientHeight"].as_f64().unwrap_or(0.0);
        let pinned = *self.pinned.lock().unwrap_or_else(|e| e.into_inner());
        let ((origin, known), scale) = match pinned {
            Some((origin, scale)) => ((origin, true), scale),
            None => (origin_in(ctx.window), 1.0),
        };
        // Two fingers on a trackpad make it larger, and its window tells
        // nothing of that.
        let pinched = css["scale"]
            .as_f64()
            .is_some_and(|k| (k - 1.0).abs() > 0.01);
        let at = |k: &str| css[k].as_f64().unwrap_or(0.0);
        let vp = Viewport {
            origin,
            scale,
            width,
            height,
            known: known && !pinched,
            pixels: ctx.pixels,
            scrolled: Point::new(at("pageX"), at("pageY")),
        };
        *self.viewport.lock().unwrap_or_else(|e| e.into_inner()) = Some(vp);
        vp
    }

    /// Where the viewport is now.
    pub(crate) async fn current_viewport(&self) -> PlatformResult<Viewport> {
        let (metrics, ctx) = tokio::join!(
            self.page.call("Page.getLayoutMetrics", json!({})),
            self.context_call()
        );
        let ctx = PageContext::parse(&ctx.map_err(map_err)?["result"]["value"]);
        Ok(self.update_viewport(&metrics.map_err(map_err)?, &ctx))
    }

    async fn snap(&self, scope: &ObserveScope) -> PlatformResult<RawSnapshot> {
        if let (Some(asked), Some(mine)) = (scope.pid, self.app.pid)
            && asked != mine
        {
            return Err(PlatformError::NotFound(format!(
                "pid {asked} is not this browser (pid {mine})"
            )));
        }
        let (tree, metrics, ctx) = tokio::join!(
            self.page.call("Accessibility.getFullAXTree", json!({})),
            self.page.call("Page.getLayoutMetrics", json!({})),
            self.context_call(),
        );
        let tree = tree.map_err(map_err)?;
        let ctx = PageContext::parse(&ctx.map_err(map_err)?["result"]["value"]);
        let vp = self.update_viewport(&metrics.map_err(map_err)?, &ctx);

        let nodes: Vec<AxNode> = tree["nodes"]
            .as_array()
            .map(|a| a.iter().filter_map(AxNode::parse).collect())
            .unwrap_or_default();
        let by_id: HashMap<&str, &AxNode> = nodes.iter().map(|n| (n.id.as_str(), n)).collect();
        let Some(root) = nodes
            .iter()
            .find(|n| n.parent.as_deref().is_none_or(|p| !by_id.contains_key(p)))
        else {
            return Err(PlatformError::Backend("empty accessibility tree".into()));
        };

        // Depth-first, keeping meaningful nodes; each kept node remembers
        // its nearest kept ancestor.
        let max_depth = scope.max_depth.unwrap_or(u32::MAX);
        let mut kept: Vec<(&AxNode, Option<usize>)> = Vec::new();
        let mut stack: Vec<(&AxNode, Option<usize>, u32)> = vec![(root, None, 0)];
        while let Some((node, parent, depth)) = stack.pop() {
            if kept.len() >= MAX_ELEMENTS {
                break;
            }
            let duplicate_text =
                node.role == "StaticText" && parent.is_some_and(|p| kept[p].0.name == node.name);
            let keep = !node.ignored && !node.is_noise() && !duplicate_text;
            let here = if keep {
                kept.push((node, parent));
                Some(kept.len() - 1)
            } else {
                parent
            };
            if (keep && node.is_text_control()) || depth >= max_depth {
                continue;
            }
            for c in node.children.iter().rev() {
                if let Some(child) = by_id.get(c.as_str()) {
                    stack.push((child, here, depth + 1));
                }
            }
        }

        // Boxes for everything but the page itself; input facts for fields.
        let boxes = join_all(kept.iter().map(|(n, _)| async move {
            match (n.role.as_str(), n.backend) {
                ("RootWebArea", _) | (_, None) => None,
                (_, Some(b)) => self
                    .page
                    .call("DOM.getContentQuads", json!({ "backendNodeId": b }))
                    .await
                    .ok()
                    .and_then(|v| quads_rect(&v)),
            }
        }));
        let facts = join_all(kept.iter().map(|(n, _)| async move {
            match n.backend {
                Some(b) if n.is_text_control() => self
                    .page
                    .call("DOM.describeNode", json!({ "backendNodeId": b }))
                    .await
                    .ok()
                    .map(|v| DomFacts::parse(&v))
                    .unwrap_or_default(),
                _ => DomFacts::default(),
            }
        }));
        let (boxes, facts) = tokio::join!(boxes, facts);

        let page_rect = CssRect {
            x: 0.0,
            y: 0.0,
            w: vp.width,
            h: vp.height,
        };
        let mut index: Vec<Option<u32>> = Vec::with_capacity(kept.len());
        let mut elements = Vec::with_capacity(kept.len());
        for (i, (node, parent)) in kept.iter().enumerate() {
            let is_page = node.role == "RootWebArea";
            let rect = if is_page { Some(page_rect) } else { boxes[i] };
            // Unrendered (no box): not part of what the page shows.
            let parent_index = parent.and_then(|p| index[p]);
            let Some(rect) = rect.filter(|_| node.backend.is_some()) else {
                index.push(parent_index);
                continue;
            };
            if scope.visible_only && !is_page && (rect.w <= 0.0 || rect.h <= 0.0) {
                index.push(parent_index);
                continue;
            }
            let backend = node.backend.expect("filtered above");
            let secure = facts[i].secure();
            index.push(Some(elements.len() as u32));
            elements.push(RawElement {
                handle: NativeHandle(backend),
                identity: backend,
                role: if is_page {
                    Role::WebArea
                } else {
                    role_of(node, secure)
                },
                label: if is_page && node.name.is_empty() {
                    ctx.title.clone()
                } else {
                    node.name.clone()
                },
                value: value_of(node, secure),
                frame: vp.to_global(rect),
                enabled: !node.prop_true("disabled"),
                focused: node.prop_true("focused"),
                selected: node.prop_true("selected"),
                secure,
                parent: parent_index,
            });
        }
        Ok(RawSnapshot {
            source: ElementSource::Cdp,
            app: self.app_context(&ctx),
            elements,
        })
    }

    async fn live(&self, backend: u64) -> PlatformResult<LiveElement> {
        let (nodes, quads, described, ctx, vp) = tokio::join!(
            self.around(backend),
            self.page
                .call("DOM.getContentQuads", json!({ "backendNodeId": backend })),
            self.page
                .call("DOM.describeNode", json!({ "backendNodeId": backend })),
            self.context_call(),
            self.current_viewport(),
        );
        let described = described.map_err(map_err)?;
        let nodes = nodes?;
        let ctx = PageContext::parse(&ctx.map_err(map_err)?["result"]["value"]);
        let vp = vp?;
        let node = nodes
            .iter()
            .find(|n| n.backend == Some(backend))
            .ok_or(PlatformError::ElementGone)?;
        // A removed node lives on in memory (its id still resolves), but
        // accessibility reports it as an orphan; so may a hidden one. Ask
        // the page which it is.
        if node.ignored
            && node.parent.is_none()
            && node.role != "RootWebArea"
            && !self.connected(backend).await?
        {
            return Err(PlatformError::ElementGone);
        }
        let by_id: HashMap<&str, &AxNode> = nodes.iter().map(|n| (n.id.as_str(), n)).collect();
        // The nearest named ancestor (a dialog, form, group…), not the page.
        let mut parent_label = None;
        let mut up = node.parent.as_deref();
        while let Some(p) = up.and_then(|id| by_id.get(id)) {
            if p.role == "RootWebArea" {
                break;
            }
            if !p.ignored && !p.name.is_empty() {
                parent_label = Some(p.name.clone());
                break;
            }
            up = p.parent.as_deref();
        }
        let facts = DomFacts::parse(&described);
        let secure = facts.secure();
        let is_page = node.role == "RootWebArea";
        let rect = if is_page {
            Some(CssRect {
                x: 0.0,
                y: 0.0,
                w: vp.width,
                h: vp.height,
            })
        } else {
            quads.ok().and_then(|v| quads_rect(&v))
        };
        Ok(LiveElement {
            role: if is_page {
                Role::WebArea
            } else {
                role_of(node, secure)
            },
            label: if is_page && node.name.is_empty() {
                ctx.title.clone()
            } else {
                node.name.clone()
            },
            value: value_of(node, secure),
            frame: vp.to_global(rect.unwrap_or_default()),
            placed: vp.known,
            enabled: !node.prop_true("disabled"),
            focused: node.prop_true("focused"),
            secure,
            parent_label,
            autocomplete: facts.autocomplete,
            input_type: facts.input_type,
            by_keys: false,
            identity: backend,
            handle: NativeHandle(backend),
            app: self.app_context(&ctx),
        })
    }

    /// The accessibility nodes around `backend`'s: what holds it, up to the
    /// page, and what is next to it and in it.
    async fn around(&self, backend: u64) -> PlatformResult<Vec<AxNode>> {
        let ax = self
            .page
            .call(
                "Accessibility.getPartialAXTree",
                json!({ "backendNodeId": backend, "fetchRelatives": true }),
            )
            .await
            .map_err(map_err)?;
        let nodes = ax["nodes"].as_array().into_iter().flatten();
        Ok(nodes.filter_map(AxNode::parse).collect())
    }

    /// `backend`'s node, then what holds it: what accessibility tells of.
    async fn holders_of(&self, backend: u64) -> PlatformResult<Vec<Holder>> {
        let all = holders_in(&self.around(backend).await?, backend);
        // A removed node lives on in memory, and nothing holds it.
        match all.last().is_some_and(|h| h.role == Role::WebArea) {
            true => Ok(all),
            false => Err(PlatformError::ElementGone),
        }
    }

    /// Whether the node is still part of its document.
    async fn connected(&self, backend: u64) -> PlatformResult<bool> {
        let object = self.resolve(backend).await?;
        let r = self
            .call_on(
                &object,
                "function () { return this.isConnected; }",
                Vec::new(),
            )
            .await;
        self.release(object);
        Ok(r? == Value::Bool(true))
    }

    async fn resolve(&self, backend: u64) -> PlatformResult<String> {
        let r = self
            .page
            .call(
                "DOM.resolveNode",
                json!({ "backendNodeId": backend, "objectGroup": OBJECT_GROUP }),
            )
            .await
            .map_err(map_err)?;
        r["object"]["objectId"]
            .as_str()
            .map(str::to_string)
            .ok_or(PlatformError::ElementGone)
    }

    /// Call `function` on the remote object; its return value as JSON.
    async fn call_on(
        &self,
        object: &str,
        function: &str,
        args: Vec<Value>,
    ) -> PlatformResult<Value> {
        let r = self
            .page
            .call(
                "Runtime.callFunctionOn",
                json!({
                    "objectId": object,
                    "functionDeclaration": function,
                    "arguments": args.into_iter().map(|v| json!({ "value": v })).collect::<Vec<_>>(),
                    "returnByValue": true,
                }),
            )
            .await
            .map_err(map_err)?;
        if let Some(ex) = r.get("exceptionDetails") {
            return Err(PlatformError::Backend(format!(
                "page script: {}",
                ex["exception"]["description"]
                    .as_str()
                    .unwrap_or("exception")
            )));
        }
        Ok(r["result"]["value"].clone())
    }

    fn release(&self, object: String) {
        let page = self.page.clone();
        tokio::spawn(async move {
            let _ = page
                .call("Runtime.releaseObject", json!({ "objectId": object }))
                .await;
        });
    }

    async fn mouse(&self, events: &[Value]) -> PlatformResult<()> {
        // Pipelined; the page handles them in order.
        let results = join_all(
            events
                .iter()
                .map(|e| self.page.call("Input.dispatchMouseEvent", e.clone())),
        )
        .await;
        results
            .into_iter()
            .try_for_each(|r| r.map(drop))
            .map_err(map_err)
    }

    /// Click the element, `clicks` times in a row.
    async fn click(&self, backend: u64, button: &str, clicks: u32) -> PlatformResult<()> {
        let object = self.resolve(backend).await?;
        let r = self.call_on(&object, PRESS_JS, Vec::new()).await;
        self.release(object);
        let r = r?;
        if r["ok"] != true {
            let reason = r["by"].as_str().unwrap_or("unreachable");
            return Err(PlatformError::Backend(format!(
                "refusing to click: the element is {reason}"
            )));
        }
        let (x, y) = (
            r["x"].as_f64().unwrap_or(0.0),
            r["y"].as_f64().unwrap_or(0.0),
        );
        let held = if button == "right" { 2 } else { 1 };
        let mut events = vec![json!({ "type": "mouseMoved", "x": x, "y": y })];
        for n in 1..=clicks {
            for (kind, buttons) in [("mousePressed", held), ("mouseReleased", 0)] {
                events.push(json!({ "type": kind, "x": x, "y": y, "button": button,
                                    "buttons": buttons, "clickCount": n }));
            }
        }
        self.mouse(&events).await
    }

    /// Bring the element into view. Has it moved?
    async fn show_node(&self, backend: u64) -> PlatformResult<bool> {
        let object = self.resolve(backend).await?;
        let r = self.call_on(&object, PRESS_JS, Vec::new()).await;
        self.release(object);
        Ok(r?["moved"] == true)
    }

    /// What gets a click at `at` instead of the element, if something does.
    async fn over(&self, backend: u64, at: Point) -> PlatformResult<Option<String>> {
        let Some((x, y)) = self.current_viewport().await?.to_css(at) else {
            return Ok(Some("what is around the page".into()));
        };
        let object = self.resolve(backend).await?;
        let r = self
            .call_on(&object, OVER_JS, vec![json!(x), json!(y)])
            .await;
        self.release(object);
        let r = r?;
        Ok((r["ok"] != true).then(|| {
            let by = r["by"].as_str().unwrap_or_default();
            format!("another part of the page ({by})")
        }))
    }

    async fn insert_text(&self, text: &str) -> PlatformResult<()> {
        self.page
            .call("Input.insertText", json!({ "text": text }))
            .await
            .map(drop)
            .map_err(map_err)
    }

    /// Ask the page something about an element, with a function of it.
    async fn ask(&self, backend: u64, function: &str, args: Vec<Value>) -> PlatformResult<Value> {
        let object = self.resolve(backend).await?;
        let r = self.call_on(&object, function, args).await;
        self.release(object);
        r
    }

    async fn range_of(&self, backend: u64) -> PlatformResult<Option<SliderRange>> {
        let r = self.ask(backend, RANGE_JS, Vec::new()).await?;
        let range = |r: &Value| {
            Some(SliderRange {
                from: r[0].as_f64()?,
                to: r[1].as_f64()?,
                at: r[2].as_f64(),
            })
        };
        Ok(range(&r))
    }

    async fn set_value(&self, backend: u64, value: &str) -> PlatformResult<()> {
        let object = self.resolve(backend).await?;
        let r = self
            .call_on(&object, SET_VALUE_JS, vec![json!(value)])
            .await;
        self.release(object);
        let r = r?;
        match r["mode"].as_str() {
            Some("done") => Ok(()),
            Some("takes") => {
                let takes = match r["type"].as_str() {
                    Some("date") => "a date, as in 2027-01-31",
                    Some("month") => "a month, as in 2027-01",
                    Some("week") => "a week, as in 2027-W05",
                    Some("time") => "a time, as in 14:30",
                    Some("color") => "a color, as in #1d5fd6",
                    Some("range") => "a number",
                    _ => "a day and a time, as in 2027-01-31 14:30",
                };
                Err(PlatformError::NotTaken(format!("this takes {takes}")))
            }
            Some("none") => {
                let has = r["has"].as_array().into_iter().flatten();
                Err(PlatformError::NoSuchChoice {
                    value: value.into(),
                    choices: has.filter_map(|c| c.as_str().map(str::to_string)).collect(),
                })
            }
            Some("insert") => self.insert_text(value).await,
            Some("clear") => {
                // A trusted Backspace deletes the selected contents.
                let key = |t: &str| {
                    json!({ "type": t, "key": "Backspace", "code": "Backspace",
                            "windowsVirtualKeyCode": 8 })
                };
                let (a, b) = tokio::join!(
                    self.page.call("Input.dispatchKeyEvent", key("keyDown")),
                    self.page.call("Input.dispatchKeyEvent", key("keyUp")),
                );
                a.and(b).map(drop).map_err(map_err)
            }
            _ => Err(PlatformError::Unsupported(format!(
                "set_value: {}",
                r["detail"].as_str().unwrap_or("not editable")
            ))),
        }
    }

    async fn send_key(&self, near: Option<u64>, combo: KeyCombo) -> PlatformResult<()> {
        let (events, unhandled) = match keys::plan(&combo, cfg!(target_os = "macos")) {
            KeyPlan::Page { events, unhandled } => (events, unhandled),
            KeyPlan::BrowserOnly => {
                return Err(PlatformError::unsupported(format!(
                    "{combo} is the browser's own shortcut, which pages never receive"
                )));
            }
            KeyPlan::Unmappable => {
                return Err(PlatformError::unsupported(format!(
                    "{combo} has no key a page can receive"
                )));
            }
        };
        match near {
            Some(b) => {
                self.page
                    .call("DOM.focus", json!({ "backendNodeId": b }))
                    .await
                    .map_err(map_err)?;
            }
            // Wherever focus is: in this page only if the page has it (not
            // the address bar, another tab or another app).
            None => {
                let focused = self
                    .page
                    .evaluate("document.hasFocus()")
                    .await
                    .map_err(map_err)?;
                if focused != json!(true) {
                    return Err(PlatformError::unsupported(
                        "the page does not have keyboard focus",
                    ));
                }
            }
        }
        if unhandled.is_some() {
            self.page
                .evaluate(KEY_PROBE_ARM_JS)
                .await
                .map_err(map_err)?;
        }
        // Pipelined: every event is on the wire before the first reply is
        // awaited, so a step cancelled midway cannot leave a modifier
        // held down in the page.
        let sent = join_all(
            events
                .into_iter()
                .map(|e| self.page.call("Input.dispatchKeyEvent", e)),
        )
        .await;
        sent.into_iter()
            .try_for_each(|r| r.map(drop))
            .map_err(map_err)?;
        let Some(action) = unhandled else {
            return Ok(());
        };
        // Each reply came after the page's handlers ran. Consumed, or
        // unseen (it went into a frame, or the page went away): done.
        let probe = self
            .page
            .evaluate(KEY_PROBE_READ_JS)
            .await
            .map_err(map_err)?;
        if probe != json!(false) {
            return Ok(());
        }
        match action {
            BrowserAction::Reload => self
                .page
                .call("Page.reload", json!({}))
                .await
                .map(drop)
                .map_err(map_err)?,
            BrowserAction::Back => self.go_history(-1).await?,
            BrowserAction::Forward => self.go_history(1).await?,
        }
        Ok(())
    }

    /// One step through the tab's history; at either end, nothing (as in
    /// the browser).
    async fn go_history(&self, delta: i64) -> PlatformResult<()> {
        let h = self
            .page
            .call("Page.getNavigationHistory", json!({}))
            .await
            .map_err(map_err)?;
        let at = h["currentIndex"].as_i64().unwrap_or(-1) + delta;
        let entry = usize::try_from(at).ok().and_then(|i| h["entries"].get(i));
        let Some(id) = entry.and_then(|e| e["id"].as_i64()) else {
            return Ok(());
        };
        self.page
            .call("Page.navigateToHistoryEntry", json!({ "entryId": id }))
            .await
            .map(drop)
            .map_err(map_err)
    }

    async fn op(&self, backend: u64, op: ElementOp) -> PlatformResult<()> {
        match op {
            ElementOp::Press => self.click(backend, "left", 1).await,
            ElementOp::Open => self.click(backend, "left", 2).await,
            ElementOp::ShowMenu => self.click(backend, "right", 1).await,
            ElementOp::Focus => self
                .page
                .call("DOM.focus", json!({ "backendNodeId": backend }))
                .await
                .map(drop)
                .map_err(map_err),
            ElementOp::SetValue(v) => self.set_value(backend, &v).await,
            ElementOp::InsertText(t) => {
                self.page
                    .call("DOM.focus", json!({ "backendNodeId": backend }))
                    .await
                    .map_err(map_err)?;
                self.insert_text(&t).await
            }
            ElementOp::ScrollBy { dx, dy } => {
                let q = self
                    .page
                    .call("DOM.getContentQuads", json!({ "backendNodeId": backend }))
                    .await
                    .map_err(map_err)?;
                let vp = self.current_viewport().await?;
                let r = quads_rect(&q).ok_or_else(|| {
                    PlatformError::Backend("scroll: the element is not rendered".into())
                })?;
                let x = (r.x + r.w / 2.0).clamp(0.0, (vp.width - 1.0).max(0.0));
                let y = (r.y + r.h / 2.0).clamp(0.0, (vp.height - 1.0).max(0.0));
                self.mouse(&[json!({ "type": "mouseWheel", "x": x, "y": y,
                                     "deltaX": dx, "deltaY": dy })])
                    .await
            }
            ElementOp::Raise => self
                .page
                .call("Page.bringToFront", json!({}))
                .await
                .map(drop)
                .map_err(map_err),
        }
    }

    async fn focused_element(&self) -> PlatformResult<Option<LiveElement>> {
        let r = self
            .page
            .call(
                "Runtime.evaluate",
                json!({ "expression": FOCUSED_JS, "objectGroup": OBJECT_GROUP }),
            )
            .await
            .map_err(map_err)?;
        self.element_in(&r).await
    }

    async fn default_button_for(&self, near: u64) -> PlatformResult<Option<LiveElement>> {
        let object = self.resolve(near).await?;
        let r = self
            .page
            .call(
                "Runtime.callFunctionOn",
                json!({
                    "objectId": object,
                    "functionDeclaration": DEFAULT_BUTTON_JS,
                    "objectGroup": OBJECT_GROUP,
                }),
            )
            .await;
        self.release(object);
        self.element_in(&r.map_err(map_err)?).await
    }

    /// The element that a script in the page returned, if it did.
    async fn element_in(&self, reply: &Value) -> PlatformResult<Option<LiveElement>> {
        let Some(object) = reply["result"]["objectId"].as_str().map(str::to_string) else {
            return Ok(None);
        };
        let d = self
            .page
            .call("DOM.describeNode", json!({ "objectId": object }))
            .await;
        self.release(object);
        let backend = d.map_err(map_err)?["node"]["backendNodeId"]
            .as_u64()
            .ok_or(PlatformError::ElementGone)?;
        self.live(backend).await.map(Some)
    }

    /// What a click at `at` goes to. What lets clicks through is not it.
    async fn element_at(&self, at: Point) -> PlatformResult<Option<LiveElement>> {
        let vp = self.current_viewport().await?;
        let Some((x, y)) = vp.to_css(at) else {
            return Ok(None);
        };
        // The protocol counts from the top of the document here, however far
        // it is scrolled.
        let (x, y) = (x + vp.scrolled.x, y + vp.scrolled.y);
        let hit = self
            .page
            .call(
                "DOM.getNodeForLocation",
                json!({ "x": x.floor() as i64, "y": y.floor() as i64,
                        "includeUserAgentShadowDOM": false, "ignorePointerEventsNone": false }),
            )
            .await;
        let backend = match hit {
            Ok(v) => v["backendNodeId"].as_u64(),
            Err(ClientError::Cdp(_)) => None,
            Err(e) => return Err(map_err(e)),
        };
        let Some(backend) = backend else {
            return Ok(None);
        };
        // The nearest node accessibility does not ignore.
        match holders_in(&self.around(backend).await?, backend).first() {
            Some(h) => self.live(h.identity).await.map(Some),
            None => Ok(None),
        }
    }
}

/// `backend`'s node, then what holds it, of `nodes`; without what
/// accessibility ignores and what only gives a page its structure.
fn holders_in(nodes: &[AxNode], backend: u64) -> Vec<Holder> {
    let by_id: HashMap<&str, &AxNode> = nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let up = |n: &&AxNode| n.parent.as_deref().and_then(|p| by_id.get(p).copied());
    let first = nodes.iter().find(|n| n.backend == Some(backend));
    std::iter::successors(first, up)
        // A tree has no circle, whatever a page answers.
        .take(nodes.len())
        .filter(|n| !n.ignored && !n.is_noise())
        .filter_map(|n| {
            n.backend.map(|b| Holder {
                handle: NativeHandle(b),
                identity: b,
                role: Role::from_aria(&n.role),
            })
        })
        .collect()
}

/// `DOM.getDocument` for every node, through shadow roots and frames.
fn whole_document() -> Value {
    json!({ "depth": -1, "pierce": true })
}

/// The page's DOM and navigation events, to `router`, on the connection's
/// reader (see [`CdpAccessibility::attach`]).
fn route_events(page: &Page, router: Arc<EventRouter>) -> EventListener {
    page.on_event(move |ev| {
        if ev.method.starts_with("DOM.") || ev.method.starts_with("Page.") {
            router.cdp_event(&ev.method);
        }
    })
}

/// Request each new document as it replaces the old: the old nodes are
/// void, and mutation events only come for nodes the client has.
async fn keep_document(page: Page, mut events: EventStream) {
    while let Some(ev) = events.next().await {
        if ev.method == "DOM.documentUpdated" {
            let _ = page.call("DOM.getDocument", whole_document()).await;
        }
    }
}

impl PlatformAccessibility for CdpAccessibility {
    fn name(&self) -> &'static str {
        "cdp"
    }

    fn snapshot<'a>(&'a self, scope: &'a ObserveScope) -> PlatformFuture<'a, Vec<RawSnapshot>> {
        Box::pin(async move { Ok(vec![self.snap(scope).await?]) })
    }

    fn read_live(&self, handle: NativeHandle) -> PlatformFuture<'_, LiveElement> {
        Box::pin(self.live(handle.0))
    }

    fn perform(&self, handle: NativeHandle, op: ElementOp) -> PlatformFuture<'_, ()> {
        Box::pin(self.op(handle.0, op))
    }

    fn range(&self, handle: NativeHandle) -> PlatformFuture<'_, Option<SliderRange>> {
        Box::pin(self.range_of(handle.0))
    }

    fn draws_at_once(&self, handle: NativeHandle) -> PlatformFuture<'_, bool> {
        Box::pin(async move {
            let own = "function () { return /^(input|textarea)$/i.test(this.nodeName); }";
            Ok(self.ask(handle.0, own, Vec::new()).await? == json!(true))
        })
    }

    fn entry_for<'a>(
        &'a self,
        handle: NativeHandle,
        value: &'a str,
    ) -> PlatformFuture<'a, Option<String>> {
        Box::pin(async move {
            let name = self.ask(handle.0, ENTRY_JS, vec![json!(value)]).await?;
            Ok(name.as_str().map(str::to_string))
        })
    }

    fn focused(&self) -> PlatformFuture<'_, Option<LiveElement>> {
        Box::pin(self.focused_element())
    }

    fn default_button(
        &self,
        near: Option<NativeHandle>,
        _pid: Option<i32>,
    ) -> PlatformFuture<'_, Option<LiveElement>> {
        Box::pin(async move {
            match near {
                Some(h) => self.default_button_for(h.0).await,
                None => Ok(None),
            }
        })
    }

    fn press_key(&self, near: Option<NativeHandle>, combo: KeyCombo) -> PlatformFuture<'_, ()> {
        Box::pin(self.send_key(near.map(|h| h.0), combo))
    }

    fn holders(&self, handle: NativeHandle) -> PlatformFuture<'_, Vec<Holder>> {
        Box::pin(self.holders_of(handle.0))
    }

    fn bring_into_view(&self, handle: NativeHandle, _clear: bool) -> PlatformFuture<'_, bool> {
        Box::pin(self.show_node(handle.0))
    }

    fn clicked_instead(
        &self,
        handle: NativeHandle,
        at: Point,
    ) -> PlatformFuture<'_, Option<String>> {
        Box::pin(self.over(handle.0, at))
    }

    fn hit_test(&self, at: Point) -> PlatformFuture<'_, Option<LiveElement>> {
        Box::pin(self.element_at(at))
    }

    fn sees_places(&self) -> PlatformFuture<'_, bool> {
        Box::pin(async { Ok(self.current_viewport().await?.known) })
    }

    fn frontmost(&self) -> PlatformFuture<'_, AppContext> {
        Box::pin(async move {
            let v = self.context_call().await.map_err(map_err)?;
            Ok(self.app_context(&PageContext::parse(&v["result"]["value"])))
        })
    }

    fn navigate<'a>(&'a self, url: &'a str) -> PlatformFuture<'a, Option<AppContext>> {
        Box::pin(async move {
            self.page
                .navigate(url, Duration::from_secs(30))
                .await
                .map_err(map_err)?;
            Ok(None)
        })
    }

    fn watch(&self, _pid: i32, router: Arc<EventRouter>) -> PlatformResult<StreamHandle> {
        let rt = tokio::runtime::Handle::try_current()
            .map_err(|_| PlatformError::Backend("CDP watch needs a tokio runtime".into()))?;
        // As in `attach`, without waiting for the first document.
        let listener = route_events(&self.page, router);
        let page = self.page.clone();
        let events = page.events();
        let task = rt.spawn(async move {
            let _ = page.call("DOM.getDocument", whole_document()).await;
            keep_document(page, events).await;
        });
        Ok(StreamHandle::new(move || {
            task.abort();
            drop(listener);
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(v: Value) -> AxNode {
        AxNode::parse(&v).unwrap()
    }

    #[test]
    fn ax_nodes_parse_roles_names_values_and_properties() {
        let n = node(json!({
            "nodeId": "4", "ignored": false, "parentId": "2", "childIds": ["14"],
            "role": {"type": "role", "value": "textbox"},
            "name": {"type": "computedString", "value": "  Pass\n word "},
            "value": {"type": "string", "value": "••••"},
            "properties": [
                {"name": "focused", "value": {"type": "booleanOrUndefined", "value": true}},
                {"name": "disabled", "value": {"type": "boolean", "value": false}}
            ],
            "backendDOMNodeId": 4
        }));
        assert_eq!(n.name, "Pass word");
        assert!(n.prop_true("focused") && !n.prop_true("disabled"));
        assert!(n.is_text_control());
        // A password field: its (bulleted) value never leaves the backend.
        assert_eq!(value_of(&n, true), None);
        assert_eq!(role_of(&n, true), Role::SecureTextField);
        assert_eq!(value_of(&n, false).as_deref(), Some("••••"));
        let cb = node(json!({
            "nodeId": "5", "role": {"value": "checkbox"}, "name": {"value": "I agree"},
            "properties": [{"name": "checked", "value": {"type": "tristate", "value": "false"}}],
            "backendDOMNodeId": 5
        }));
        assert_eq!(value_of(&cb, false).as_deref(), Some("false"));
        assert_eq!(role_of(&cb, false), Role::CheckBox);
        let tab = node(json!({
            "nodeId": "6", "role": {"value": "tab"}, "name": {"value": "Month"},
            "properties": [{"name": "selected", "value": {"type": "booleanOrUndefined", "value": true}}],
            "backendDOMNodeId": 6
        }));
        assert_eq!(role_of(&tab, false), Role::Tab);
        assert!(tab.prop_true("selected") && !cb.prop_true("selected"));
        assert!(
            node(json!({"nodeId": "7", "role": {"value": "generic"}, "name": {"value": ""}}))
                .is_noise()
        );
        assert!(
            !node(json!({"nodeId": "7", "role": {"value": "generic"}, "name": {"value": "Card"}}))
                .is_noise()
        );
    }

    #[test]
    fn what_holds_a_node_is_what_accessibility_tells_of() {
        let ax = |id: u64, parent: Option<u64>, role: &str, name: &str| {
            node(json!({
                "nodeId": id.to_string(), "parentId": parent.map(|p| p.to_string()),
                "ignored": role == "none", "role": {"value": role}, "name": {"value": name},
                "backendDOMNodeId": id,
            }))
        };
        let nodes = [
            ax(1, None, "RootWebArea", "Mail"),
            ax(2, Some(1), "none", ""),
            ax(3, Some(2), "dialog", "Delete it?"),
            ax(4, Some(3), "generic", ""),
            ax(5, Some(4), "button", "Delete"),
            ax(6, Some(5), "StaticText", "Delete"),
            ax(7, Some(5), "InlineTextBox", "Delete"),
        ];
        let held = |by: u64| -> Vec<(u64, Role)> {
            let all = holders_in(&nodes, by).into_iter();
            all.map(|h| (h.identity, h.role)).collect()
        };
        let dialog = [(3, Role::Dialog), (1, Role::WebArea)];
        let button = [&[(5, Role::Button)], &dialog[..]].concat();
        assert_eq!(held(5), button);
        assert_eq!(held(6), [&[(6, Role::StaticText)], &button[..]].concat());
        assert_eq!(held(7), button);
        assert_eq!(held(4), dialog);
        assert_eq!(held(9), []);
        // Two nodes that hold each other come to an end.
        let round = [ax(1, Some(2), "group", "a"), ax(2, Some(1), "group", "b")];
        assert_eq!(holders_in(&round, 1).len(), 2);
    }

    #[test]
    fn dom_facts_read_type_and_autocomplete_only() {
        let f = DomFacts::parse(&json!({"node": {
            "nodeName": "INPUT",
            "attributes": ["id", "p", "type", "Password", "autocomplete", "current-password", "value", "prefilled"]
        }}));
        assert!(f.secure());
        assert_eq!(f.input_type.as_deref(), Some("password"));
        assert_eq!(f.autocomplete.as_deref(), Some("current-password"));
        let plain = DomFacts::parse(&json!({"node": {"nodeName": "INPUT", "attributes": []}}));
        assert_eq!(plain.input_type.as_deref(), Some("text"));
        assert!(!plain.secure());
        let area = DomFacts::parse(
            &json!({"node": {"nodeName": "TEXTAREA", "attributes": ["type", "password"]}}),
        );
        assert!(
            !area.secure(),
            "only <input type=password> is a password field"
        );
        // A text input the page marks as a one-time code or a card field is
        // secure too: its value is dropped and its pixels masked.
        for (autocomplete, secure) in [
            ("one-time-code", true),
            ("billing cc-number", true),
            ("cc-csc", true),
            ("section-a new-password", true),
            ("username", false),
            ("off", false),
        ] {
            let f = DomFacts::parse(&json!({"node": {
                "nodeName": "INPUT",
                "attributes": ["type", "text", "autocomplete", autocomplete]
            }}));
            assert_eq!(f.secure(), secure, "{autocomplete}");
        }
    }

    #[test]
    fn quads_and_viewport_mapping() {
        let r = quads_rect(&json!({"quads": [[10, 20, 110, 20, 110, 50, 10, 50], [10, 50, 60, 50, 60, 70, 10, 70]]})).unwrap();
        assert_eq!((r.x, r.y, r.w, r.h), (10.0, 20.0, 100.0, 50.0));
        assert!(quads_rect(&json!({"quads": []})).is_none());
        let vp = Viewport {
            origin: Point::new(100.0, 200.0),
            scale: 2.0,
            width: 800.0,
            height: 600.0,
            known: true,
            pixels: 4.0,
            scrolled: Point::default(),
        };
        assert_eq!(vp.to_global(r), Rect::new(120.0, 240.0, 200.0, 100.0));
        assert_eq!(vp.to_css(Point::new(120.0, 240.0)), Some((10.0, 20.0)));
        assert_eq!(vp.to_css(Point::new(99.0, 240.0)), None);
        assert_eq!(vp.to_css(Point::new(100.0 + 1600.0, 240.0)), None);
    }

    /// Chrome's own numbers for a window at (100, 50), of 1200 × 900.
    #[test]
    fn a_page_knows_its_place_only_right_under_the_browsers_bar() {
        let at = |iw, ih| origin_in([100.0, 50.0, 1200.0, 900.0, iw, ih]);
        let (top, all) = (Point::new(100.0, 137.0), Point::new(100.0, 50.0));
        assert_eq!(at(1200.0, 813.0), (top, true));
        assert_eq!(at(1184.0, 805.0), (Point::new(108.0, 137.0), true));
        // Over the whole screen, nothing is around it.
        assert_eq!(at(1200.0, 900.0), (all, true));
        for (why, iw, ih) in [
            ("zoomed in, to 110%", 1091.0, 739.0),
            ("zoomed out, to 90%", 1333.0, 903.0),
            ("a side panel", 840.0, 813.0),
            ("the developer tools under it", 1200.0, 500.0),
            ("it tells nothing", 0.0, 0.0),
        ] {
            assert!(!at(iw, ih).1, "{why}");
        }
    }

    #[test]
    fn errors_for_missing_nodes_map_to_element_gone() {
        let e = ClientError::Cdp(crate::wire::CdpError {
            code: -32000,
            message: "No node with given id found".into(),
            data: None,
        });
        assert!(matches!(map_err(e), PlatformError::ElementGone));
        assert!(matches!(
            map_err(ClientError::Timeout {
                what: "x".into(),
                ms: 5
            }),
            PlatformError::Timeout(_)
        ));
        assert!(matches!(
            map_err(ClientError::Closed),
            PlatformError::Backend(_)
        ));
    }
}

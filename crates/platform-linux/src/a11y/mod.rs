//! [`PlatformAccessibility`] over AT-SPI2, the Linux accessibility bus.
//!
//! * The accessibility bus is a D-Bus bus of its own. Its address comes
//!   from `AT_SPI_BUS_ADDRESS`, or from the session bus's
//!   `org.a11y.Bus.GetAddress`.
//! * The registry's root (`org.a11y.atspi.Registry` at
//!   `/org/a11y/atspi/accessible/root`) lists every app that exposes a
//!   tree. Each app's objects live on that app's own connection to the
//!   bus, its root always at the same path.
//! * A snapshot walks the target app breadth first, up to
//!   [`IN_FLIGHT`] objects at a time, each read with its calls in
//!   parallel.
//! * A handle is the object's (bus name, path) hashed: stable for the same
//!   object across snapshots, so it is its identity too.
//! * A password field's contents are never read: its value is never
//!   fetched, and it is `secure`, which the firewall and the capture mask
//!   key on.
//! * Toolkits send events only once someone registers for them with the
//!   registry; deskmage does when it is attached, then follows focus
//!   (for [`focused`](PlatformAccessibility::focused)) and passes the
//!   watched apps' changes to the [`EventRouter`].
//!
//! What AT-SPI cannot do is reported `Unsupported`, and the engine falls
//! back to input: scrolling by an amount, and raising a window.
//!
//! **Wayland.** Clients do not learn where their windows are, so GTK and
//! Qt report "screen" extents relative to the window there. Frames are
//! then right within a window but not on the screen: hit-testing and
//! pointer actions are unreliable, and a screenshot is refused while a
//! password field shows (see [`LinuxAccessibility::secure_fields`]).
//! Semantic actions (press, set value, insert text, focus) are unaffected.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use deskmage_core::events::{AxNotification, EventRouter};
use deskmage_core::geometry::{Point, Rect};
use deskmage_core::platform::{
    ElementOp, LiveElement, ObserveScope, PlatformAccessibility, PlatformError, PlatformFuture,
    PlatformResult, StreamHandle,
};
use deskmage_core::snapshot::{AppContext, ElementSource, NativeHandle, RawElement, RawSnapshot};
use tokio::sync::OnceCell;
use tokio::task::JoinSet;
use zbus::{Connection, OwnedObjectPath, OwnedVariant, Variant};

use crate::dbus::{BusThread, call, next_message, property};
use roles::{States, role, state};

pub mod apps;
pub mod events;
pub mod roles;

#[cfg(test)]
pub(crate) mod fake;
#[cfg(test)]
pub(crate) mod tests;

/// The registry daemon, its desktop root and its own object.
pub const REGISTRY: &str = "org.a11y.atspi.Registry";
pub const ROOT_PATH: &str = "/org/a11y/atspi/accessible/root";
pub const REGISTRY_PATH: &str = "/org/a11y/atspi/registry";
/// The null object reference's path.
pub const NULL_PATH: &str = "/org/a11y/atspi/null";

pub const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
pub const COMPONENT: &str = "org.a11y.atspi.Component";
pub const ACTION: &str = "org.a11y.atspi.Action";
pub const EDITABLE_TEXT: &str = "org.a11y.atspi.EditableText";
pub const TEXT: &str = "org.a11y.atspi.Text";
pub const VALUE: &str = "org.a11y.atspi.Value";
pub const DOCUMENT: &str = "org.a11y.atspi.Document";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const DBUS: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";

/// `ATSPI_COORD_TYPE_SCREEN`.
pub const COORD_SCREEN: u32 = 0;
/// `ATSPI_RELATION_LABELLED_BY`.
pub const RELATION_LABELLED_BY: u32 = 2;
/// Objects read at once during a walk (each is a handful of calls).
pub const IN_FLIGHT: usize = 64;
/// The most text read as a field's value (characters).
const MAX_TEXT: i32 = 4000;
/// The most handles kept; older generations are dropped past it.
const MAX_HANDLES: usize = 50_000;
/// Most apps whose changes reach the router at once.
const MAX_WATCHED: usize = 8;

/// An accessible object: the app's bus name and the object's path.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ObjRef {
    pub bus: String,
    pub path: String,
}

impl ObjRef {
    pub fn new(bus: impl Into<String>, path: impl Into<String>) -> Self {
        ObjRef {
            bus: bus.into(),
            path: path.into(),
        }
    }

    fn from_wire((bus, path): (String, OwnedObjectPath)) -> Self {
        ObjRef {
            bus,
            path: path.as_str().to_string(),
        }
    }

    pub fn is_null(&self) -> bool {
        self.bus.is_empty() || self.path == NULL_PATH
    }

    /// The app's root object.
    pub fn app_root(&self) -> ObjRef {
        ObjRef::new(self.bus.clone(), ROOT_PATH)
    }

    /// FNV-1a over bus name and path: the handle and the identity.
    pub fn identity(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in self.bus.bytes().chain([0]).chain(self.path.bytes()) {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h
    }
}

/// What one object says about itself.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NodeInfo {
    /// The AT-SPI role number.
    pub role: u32,
    pub states: States,
    /// Its name, or the name of the label it is labelled by.
    pub name: String,
    pub interfaces: Vec<String>,
    /// Screen extents (`None`: no Component interface, or empty).
    pub extents: Option<Rect>,
    /// Never read for a password field.
    pub value: Option<String>,
}

impl NodeInfo {
    pub fn has(&self, iface: &str) -> bool {
        self.interfaces.iter().any(|i| i == iface)
    }

    pub fn secure(&self) -> bool {
        roles::is_secure(self.role)
    }
}

/// Read one object: role, states, name, interfaces in parallel, then its
/// extents, value and (unnamed inputs) label.
pub async fn read_node(conn: &Connection, obj: &ObjRef) -> PlatformResult<NodeInfo> {
    let (b, p) = (obj.bus.as_str(), obj.path.as_str());
    let (role, states, name, interfaces) = tokio::join!(
        call::<_, u32>(conn, b, p, ACCESSIBLE, "GetRole", &()),
        call::<_, Vec<u32>>(conn, b, p, ACCESSIBLE, "GetState", &()),
        property::<String>(conn, b, p, ACCESSIBLE, "Name"),
        call::<_, Vec<String>>(conn, b, p, ACCESSIBLE, "GetInterfaces", &()),
    );
    let mut info = NodeInfo {
        role: role?,
        states: States::from_words(&states?),
        name: name.unwrap_or_default(),
        interfaces: interfaces.unwrap_or_default(),
        ..Default::default()
    };
    if info.states.has(state::DEFUNCT) {
        return Err(PlatformError::ElementGone);
    }
    let extents = async {
        if !info.has(COMPONENT) {
            return None;
        }
        call::<_, (i32, i32, i32, i32)>(conn, b, p, COMPONENT, "GetExtents", &(COORD_SCREEN,))
            .await
            .ok()
            .and_then(|(x, y, w, h)| {
                (w > 0 && h > 0)
                    .then(|| Rect::new(f64::from(x), f64::from(y), f64::from(w), f64::from(h)))
            })
    };
    let label = async {
        if !info.name.trim().is_empty() {
            return None;
        }
        if names_from_text(info.role) && info.has(TEXT) {
            return call::<_, String>(conn, b, p, TEXT, "GetText", &(0i32, 200i32))
                .await
                .ok()
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty());
        }
        labelled_by(conn, obj).await
    };
    let (extents, value, label) = tokio::join!(extents, read_value(conn, obj, &info), label);
    info.extents = extents;
    info.value = value;
    if let Some(l) = label {
        info.name = l;
    }
    Ok(info)
}

/// Roles whose text is their name when they have no other (web content's
/// paragraphs, headings, links and text leaves).
fn names_from_text(r: u32) -> bool {
    matches!(
        r,
        role::PARAGRAPH
            | role::STATIC
            | role::HEADING
            | role::LABEL
            | role::LINK
            | role::CAPTION
            | role::SECTION
    )
}

/// Roles whose text is their value.
fn text_valued(r: u32) -> bool {
    matches!(
        r,
        role::ENTRY
            | role::TEXT
            | role::SPIN_BUTTON
            | role::COMBO_BOX
            | role::AUTOCOMPLETE
            | role::TERMINAL
            | role::DOCUMENT_TEXT
    )
}

async fn read_value(conn: &Connection, obj: &ObjRef, info: &NodeInfo) -> Option<String> {
    if info.secure() {
        // Never read, whatever the toolkit would hand over.
        return None;
    }
    let (b, p) = (obj.bus.as_str(), obj.path.as_str());
    if matches!(
        info.role,
        role::CHECK_BOX
            | role::RADIO_BUTTON
            | role::TOGGLE_BUTTON
            | role::CHECK_MENU_ITEM
            | role::RADIO_MENU_ITEM
    ) {
        return Some(
            if info.states.has(state::CHECKED) {
                "1"
            } else {
                "0"
            }
            .into(),
        );
    }
    if text_valued(info.role) && info.has(TEXT) {
        return call::<_, String>(conn, b, p, TEXT, "GetText", &(0i32, MAX_TEXT))
            .await
            .ok();
    }
    if info.has(VALUE) {
        return property::<f64>(conn, b, p, VALUE, "CurrentValue")
            .await
            .ok()
            .map(number);
    }
    None
}

/// A number as a person writes it (no `.0` on whole numbers).
fn number(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

/// The name of the label `obj` is labelled by.
async fn labelled_by(conn: &Connection, obj: &ObjRef) -> Option<String> {
    let relations: Vec<(u32, Vec<(String, OwnedObjectPath)>)> =
        call(conn, &obj.bus, &obj.path, ACCESSIBLE, "GetRelationSet", &())
            .await
            .ok()?;
    let target = relations
        .into_iter()
        .find(|(kind, _)| *kind == RELATION_LABELLED_BY)?
        .1
        .into_iter()
        .map(ObjRef::from_wire)
        .find(|t| !t.is_null())?;
    property::<String>(conn, &target.bus, &target.path, ACCESSIBLE, "Name")
        .await
        .ok()
        .filter(|n| !n.trim().is_empty())
}

pub async fn children(conn: &Connection, obj: &ObjRef) -> PlatformResult<Vec<ObjRef>> {
    let kids: Vec<(String, OwnedObjectPath)> =
        call(conn, &obj.bus, &obj.path, ACCESSIBLE, "GetChildren", &()).await?;
    Ok(kids
        .into_iter()
        .map(ObjRef::from_wire)
        .filter(|k| !k.is_null())
        .collect())
}

/// The object's parent, if it has one.
pub async fn parent(conn: &Connection, obj: &ObjRef) -> Option<ObjRef> {
    let v: OwnedVariant = call(
        conn,
        &obj.bus,
        &obj.path,
        PROPERTIES,
        "Get",
        &(ACCESSIBLE, "Parent"),
    )
    .await
    .ok()?;
    let (bus, path): (String, OwnedObjectPath) = v.try_into().ok()?;
    let p = ObjRef::new(bus, path.as_str());
    (!p.is_null()).then_some(p)
}

/// One object of a walk, with its parent's index in the walk.
#[derive(Clone, Debug)]
pub struct Walked {
    pub obj: ObjRef,
    pub info: NodeInfo,
    pub parent: Option<u32>,
}

/// Walk from `root` breadth first: `max_depth` levels below it, `max`
/// objects at most. With `visible_only`, an object that is not on screen
/// is left out with everything under it (the root is always kept). An
/// object that goes away mid-walk is skipped; the root going is an error.
pub async fn walk(
    conn: &Connection,
    root: ObjRef,
    max_depth: u32,
    max: usize,
    visible_only: bool,
) -> PlatformResult<Vec<Walked>> {
    let reach = Reach {
        max_depth,
        max,
        visible_only,
        probe_beyond: false,
    };
    walk_tree(conn, root, reach).await.map(|w| w.nodes)
}

/// The on-screen objects under `root`, and whether that is all of them:
/// for finding password fields, where an object that could not be seen
/// must not pass for one that is not there.
pub async fn walk_whole(
    conn: &Connection,
    root: ObjRef,
    max_depth: u32,
    max: usize,
) -> PlatformResult<Walk> {
    let reach = Reach {
        max_depth,
        max,
        visible_only: true,
        probe_beyond: true,
    };
    walk_tree(conn, root, reach).await
}

/// How far a walk goes.
#[derive(Clone, Copy, Debug)]
struct Reach {
    max_depth: u32,
    max: usize,
    visible_only: bool,
    /// Ask the objects at `max_depth` for children too, to know whether
    /// any were left out.
    probe_beyond: bool,
}

/// What a walk saw.
#[derive(Debug, Default)]
pub struct Walk {
    pub nodes: Vec<Walked>,
    /// The shallowest level (the root's is 0) where objects may be
    /// missing: cut off by the limits, or one that failed to answer other
    /// than by being gone. `None`: the walk saw the whole tree.
    pub missed: Option<u32>,
}

impl Walk {
    fn miss(&mut self, level: u32) {
        self.missed = Some(self.missed.map_or(level, |m| m.min(level)));
    }
}

/// Each object is visited once: a tree that leads back into itself ends.
async fn walk_tree(conn: &Connection, root: ObjRef, reach: Reach) -> PlatformResult<Walk> {
    let mut walk = Walk::default();
    let mut seen: HashSet<ObjRef> = HashSet::from([root.clone()]);
    let mut level: Vec<(ObjRef, Option<u32>)> = vec![(root, None)];
    let mut depth = 0u32;
    'walk: while !level.is_empty() {
        let expand = depth < reach.max_depth;
        let mut next = Vec::new();
        for chunk in level.chunks(IN_FLIGHT) {
            if walk.nodes.len() >= reach.max {
                walk.miss(depth);
                break 'walk;
            }
            let mut set = JoinSet::new();
            for (i, (obj, parent)) in chunk.iter().cloned().enumerate() {
                let conn = conn.clone();
                set.spawn(async move {
                    let info = read_node(&conn, &obj).await;
                    let showing = info.as_ref().is_ok_and(|n| n.states.on_screen());
                    let open = showing || !reach.visible_only || parent.is_none();
                    let kids = if info.is_ok() && open && (expand || reach.probe_beyond) {
                        Some(children(&conn, &obj).await)
                    } else {
                        None
                    };
                    (i, obj, parent, info, kids)
                });
            }
            let mut got = Vec::with_capacity(chunk.len());
            while let Some(r) = set.join_next().await {
                if let Ok(r) = r {
                    got.push(r);
                }
            }
            if got.len() < chunk.len() {
                walk.miss(depth);
            }
            got.sort_by_key(|r| r.0);
            for (_, obj, parent, info, kids) in got {
                let info = match info {
                    Ok(i) => i,
                    Err(e) if parent.is_none() => return Err(e),
                    Err(PlatformError::ElementGone) => continue,
                    Err(_) => {
                        walk.miss(depth);
                        continue;
                    }
                };
                if reach.visible_only && parent.is_some() && !info.states.on_screen() {
                    continue;
                }
                if walk.nodes.len() >= reach.max {
                    walk.miss(depth);
                    break 'walk;
                }
                let idx = walk.nodes.len() as u32;
                walk.nodes.push(Walked { obj, info, parent });
                match kids {
                    None | Some(Err(PlatformError::ElementGone)) => {}
                    Some(Err(_)) => walk.miss(depth + 1),
                    Some(Ok(kids)) if !expand => {
                        if !kids.is_empty() {
                            walk.miss(depth + 1);
                        }
                    }
                    Some(Ok(kids)) => next.extend(
                        kids.into_iter()
                            .filter(|k| seen.insert(k.clone()))
                            .map(|k| (k, Some(idx))),
                    ),
                }
            }
        }
        level = next;
        depth += 1;
    }
    Ok(walk)
}

/// Whether `app` shows a window: `Some(true)` if it does, `Some(false)`
/// if it may (it did not answer), `None` if it shows none.
async fn app_shown(conn: &Connection, app: &ObjRef) -> Option<bool> {
    let windows = match children(conn, app).await {
        Ok(w) => w,
        Err(PlatformError::ElementGone) => return None,
        Err(_) => return Some(false),
    };
    let mut unknown = false;
    for w in windows {
        let showing = async {
            let role: u32 = call(conn, &w.bus, &w.path, ACCESSIBLE, "GetRole", &()).await?;
            let st: Vec<u32> = call(conn, &w.bus, &w.path, ACCESSIBLE, "GetState", &()).await?;
            PlatformResult::Ok(roles::is_window(role) && States::from_words(&st).on_screen())
        };
        match showing.await {
            Ok(true) => return Some(true),
            Ok(false) | Err(PlatformError::ElementGone) => {}
            Err(_) => unknown = true,
        }
    }
    unknown.then_some(false)
}

/// Every app on the registry (their roots).
pub async fn apps(conn: &Connection) -> PlatformResult<Vec<ObjRef>> {
    children(conn, &ObjRef::new(REGISTRY, ROOT_PATH))
        .await
        .map_err(|e| match e {
            PlatformError::ElementGone => PlatformError::Unsupported(
                "the AT-SPI registry is not running (at-spi2-core starts it with the session)"
                    .into(),
            ),
            e => e,
        })
}

pub async fn pid_of(conn: &Connection, bus: &str) -> PlatformResult<u32> {
    call(
        conn,
        DBUS,
        DBUS_PATH,
        DBUS,
        "GetConnectionUnixProcessID",
        &(bus,),
    )
    .await
}

/// The root of the app process `pid` runs.
pub async fn app_for_pid(conn: &Connection, pid: u32) -> PlatformResult<ObjRef> {
    let mut set = JoinSet::new();
    for app in apps(conn).await? {
        let conn = conn.clone();
        set.spawn(async move { (pid_of(&conn, &app.bus).await.ok() == Some(pid)).then_some(app) });
    }
    while let Some(r) = set.join_next().await {
        if let Ok(Some(app)) = r {
            return Ok(app);
        }
    }
    Err(PlatformError::NotFound(format!(
        "no app with pid {pid} is on the accessibility bus (Qt apps need \
         QT_LINUX_ACCESSIBILITY_ALWAYS_ON=1, Chromium --force-renderer-accessibility)"
    )))
}

/// The active window (a top-level with the ACTIVE state) and what it
/// says about itself.
pub async fn active_window(conn: &Connection) -> PlatformResult<Option<(ObjRef, NodeInfo)>> {
    let mut set = JoinSet::new();
    for app in apps(conn).await? {
        let conn = conn.clone();
        set.spawn(async move {
            for w in children(&conn, &app).await.unwrap_or_default() {
                let st: PlatformResult<Vec<u32>> =
                    call(&conn, &w.bus, &w.path, ACCESSIBLE, "GetState", &()).await;
                if st.is_ok_and(|s| States::from_words(&s).has(state::ACTIVE)) {
                    return Some(w);
                }
            }
            None
        });
    }
    while let Some(r) = set.join_next().await {
        if let Ok(Some(w)) = r {
            set.abort_all();
            let info = read_node(conn, &w).await?;
            return Ok(Some((w, info)));
        }
    }
    Ok(None)
}

/// The best action to press with among an object's action names.
pub fn press_action(names: &[&str]) -> Option<usize> {
    const PREFERRED: &[&str] = &[
        "click", "press", "activate", "toggle", "jump", "open", "invoke", "select",
    ];
    PREFERRED
        .iter()
        .find_map(|want| names.iter().position(|n| n.eq_ignore_ascii_case(want)))
        .or((!names.is_empty()).then_some(0))
}

/// The action that opens an object as a double-click does, if it names one.
pub fn open_action(names: &[&str]) -> Option<usize> {
    named_action(names, &["open", "activate", "doubleclick", "double click"])
}

/// The action that shows an object's context menu, if it names one.
pub fn menu_action(names: &[&str]) -> Option<usize> {
    named_action(names, &["showmenu", "show menu", "menu", "popup"])
}

fn named_action(names: &[&str], wanted: &[&str]) -> Option<usize> {
    wanted
        .iter()
        .find_map(|w| names.iter().position(|n| n.eq_ignore_ascii_case(w)))
}

/// Do `op` to `obj`.
pub async fn perform(conn: &Connection, obj: &ObjRef, op: ElementOp) -> PlatformResult<()> {
    let info = read_node(conn, obj).await?;
    let (b, p) = (obj.bus.as_str(), obj.path.as_str());
    let refused = |what: &str| PlatformError::Backend(format!("the app refused to {what}"));
    match op {
        ElementOp::Press | ElementOp::Open | ElementOp::ShowMenu => {
            if !info.has(ACTION) {
                return Err(PlatformError::unsupported(
                    "this element has no AT-SPI action; it is clicked with the pointer",
                ));
            }
            let actions: Vec<(String, String, String)> =
                call(conn, b, p, ACTION, "GetActions", &()).await?;
            let names: Vec<&str> = actions.iter().map(|a| a.0.as_str()).collect();
            let (i, none) = match op {
                ElementOp::Open => (
                    open_action(&names),
                    "this element cannot be opened; it is double-clicked in drive mode",
                ),
                ElementOp::ShowMenu => (
                    menu_action(&names),
                    "this element shows no menu; it is right-clicked in drive mode",
                ),
                _ => (press_action(&names), "this element offers no actions"),
            };
            let i = i.ok_or_else(|| PlatformError::unsupported(none))?;
            let done: bool = call(conn, b, p, ACTION, "DoAction", &(i as i32,)).await?;
            done.then_some(())
                .ok_or_else(|| refused(&format!("do {:?}", names[i])))
        }
        ElementOp::Focus => {
            if !info.has(COMPONENT) {
                return Err(PlatformError::unsupported("this element cannot take focus"));
            }
            let done: bool = call(conn, b, p, COMPONENT, "GrabFocus", &()).await?;
            done.then_some(()).ok_or_else(|| refused("focus it"))
        }
        ElementOp::SetValue(v) => {
            if info.has(EDITABLE_TEXT) {
                let done: bool =
                    call(conn, b, p, EDITABLE_TEXT, "SetTextContents", &(v.as_str(),)).await?;
                return done.then_some(()).ok_or_else(|| refused("set its text"));
            }
            if info.has(VALUE) {
                let n: f64 = v.trim().parse().map_err(|_| {
                    PlatformError::unsupported(format!("{v:?} is not a number for this control"))
                })?;
                return call(
                    conn,
                    b,
                    p,
                    PROPERTIES,
                    "Set",
                    &(VALUE, "CurrentValue", Variant::from(n)),
                )
                .await;
            }
            Err(PlatformError::unsupported(
                "this element's value cannot be set",
            ))
        }
        ElementOp::InsertText(t) => {
            if !info.has(EDITABLE_TEXT) {
                return Err(PlatformError::unsupported(
                    "this element is not editable text",
                ));
            }
            let caret = if info.has(TEXT) {
                property::<i32>(conn, b, p, TEXT, "CaretOffset")
                    .await
                    .unwrap_or(-1)
            } else {
                -1
            };
            let at = if caret >= 0 {
                caret
            } else {
                property::<i32>(conn, b, p, TEXT, "CharacterCount")
                    .await
                    .unwrap_or(0)
            };
            // The length is in bytes for GTK; Qt counts characters and
            // stops at the text's end, so bytes are right for both.
            let len =
                i32::try_from(t.len()).map_err(|_| PlatformError::unsupported("text too long"))?;
            let done: bool = call(
                conn,
                b,
                p,
                EDITABLE_TEXT,
                "InsertText",
                &(at, t.as_str(), len),
            )
            .await?;
            done.then_some(()).ok_or_else(|| refused("insert the text"))
        }
        ElementOp::ScrollBy { .. } => Err(PlatformError::unsupported(
            "AT-SPI has no scroll by an amount; it is scrolled with the wheel",
        )),
        ElementOp::Raise => Err(PlatformError::unsupported(
            "AT-SPI cannot raise a window; it is brought forward with input",
        )),
    }
}

/// The deepest object under `at` in `window`.
pub async fn object_at(conn: &Connection, window: ObjRef, at: Point) -> ObjRef {
    let mut cur = window;
    let (x, y) = (at.x.round() as i32, at.y.round() as i32);
    for _ in 0..64 {
        let next: PlatformResult<(String, OwnedObjectPath)> = call(
            conn,
            &cur.bus,
            &cur.path,
            COMPONENT,
            "GetAccessibleAtPoint",
            &(x, y, COORD_SCREEN),
        )
        .await;
        let Ok(next) = next.map(ObjRef::from_wire) else {
            break;
        };
        if next.is_null() || next == cur {
            break;
        }
        cur = next;
    }
    cur
}

/// Connect to the accessibility bus.
pub async fn connect_bus() -> PlatformResult<Connection> {
    let address = match std::env::var("AT_SPI_BUS_ADDRESS") {
        Ok(a) if !a.is_empty() => a,
        _ => {
            let session = Connection::session().await.map_err(|e| {
                PlatformError::Unsupported(format!(
                    "no D-Bus session bus, so no accessibility bus: {e}"
                ))
            })?;
            call::<_, String>(
                &session,
                "org.a11y.Bus",
                "/org/a11y/bus",
                "org.a11y.Bus",
                "GetAddress",
                &(),
            )
            .await
            .map_err(|e| match e {
                PlatformError::ElementGone => PlatformError::Unsupported(
                    "the accessibility bus is not running (at-spi2-core provides it)".into(),
                ),
                e => e,
            })?
        }
    };
    zbus::connection::Builder::address(address.as_str())
        .build()
        .await
        .map_err(|e| PlatformError::Backend(format!("the accessibility bus at {address}: {e}")))
}

/// Handles of objects seen, by generation (one per snapshot).
#[derive(Default)]
struct Handles {
    by_id: HashMap<u64, (ObjRef, u64)>,
    generation: u64,
}

impl Handles {
    fn insert(&mut self, obj: &ObjRef) -> NativeHandle {
        let id = obj.identity();
        self.by_id.insert(id, (obj.clone(), self.generation));
        NativeHandle(id)
    }

    fn get(&self, h: NativeHandle) -> Option<ObjRef> {
        self.by_id.get(&h.0).map(|(o, _)| o.clone())
    }

    fn next_generation(&mut self) {
        self.generation += 1;
        if self.by_id.len() > MAX_HANDLES {
            let keep = self.generation.saturating_sub(2);
            self.by_id.retain(|_, (_, g)| *g >= keep);
        }
    }
}

/// What deskmage knows of an app (by bus name; a bus name is never
/// reused while the bus runs).
#[derive(Clone, Debug, Default)]
struct AppInfo {
    pid: Option<u32>,
    name: String,
    identity: Option<String>,
}

struct Inner {
    conn: OnceCell<Connection>,
    handles: Mutex<Handles>,
    apps: Mutex<HashMap<String, AppInfo>>,
    /// The apps whose changes reach the router (bus names, most recent
    /// last).
    watched: Mutex<Vec<String>>,
    /// The object that last gained focus, from events.
    focus: Mutex<Option<ObjRef>>,
    max_depth: u32,
    max_elements: usize,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Inner {
    async fn conn(&self) -> PlatformResult<Connection> {
        self.conn.get_or_try_init(connect_bus).await.cloned()
    }

    async fn app(&self, conn: &Connection, bus: &str) -> AppInfo {
        if let Some(a) = lock(&self.apps).get(bus) {
            return a.clone();
        }
        let (pid, name) = tokio::join!(
            pid_of(conn, bus),
            property::<String>(conn, bus, ROOT_PATH, ACCESSIBLE, "Name")
        );
        let pid = pid.ok();
        let info = AppInfo {
            pid,
            name: name.unwrap_or_default(),
            identity: pid.and_then(apps::app_identity),
        };
        let mut apps = lock(&self.apps);
        if apps.len() > 256 {
            apps.clear();
        }
        apps.insert(bus.to_string(), info.clone());
        info
    }

    async fn context(&self, conn: &Connection, bus: &str, window: Option<String>) -> AppContext {
        let a = self.app(conn, bus).await;
        AppContext {
            name: if a.name.is_empty() {
                a.identity.clone().unwrap_or_default()
            } else {
                a.name
            },
            bundle_id: a.identity,
            pid: a.pid.and_then(|p| i32::try_from(p).ok()),
            window_title: window.filter(|w| !w.is_empty()),
            url: None,
        }
    }

    fn watch_app(&self, bus: &str) {
        let mut w = lock(&self.watched);
        w.retain(|b| b != bus);
        w.push(bus.to_string());
        if w.len() > MAX_WATCHED {
            w.remove(0);
        }
    }

    async fn live(&self, conn: &Connection, obj: &ObjRef) -> PlatformResult<LiveElement> {
        let (info, parent_label) = tokio::join!(read_node(conn, obj), async {
            let p = parent(conn, obj).await?;
            property::<String>(conn, &p.bus, &p.path, ACCESSIBLE, "Name")
                .await
                .ok()
                .filter(|n| !n.is_empty())
        });
        let info = info?;
        let app = self.context(conn, &obj.bus, None).await;
        Ok(live_element(obj, info, app, parent_label))
    }

    async fn snapshot(
        &self,
        scope: ObserveScope,
        pinned: Option<i32>,
    ) -> PlatformResult<Vec<RawSnapshot>> {
        let conn = self.conn().await?;
        let pid = scope.pid.or(pinned);
        let (root, active) = match pid {
            Some(pid) => {
                let pid = u32::try_from(pid)
                    .map_err(|_| PlatformError::NotFound(format!("pid {pid}")))?;
                (app_for_pid(&conn, pid).await?, None)
            }
            None => {
                let (w, info) = active_window(&conn)
                    .await?
                    .ok_or_else(|| PlatformError::NotFound("no window is active".into()))?;
                (w.app_root(), Some(info.name))
            }
        };
        let depth = scope.max_depth.unwrap_or(self.max_depth);
        let walked = walk(
            &conn,
            root.clone(),
            depth,
            self.max_elements,
            scope.visible_only,
        )
        .await?;
        let title = active.or_else(|| {
            walked
                .iter()
                .find(|w| roles::is_window(w.info.role) && w.info.states.has(state::ACTIVE))
                .map(|w| w.info.name.clone())
        });
        let mut app = self.context(&conn, &root.bus, title).await;
        if let Some(doc) = walked
            .iter()
            .find(|w| w.info.role == role::DOCUMENT_WEB && w.info.has(DOCUMENT))
        {
            app.url = document_url(&conn, &doc.obj).await;
        }
        self.watch_app(&root.bus);
        let mut handles = lock(&self.handles);
        let elements = walked
            .iter()
            .map(|w| RawElement {
                handle: handles.insert(&w.obj),
                identity: w.obj.identity(),
                role: roles::role_of(w.info.role, w.info.states),
                label: w.info.name.clone(),
                value: w.info.value.clone(),
                frame: w.info.extents.unwrap_or_default(),
                enabled: w.info.states.enabled(),
                focused: w.info.states.focused(),
                secure: w.info.secure(),
                parent: w.parent,
            })
            .collect();
        handles.next_generation();
        Ok(vec![RawSnapshot {
            source: ElementSource::Ax,
            app,
            elements,
        }])
    }

    async fn focused(&self) -> PlatformResult<Option<LiveElement>> {
        let conn = self.conn().await?;
        let tracked = lock(&self.focus).clone();
        if let Some(obj) = tracked
            && let Ok(el) = self.live(&conn, &obj).await
            && el.focused
        {
            return Ok(Some(el));
        }
        let Some((window, _)) = active_window(&conn).await? else {
            return Ok(None);
        };
        let walked = walk(&conn, window, 64, self.max_elements, true).await?;
        let Some(w) = walked.iter().rev().find(|w| w.info.states.focused()) else {
            return Ok(None);
        };
        *lock(&self.focus) = Some(w.obj.clone());
        self.live(&conn, &w.obj).await.map(Some)
    }

    async fn hit_test(&self, at: Point) -> PlatformResult<Option<LiveElement>> {
        let conn = self.conn().await?;
        let Some((window, info)) = active_window(&conn).await? else {
            return Ok(None);
        };
        if info.extents.is_some_and(|r| !r.contains(at)) {
            return Ok(None);
        }
        let obj = object_at(&conn, window, at).await;
        lock(&self.handles).insert(&obj);
        self.live(&conn, &obj).await.map(Some)
    }

    async fn frontmost(&self) -> PlatformResult<AppContext> {
        let conn = self.conn().await?;
        let (window, info) = active_window(&conn)
            .await?
            .ok_or_else(|| PlatformError::NotFound("no window is active".into()))?;
        Ok(self.context(&conn, &window.bus, Some(info.name)).await)
    }

    /// Follow events: focus always; the watched apps' (or `only`'s)
    /// changes into `router`.
    async fn follow(
        self: Arc<Self>,
        router: Option<Arc<EventRouter>>,
        only: Option<u32>,
    ) -> PlatformResult<()> {
        let conn = self.conn().await?;
        for class in events::REGISTERED {
            let _: PlatformResult<()> = call(
                &conn,
                REGISTRY,
                REGISTRY_PATH,
                "org.a11y.atspi.Registry",
                "RegisterEvent",
                &(*class, Vec::<String>::new(), ""),
            )
            .await;
        }
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut readers = JoinSet::new();
        for iface in events::INTERFACES {
            let rule = zbus::MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .interface(*iface)
                .build()
                .map_err(|e| PlatformError::Backend(format!("match rule: {e}")))?;
            let mut stream = zbus::MessageStream::for_match_rule(rule, &conn, None)
                .await
                .map_err(|e| crate::dbus::from_zbus(e, "AddMatch"))?;
            let tx = tx.clone();
            readers.spawn(async move {
                while let Some(Ok(msg)) = next_message(&mut stream).await {
                    if tx.send(msg).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        while let Some(msg) = rx.recv().await {
            let h = msg.header();
            let (Some(sender), Some(path), Some(iface), Some(member)) =
                (h.sender(), h.path(), h.interface(), h.member())
            else {
                continue;
            };
            let (detail, detail1) = events::detail(&msg.body());
            let signal = Signal {
                obj: ObjRef::new(sender.as_str(), path.as_str()),
                iface: iface.to_string(),
                member: member.to_string(),
                detail,
                detail1,
            };
            self.on_signal(&conn, &signal, router.as_deref(), only)
                .await;
        }
        Ok(())
    }
}

/// One AT-SPI event signal.
#[derive(Clone, Debug)]
struct Signal {
    obj: ObjRef,
    iface: String,
    member: String,
    detail: String,
    detail1: i32,
}

impl Inner {
    /// Track focus; pass the event on if it is from a watched app (or from
    /// `only`). Returns what was routed.
    async fn on_signal(
        &self,
        conn: &Connection,
        s: &Signal,
        router: Option<&EventRouter>,
        only: Option<u32>,
    ) -> Option<AxNotification> {
        if events::gains_focus(&s.member, &s.detail, s.detail1) {
            *lock(&self.focus) = Some(s.obj.clone());
        }
        let router = router?;
        let n = events::notification(&s.iface, &s.member, &s.detail, s.detail1)?;
        let pid = match only {
            Some(pid) => {
                if self.app(conn, &s.obj.bus).await.pid != Some(pid) {
                    return None;
                }
                Some(pid)
            }
            None => {
                if !lock(&self.watched).contains(&s.obj.bus) {
                    return None;
                }
                self.app(conn, &s.obj.bus).await.pid
            }
        };
        route(router, n.clone(), &s.obj, pid);
        Some(n)
    }
}

fn route(router: &EventRouter, n: AxNotification, obj: &ObjRef, pid: Option<u32>) {
    router.ax_notification(
        ElementSource::Ax,
        n,
        Some(obj.identity()),
        pid.and_then(|p| i32::try_from(p).ok()),
    );
}

/// A web document's address (Firefox calls it `DocURL`, Chromium `URI`).
async fn document_url(conn: &Connection, doc: &ObjRef) -> Option<String> {
    for key in ["DocURL", "URI"] {
        let v: PlatformResult<String> = call(
            conn,
            &doc.bus,
            &doc.path,
            DOCUMENT,
            "GetAttributeValue",
            &(key,),
        )
        .await;
        if let Ok(v) = v
            && !v.is_empty()
        {
            return Some(v);
        }
    }
    None
}

fn live_element(
    obj: &ObjRef,
    info: NodeInfo,
    app: AppContext,
    parent_label: Option<String>,
) -> LiveElement {
    LiveElement {
        role: roles::role_of(info.role, info.states),
        secure: info.secure(),
        label: info.name,
        value: info.value,
        frame: info.extents.unwrap_or_default(),
        enabled: info.states.enabled(),
        focused: info.states.focused(),
        parent_label,
        autocomplete: None,
        input_type: None,
        identity: obj.identity(),
        handle: NativeHandle(obj.identity()),
        app,
    }
}

/// The Linux accessibility backend.
pub struct LinuxAccessibility {
    bus: BusThread,
    inner: Arc<Inner>,
    scope: Option<i32>,
    following: Mutex<Option<StreamHandle>>,
}

impl std::fmt::Debug for LinuxAccessibility {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinuxAccessibility")
            .field("scope", &self.scope)
            .finish()
    }
}

impl LinuxAccessibility {
    /// The backend for the whole desktop. Nothing connects until first use.
    pub fn new() -> PlatformResult<Self> {
        Ok(Self::with_bus(BusThread::start("deskmage-atspi")?, None))
    }

    /// Only ever observes and acts in `pid`.
    pub fn scoped_to(pid: i32) -> PlatformResult<Self> {
        let mut a = Self::new()?;
        a.scope = Some(pid);
        Ok(a)
    }

    /// Over a connection already made on `bus`'s thread (tests).
    fn with_bus(bus: BusThread, conn: Option<Connection>) -> Self {
        LinuxAccessibility {
            bus,
            inner: Arc::new(Inner {
                conn: OnceCell::new_with(conn),
                handles: Mutex::new(Handles::default()),
                apps: Mutex::new(HashMap::new()),
                watched: Mutex::new(Vec::new()),
                focus: Mutex::new(None),
                max_depth: 64,
                max_elements: 5000,
            }),
            scope: None,
            following: Mutex::new(None),
        }
    }

    pub fn scope(&self) -> Option<i32> {
        self.scope
    }

    /// The process owning the active window, waiting for the answer. For
    /// callers off the accessibility thread that cannot await (input on
    /// Wayland, where only accessibility knows the active window).
    pub fn active_pid_blocking(&self) -> PlatformResult<Option<i32>> {
        let inner = self.inner.clone();
        match self.bus.block(async move { inner.frontmost().await }) {
            Ok(app) => Ok(app.pid),
            Err(PlatformError::NotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Follow focus, and deliver the changes of the apps this backend
    /// observes to `router` (token invalidation, wake-ups).
    pub fn attach(&self, router: Arc<EventRouter>) {
        let only = self.scope.and_then(|p| u32::try_from(p).ok());
        let task = self
            .bus
            .spawn(self.inner.clone().follow(Some(router), only));
        *lock(&self.following) = Some(StreamHandle::new(move || task.abort()));
    }

    /// Password fields on screen within `region`, for the capture mask.
    /// With `screen_coords` false (Wayland), extents are not screen
    /// positions: any password field on screen is an error, so no
    /// screenshot is taken while one shows.
    ///
    /// An app that cannot be seen in full (too large, or parts of it not
    /// answering) has its windows masked whole; where those cannot be
    /// placed either, or on Wayland, or when an app does not answer at
    /// all, this is an error: no screenshot, rather than one that might
    /// show a password field.
    pub async fn secure_fields(
        &self,
        region: Rect,
        screen_coords: bool,
    ) -> PlatformResult<Vec<Rect>> {
        let inner = self.inner.clone();
        let (depth, max) = (inner.max_depth, inner.max_elements);
        self.bus
            .run(async move {
                let conn = inner.conn().await?;
                let mut set = JoinSet::new();
                for app in apps(&conn).await? {
                    let conn = conn.clone();
                    set.spawn(async move {
                        let bus = app.bus.clone();
                        (bus, walk_whole(&conn, app, depth, max).await)
                    });
                }
                let refused = |why: String| {
                    PlatformError::PermissionDenied(format!(
                        "{why}; deskmage takes no screenshot while it shows"
                    ))
                };
                let mut rects = Vec::new();
                while let Some(r) = set.join_next().await {
                    let (bus, walked) =
                        r.map_err(|e| PlatformError::Backend(format!("password field walk: {e}")))?;
                    let walked = match walked {
                        Ok(w) => w,
                        // It left the bus, and the screen, meanwhile.
                        Err(PlatformError::ElementGone) => continue,
                        Err(e) => {
                            return Err(refused(format!(
                                "the app at {bus} on the accessibility bus does not answer ({e}), \
                                 so a password field of its may be on screen"
                            )));
                        }
                    };
                    for w in walked.nodes.iter().filter(|w| w.info.secure()) {
                        if !screen_coords {
                            return Err(refused(
                                "a password field is on screen and Wayland does not say where"
                                    .into(),
                            ));
                        }
                        let Some(r) = w.info.extents else {
                            return Err(refused(
                                "a password field is on screen but its app does not say where"
                                    .into(),
                            ));
                        };
                        if r.intersects(&region) {
                            rects.push(r);
                        }
                    }
                    let Some(missed) = walked.missed else {
                        continue;
                    };
                    // The app's windows (the walk's first level) all
                    // known: mask them whole.
                    let unseen = || {
                        refused(format!(
                            "the app at {bus} could not be read in full (too large, or not \
                             answering), so a password field of its may be on screen"
                        ))
                    };
                    if !screen_coords || missed < 2 {
                        return Err(unseen());
                    }
                    for w in walked.nodes.iter().filter(|w| w.parent == Some(0)) {
                        let r = w.info.extents.ok_or_else(unseen)?;
                        if r.intersects(&region) {
                            rects.push(r);
                        }
                    }
                }
                Ok(rects)
            })
            .await
    }

    /// The apps with a window on screen (showing, not minimized), by
    /// identity and by name. Where windows cannot be located (Wayland),
    /// a screenshot is refused while a credential store is among them.
    /// An app that does not say whether it shows a window counts as
    /// showing one; one that cannot be named either is an error.
    pub async fn showing_apps(&self) -> PlatformResult<Vec<String>> {
        let inner = self.inner.clone();
        self.bus
            .run(async move {
                let conn = inner.conn().await?;
                let mut set = JoinSet::new();
                for app in apps(&conn).await? {
                    let conn = conn.clone();
                    set.spawn(async move {
                        let shown = app_shown(&conn, &app).await;
                        shown.map(|known| (app.bus, known))
                    });
                }
                let mut out = Vec::new();
                while let Some(r) = set.join_next().await {
                    let r =
                        r.map_err(|e| PlatformError::Backend(format!("listing the apps: {e}")))?;
                    let Some((bus, known)) = r else { continue };
                    let a = inner.app(&conn, &bus).await;
                    if !known && a.identity.is_none() && a.name.is_empty() {
                        return Err(PlatformError::PermissionDenied(format!(
                            "the app at {bus} on the accessibility bus does not answer and \
                             cannot be named, so it may be a password manager; deskmage takes \
                             no screenshot while it shows"
                        )));
                    }
                    out.extend(a.identity);
                    if !a.name.is_empty() {
                        out.push(a.name);
                    }
                }
                Ok(out)
            })
            .await
    }

    fn object(&self, h: NativeHandle) -> PlatformResult<ObjRef> {
        lock(&self.inner.handles)
            .get(h)
            .ok_or(PlatformError::ElementGone)
    }
}

/// `obj` must belong to the scoped app, if there is one.
async fn in_scope(
    inner: &Inner,
    conn: &Connection,
    obj: &ObjRef,
    scope: Option<i32>,
) -> PlatformResult<()> {
    let Some(pid) = scope else { return Ok(()) };
    let app = inner.app(conn, &obj.bus).await;
    if app.pid.and_then(|p| i32::try_from(p).ok()) == Some(pid) {
        Ok(())
    } else {
        Err(PlatformError::PermissionDenied(format!(
            "that element is outside the app deskmage is scoped to (pid {pid})"
        )))
    }
}

impl PlatformAccessibility for LinuxAccessibility {
    fn name(&self) -> &'static str {
        "linux-atspi"
    }

    fn snapshot<'a>(&'a self, scope: &'a ObserveScope) -> PlatformFuture<'a, Vec<RawSnapshot>> {
        let (inner, scope, pinned) = (self.inner.clone(), scope.clone(), self.scope);
        Box::pin(
            self.bus
                .run(async move { inner.snapshot(scope, pinned).await }),
        )
    }

    fn read_live(&self, handle: NativeHandle) -> PlatformFuture<'_, LiveElement> {
        Box::pin(async move {
            let obj = self.object(handle)?;
            let inner = self.inner.clone();
            self.bus
                .run(async move {
                    let conn = inner.conn().await?;
                    inner.live(&conn, &obj).await
                })
                .await
        })
    }

    fn perform(&self, handle: NativeHandle, op: ElementOp) -> PlatformFuture<'_, ()> {
        Box::pin(async move {
            let obj = self.object(handle)?;
            let (inner, scope) = (self.inner.clone(), self.scope);
            self.bus
                .run(async move {
                    let conn = inner.conn().await?;
                    in_scope(&inner, &conn, &obj, scope).await?;
                    perform(&conn, &obj, op).await
                })
                .await
        })
    }

    fn focused(&self) -> PlatformFuture<'_, Option<LiveElement>> {
        let inner = self.inner.clone();
        Box::pin(self.bus.run(async move { inner.focused().await }))
    }

    fn hit_test(&self, at: Point) -> PlatformFuture<'_, Option<LiveElement>> {
        let inner = self.inner.clone();
        Box::pin(self.bus.run(async move { inner.hit_test(at).await }))
    }

    fn frontmost(&self) -> PlatformFuture<'_, AppContext> {
        let inner = self.inner.clone();
        Box::pin(self.bus.run(async move { inner.frontmost().await }))
    }

    fn open_app<'a>(&'a self, name: &'a str) -> PlatformFuture<'a, AppContext> {
        let (inner, name) = (self.inner.clone(), name.to_string());
        Box::pin(self.bus.run(async move { open_app(&inner, &name).await }))
    }

    fn navigate<'a>(&'a self, url: &'a str) -> PlatformFuture<'a, Option<AppContext>> {
        let url = url.to_string();
        Box::pin(async move { open_url(&url).await.map(|()| None) })
    }

    fn watch(&self, pid: i32, router: Arc<EventRouter>) -> PlatformResult<StreamHandle> {
        let pid = u32::try_from(pid).map_err(|_| PlatformError::NotFound(format!("pid {pid}")))?;
        let task = self
            .bus
            .spawn(self.inner.clone().follow(Some(router), Some(pid)));
        Ok(StreamHandle::new(move || task.abort()))
    }
}

/// Start the app named `name` (a desktop id or name) and wait, on the
/// registry's own events, until it is on the accessibility bus. A running
/// single-instance app is activated by the launch instead.
async fn open_app(inner: &Inner, name: &str) -> PlatformResult<AppContext> {
    let dirs = apps::application_dirs(|k| std::env::var(k).ok());
    let app = apps::find_desktop_app(&dirs, name).ok_or_else(|| {
        PlatformError::NotFound(format!("no installed application is called {name:?}"))
    })?;
    let conn = inner.conn().await?;
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface("org.a11y.atspi.Event.Object")
        .member("ChildrenChanged")
        .path(ROOT_PATH)
        .build()
        .map_err(|e| PlatformError::Backend(format!("match rule: {e}")))?;
    let mut added = zbus::MessageStream::for_match_rule(rule, &conn, None)
        .await
        .map_err(|e| crate::dbus::from_zbus(e, "AddMatch"))?;
    let before: Vec<ObjRef> = apps(&conn).await?;
    launch(&app).await?;
    let wanted = |a: &AppInfo| {
        let id = app.id.to_lowercase();
        let short = id.rsplit('.').next().unwrap_or(&id).to_string();
        let candidates = [a.identity.clone().unwrap_or_default(), a.name.clone()];
        candidates
            .iter()
            .map(|c| c.to_lowercase())
            .any(|c| !c.is_empty() && (c == id || c == short || c == app.name.to_lowercase()))
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        for root in apps(&conn).await? {
            let info = inner.app(&conn, &root.bus).await;
            if wanted(&info)
                && (!before.contains(&root) || active_app(&conn).await == Some(root.bus.clone()))
            {
                return Ok(inner.context(&conn, &root.bus, None).await);
            }
        }
        match tokio::time::timeout_at(deadline, next_message(&mut added)).await {
            Ok(Some(_)) => continue,
            Ok(None) => break,
            Err(_) => break,
        }
    }
    // Already running and not activated in a way AT-SPI shows: report
    // it rather than waiting on.
    for root in before {
        let info = inner.app(&conn, &root.bus).await;
        if wanted(&info) {
            return Ok(inner.context(&conn, &root.bus, None).await);
        }
    }
    Err(PlatformError::Timeout(format!(
        "{} did not appear on the accessibility bus",
        app.name
    )))
}

async fn active_app(conn: &Connection) -> Option<String> {
    active_window(conn).await.ok().flatten().map(|(w, _)| w.bus)
}

/// Launch a desktop app as the desktop would: `gio launch`, else
/// `gtk-launch`.
async fn launch(app: &apps::DesktopApp) -> PlatformResult<()> {
    let (path, id) = (app.path.clone(), app.id.clone());
    tokio::task::spawn_blocking(move || {
        let tries: [(&str, Vec<std::ffi::OsString>); 2] = [
            ("gio", vec!["launch".into(), path.into_os_string()]),
            ("gtk-launch", vec![id.into()]),
        ];
        let mut last = String::from("neither gio nor gtk-launch is installed");
        for (program, args) in tries {
            match std::process::Command::new(program)
                .args(&args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .output()
            {
                Ok(o) if o.status.success() => return Ok(()),
                Ok(o) => last = format!("{program}: {}", String::from_utf8_lossy(&o.stderr).trim()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => last = format!("{program}: {e}"),
            }
        }
        Err(PlatformError::Backend(format!(
            "could not launch the app: {last}"
        )))
    })
    .await
    .map_err(|e| PlatformError::Backend(format!("launch: {e}")))?
}

/// Open `url` with the desktop's handler for it (`xdg-open`).
async fn open_url(url: &str) -> PlatformResult<()> {
    let scheme = url.split(':').next().unwrap_or("").to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https" | "mailto" | "file") {
        return Err(PlatformError::unsupported(format!(
            "opening {scheme}: addresses (only web, mail and file addresses are opened)"
        )));
    }
    let url = url.to_string();
    tokio::task::spawn_blocking(move || {
        let status = std::process::Command::new("xdg-open")
            .arg(&url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map_err(|e| PlatformError::Unsupported(format!("xdg-open: {e}")))?;
        status
            .success()
            .then_some(())
            .ok_or_else(|| PlatformError::Backend(format!("xdg-open {url} failed ({status})")))
    })
    .await
    .map_err(|e| PlatformError::Backend(format!("open: {e}")))?
}

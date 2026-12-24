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
//!   key on. GTK 4 says so of one kind of password field only, so there a
//!   field is one too if it draws dots or its label names a password.
//! * Toolkits send events only once someone registers for them with the
//!   registry; deskmage does when it is attached, then follows focus
//!   (for [`focused`](PlatformAccessibility::focused)) and passes the
//!   watched apps' changes to the [`EventRouter`].
//!
//! What AT-SPI cannot do is reported `Unsupported`, and the engine falls
//! back to input: scrolling by an amount, and raising a window.
//!
//! **GTK 4** gives positions in the window only. On X11 the window's own
//! is added to them ([`layout`]).
//!
//! **Wayland.** Clients do not learn where their windows are, so all
//! positions are relative to the window there. Frames are then right
//! within a window but not on the screen: hit-testing and pointer actions
//! are unreliable, and a screenshot is refused while a password field
//! shows (see [`LinuxAccessibility::secure_fields`]). Semantic actions
//! (press, set value, insert text, focus) are unaffected.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use deskmage_core::events::{AxNotification, EventRouter};
use deskmage_core::firewall::names_a_password;
use deskmage_core::geometry::{Point, Rect};
use deskmage_core::platform::{
    ElementOp, LiveElement, ObserveScope, PlatformAccessibility, PlatformError, PlatformFuture,
    PlatformResult, StreamHandle, date_command,
};
use deskmage_core::snapshot::{
    AppContext, ElementSource, NativeHandle, RawElement, RawSnapshot, Role,
};
use tokio::sync::OnceCell;
use tokio::task::JoinSet;
use zbus::{Connection, OwnedObjectPath, OwnedVariant, Variant};

use crate::dbus::{BusThread, CALL_TIMEOUT, call, next_message, property};
use crate::session::{DisplayKind, Session};
use crate::windows::{Place, Window, Windows, X11Windows, fits};
use roles::{States, role, state};

pub mod apps;
pub mod events;
pub mod layout;
mod open;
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
pub const APPLICATION: &str = "org.a11y.atspi.Application";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const DBUS: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";

/// `ATSPI_COORD_TYPE_SCREEN` and `ATSPI_COORD_TYPE_WINDOW`.
pub const COORD_SCREEN: u32 = 0;
pub const COORD_WINDOW: u32 = 1;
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
    /// Where it is (`None`: no Component interface, empty, or not known).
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

/// Whether the GTK 4 field `obj` draws something else than its text. GTK
/// hands out the text all the same, and gives the role of a password field
/// to `GtkPasswordEntry` only (not to an entry with hidden text, or
/// libadwaita's password row). So ask for what is drawn, first: a field
/// that does not say counts as hiding it.
async fn draws_dots(conn: &Connection, obj: &ObjRef) -> bool {
    /// `ATSPI_TEXT_GRANULARITY_PARAGRAPH`: all of a one-line field.
    const PARAGRAPH: u32 = 4;
    let (b, p) = (obj.bus.as_str(), obj.path.as_str());
    let (drawn, count) = tokio::join!(
        call::<_, (String, i32, i32)>(conn, b, p, TEXT, "GetStringAtOffset", &(0i32, PARAGRAPH)),
        property::<i32>(conn, b, p, TEXT, "CharacterCount"),
    );
    match (drawn, count) {
        (Ok((drawn, _, _)), Ok(count)) => hidden_by(&drawn, count),
        _ => true,
    }
}

/// Whether `drawn` stands for a text of `count` characters without showing
/// it: one symbol over and over ("•••"), or nothing.
fn hidden_by(drawn: &str, count: i32) -> bool {
    let mut chars = drawn.chars();
    match chars.next() {
        None => count > 0,
        Some(first) => !first.is_alphanumeric() && chars.all(|c| c == first),
    }
}

/// Read one object: role, states, name, interfaces in parallel, then its
/// extents (on the screen; in its window with `gtk4`), value and (unnamed
/// inputs) label.
pub async fn read_node(conn: &Connection, obj: &ObjRef, gtk4: bool) -> PlatformResult<NodeInfo> {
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
    if gtk4 && info.role == role::MENU {
        // The open menu itself, not the title that opens one.
        info.role = role::POPUP_MENU;
    }
    let coords = if gtk4 { COORD_WINDOW } else { COORD_SCREEN };
    let extents = async {
        if !info.has(COMPONENT) {
            return None;
        }
        call::<_, (i32, i32, i32, i32)>(conn, b, p, COMPONENT, "GetExtents", &(coords,))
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
    let may_hide = gtk4
        && matches!(info.role, role::TEXT | role::ENTRY)
        && info.has(TEXT)
        && !info.states.has(state::MULTI_LINE);
    let dots = async { may_hide && draws_dots(conn, obj).await };
    let value = async {
        match may_hide {
            true => None,
            false => read_value(conn, obj, &info).await,
        }
    };
    let (extents, label, dots, value) = tokio::join!(extents, label, dots, value);
    info.extents = extents;
    info.value = value;
    if let Some(l) = label {
        info.name = l;
    }
    if may_hide {
        if dots || names_a_password(&info.name) {
            info.role = role::PASSWORD_TEXT;
        }
        info.value = read_value(conn, obj, &info).await;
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

/// How deep and how far a name is looked for.
const NAME_DEPTH: u32 = 6;
const NAME_OBJECTS: usize = 64;

/// Whether an object without a name goes by the text in it: what a list is
/// made of, and buttons. A person knows them by nothing else.
fn goes_by_its_text(n: &NodeInfo) -> bool {
    n.name.trim().is_empty()
        && matches!(
            n.role,
            role::LIST_ITEM
                | role::TREE_ITEM
                | role::TABLE_ROW
                | role::TABLE_CELL
                | role::BUTTON
                | role::TOGGLE_BUTTON
                | role::PUSH_BUTTON_MENU
                | role::RADIO_BUTTON
                | role::LINK
        )
}

/// The text in `nodes[of]`, for a name: the first that is more than the
/// initials in somebody's picture, else the first. (What is in a node
/// follows it.)
fn text_inside(nodes: &[Walked], of: usize) -> Option<&str> {
    let mut depth = vec![0u32; 1];
    let mut first = None;
    for (at, n) in nodes.iter().enumerate().skip(of + 1) {
        let Some(up) = n
            .parent
            .and_then(|p| (p as usize).checked_sub(of))
            .and_then(|p| depth.get(p).copied())
        else {
            break;
        };
        depth.push(up + 1);
        debug_assert_eq!(depth.len(), at - of + 1);
        let text = n.info.name.trim();
        if up >= NAME_DEPTH
            || text.is_empty()
            || roles::role_of(n.info.role, n.info.states) != Role::StaticText
        {
            continue;
        }
        if text.chars().count() > 2 {
            return Some(text);
        }
        first = first.or(Some(text));
    }
    first
}

/// Names what [`goes_by_its_text`], in a whole walk.
fn name_by_text(nodes: &mut [Walked]) {
    for i in 0..nodes.len() {
        if goes_by_its_text(&nodes[i].info)
            && let Some(name) = text_inside(nodes, i).map(str::to_string)
        {
            nodes[i].info.name = name;
        }
    }
}

/// What a menu is made of: selected there is what the pointer is on.
fn in_menu(r: u32) -> bool {
    matches!(
        r,
        role::MENU | role::MENU_ITEM | role::CHECK_MENU_ITEM | role::RADIO_MENU_ITEM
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
            // GTK 4 calls a toggle button that is down pressed.
            if info.states.has(state::CHECKED) || info.states.has(state::PRESSED) {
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
    let (bus, path) = (target.bus.as_str(), target.path.as_str());
    let name = property::<String>(conn, bus, path, ACCESSIBLE, "Name").await;
    if let Some(n) = name.ok().filter(|n| !n.trim().is_empty()) {
        return Some(n);
    }
    // The labels in GTK 4's menus have no name, only their text.
    let text = call::<_, String>(conn, bus, path, TEXT, "GetText", &(0i32, 200i32)).await;
    text.ok()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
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
/// objects at most, each read as [`read_node`] does. With `visible_only`,
/// an object that is not on screen is left out with everything under it
/// (the root is always kept). An object that goes away mid-walk is skipped;
/// the root going is an error.
pub async fn walk(
    conn: &Connection,
    root: ObjRef,
    max_depth: u32,
    max: usize,
    visible_only: bool,
    gtk4: bool,
) -> PlatformResult<Vec<Walked>> {
    let reach = Reach {
        max_depth,
        max,
        visible_only,
        in_view: None,
        probe_beyond: false,
        gtk4,
    };
    walk_tree(conn, root, reach).await.map(|w| w.nodes)
}

/// The on-screen objects under `root` that are in view: without those
/// scrolled out of their window or scroll area, which GTK says are on the
/// screen too. (A calendar has a year of them.) `popups` are the app's open
/// popups. GTK 4 gives positions in one as if it lay over the control that
/// opened it, so it may seem to stick out of the window.
pub async fn walk_in_view(
    conn: &Connection,
    root: ObjRef,
    max_depth: u32,
    max: usize,
    gtk4: bool,
    popups: &[Rect],
) -> PlatformResult<Vec<Walked>> {
    let reach = Reach {
        max_depth,
        max,
        visible_only: true,
        in_view: Some(popups),
        probe_beyond: false,
        gtk4,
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
    gtk4: bool,
) -> PlatformResult<Walk> {
    let reach = Reach {
        max_depth,
        max,
        visible_only: true,
        in_view: None,
        probe_beyond: true,
        gtk4,
    };
    walk_tree(conn, root, reach).await
}

/// How far a walk goes.
#[derive(Clone, Copy, Debug)]
struct Reach<'a> {
    max_depth: u32,
    max: usize,
    visible_only: bool,
    /// Only what is in view, and the popups that are open.
    in_view: Option<&'a [Rect]>,
    /// Ask the objects at `max_depth` for children too, to know whether
    /// any were left out.
    probe_beyond: bool,
    /// The app is made with GTK 4.
    gtk4: bool,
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

/// The part of the window that what is inside `node` shows in, if `outer` is
/// the part for `node`. `None`: all of it, as far as is known.
fn view_inside(node: &NodeInfo, outer: Option<Rect>, popups: &[Rect]) -> Option<Rect> {
    let own = node.extents.filter(|r| !r.is_empty());
    match node.role {
        role::SCROLL_PANE | role::VIEWPORT => match (outer, own) {
            (Some(a), Some(b)) => a.intersection(&b).or(Some(b)),
            (a, b) => a.or(b),
        },
        r if roles::is_window(r) => own,
        // These open beside what they belong to.
        role::MENU | role::POPUP_MENU | role::COMBO_BOX | role::TOOL_TIP => None,
        _ if own.is_some_and(|r| popups.iter().any(|p| fits(*p, r).is_some())) => None,
        _ => outer,
    }
}

/// GTK 3 lists the columns of a table that are hidden, too: as cells that say
/// they are showing, and have no size.
fn is_hidden_cell(n: &NodeInfo) -> bool {
    n.role == role::TABLE_CELL && n.has(COMPONENT) && n.extents.is_none()
}

/// Each object is visited once: a tree that leads back into itself ends.
async fn walk_tree(conn: &Connection, root: ObjRef, reach: Reach<'_>) -> PlatformResult<Walk> {
    let mut walk = Walk::default();
    let mut seen: HashSet<ObjRef> = HashSet::from([root.clone()]);
    let mut level: Vec<(ObjRef, Option<u32>, Option<Rect>)> = vec![(root, None, None)];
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
            for (i, (obj, parent, view)) in chunk.iter().cloned().enumerate() {
                let conn = conn.clone();
                let Reach {
                    visible_only,
                    probe_beyond,
                    gtk4,
                    ..
                } = reach;
                set.spawn(async move {
                    let info = read_node(&conn, &obj, gtk4).await;
                    let shown = |n: &NodeInfo| {
                        n.states.on_screen()
                            && !is_hidden_cell(n)
                            && n.extents
                                .filter(|r| !r.is_empty())
                                .zip(view)
                                .is_none_or(|(r, v)| r.intersects(&v))
                    };
                    let open = !visible_only || parent.is_none() || info.as_ref().is_ok_and(shown);
                    let kids = if info.is_ok() && open && (expand || probe_beyond) {
                        Some(children(&conn, &obj).await)
                    } else {
                        None
                    };
                    (i, obj, parent, view, info, open, kids)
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
            for (_, obj, parent, view, info, open, kids) in got {
                let info = match info {
                    Ok(i) => i,
                    Err(e) if parent.is_none() => return Err(e),
                    Err(PlatformError::ElementGone) => continue,
                    Err(_) => {
                        walk.miss(depth);
                        continue;
                    }
                };
                if !open {
                    continue;
                }
                if walk.nodes.len() >= reach.max {
                    walk.miss(depth);
                    break 'walk;
                }
                let idx = walk.nodes.len() as u32;
                let inside = reach
                    .in_view
                    .and_then(|popups| view_inside(&info, view, popups));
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
                            .map(|k| (k, Some(idx), inside)),
                    ),
                }
            }
        }
        level = next;
        depth += 1;
    }
    walk.nodes = as_read(walk.nodes);
    Ok(walk)
}

/// The objects of a walk as a person reads them: each one, then what is in
/// it. (The walk itself goes level by level, which is faster.) Without
/// this, a button's text or a field's caption is far away from it.
fn as_read(nodes: Vec<Walked>) -> Vec<Walked> {
    let mut inside: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    let mut to_do: Vec<usize> = Vec::new();
    for (i, n) in nodes.iter().enumerate() {
        match n.parent {
            Some(p) => inside[p as usize].push(i),
            None => to_do.push(i),
        }
    }
    for (n, kids) in nodes.iter().zip(&mut inside) {
        if matches!(n.info.role, role::LIST | role::LIST_BOX) {
            from_the_top(&nodes, kids);
        }
    }
    to_do.reverse();
    let mut place = vec![0u32; nodes.len()];
    let mut nodes: Vec<Option<Walked>> = nodes.into_iter().map(Some).collect();
    let mut out = Vec::with_capacity(nodes.len());
    while let Some(i) = to_do.pop() {
        let Some(mut n) = nodes[i].take() else {
            continue;
        };
        place[i] = out.len() as u32;
        n.parent = n.parent.map(|p| place[p as usize]);
        out.push(n);
        to_do.extend(inside[i].iter().rev());
    }
    out
}

/// Puts what is in a list, `kids`, in the order it has on the screen, if
/// one is below the other there. GTK 4 gives a list's headings after all of
/// its rows, and a calendar's "Tomorrow" is then no heading of anything.
/// They may overlap a little, as they do there.
fn from_the_top(nodes: &[Walked], kids: &mut [usize]) {
    let mut placed: Vec<(Rect, usize)> = kids
        .iter()
        .filter_map(|k| Some((nodes[*k].info.extents.filter(|r| !r.is_empty())?, *k)))
        .collect();
    placed.sort_by(|(a, _), (b, _)| a.y.total_cmp(&b.y));
    let below = |w: &[(Rect, usize)]| {
        let (upper, lower) = (w[0].0, w[1].0);
        lower.y >= upper.center().y && upper.max_y() <= lower.center().y
    };
    if placed.len() == kids.len() && placed.windows(2).all(below) {
        for (kid, (_, k)) in kids.iter_mut().zip(placed) {
            *kid = k;
        }
    }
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

/// What the desktop calls the app of `w` (or the app calls itself), and the
/// program it runs.
fn name_of(installed: &apps::Installed, w: &Window) -> (String, Option<String>) {
    let program = w.pid.and_then(apps::app_identity);
    let names: Vec<&str> = w
        .class
        .iter()
        .map(String::as_str)
        .chain(program.as_deref())
        .collect();
    let name = installed
        .name_of(&names)
        .or_else(|| w.class.last().cloned())
        .or_else(|| program.clone())
        .unwrap_or_default();
    (name, program)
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
    Err(not_on_the_bus(&format!("the app with pid {pid}")))
}

fn not_on_the_bus(app: &str) -> PlatformError {
    PlatformError::NotFound(format!(
        "{app} is not on the accessibility bus (Qt apps need \
         QT_LINUX_ACCESSIBILITY_ALWAYS_ON=1, Chromium --force-renderer-accessibility)"
    ))
}

fn nothing_active() -> PlatformError {
    PlatformError::NotFound("no window is active".into())
}

/// GNOME (mutter 43 and later) has this program draw the title bars of the
/// X11 apps that draw none themselves. Each bar is a window that says it
/// is active whenever the app's own is.
const TITLE_BARS: &str = "mutter-x11-frames";

/// Once a window says it is active, how long to wait for the one that the
/// display server has in front to say so too.
const FRONT_WITHIN: Duration = Duration::from_millis(100);

/// The active window (a top-level with the ACTIVE state) of `apps`. Where
/// several say they are, it is the one of the process `front`; if that one
/// does not say so (a sandboxed app has another pid here), the first.
async fn active_window(
    conn: &Connection,
    apps: Vec<ObjRef>,
    front: Option<u32>,
) -> PlatformResult<Option<(ObjRef, NodeInfo)>> {
    let mut set = JoinSet::new();
    for app in apps {
        let conn = conn.clone();
        set.spawn(async move {
            for w in children(&conn, &app).await.unwrap_or_default() {
                let st: PlatformResult<Vec<u32>> =
                    call(&conn, &w.bus, &w.path, ACCESSIBLE, "GetState", &()).await;
                if st.is_ok_and(|s| States::from_words(&s).has(state::ACTIVE)) {
                    let (name, pid) = tokio::join!(
                        property::<String>(&conn, &app.bus, &app.path, ACCESSIBLE, "Name"),
                        pid_of(&conn, &app.bus),
                    );
                    let bar = name.is_ok_and(|n| n == TITLE_BARS);
                    return (!bar).then_some((w, pid.ok()));
                }
            }
            None
        });
    }
    let mut found = None;
    let mut until = None;
    loop {
        let next = match until {
            Some(t) => tokio::time::timeout_at(t, set.join_next())
                .await
                .unwrap_or_default(),
            None => set.join_next().await,
        };
        let Some(answer) = next else { break };
        let Ok(Some((w, pid))) = answer else { continue };
        if front.is_none() || pid == front {
            found = Some(w);
            break;
        }
        if found.is_none() {
            found = Some(w);
            until = Some(tokio::time::Instant::now() + FRONT_WITHIN);
        }
    }
    set.abort_all();
    let Some(w) = found else { return Ok(None) };
    let info = read_node(conn, &w, false).await?;
    Ok(Some((w, info)))
}

/// The best action to press with among an object's action names. `None`:
/// it offers other things only, as GTK 4's widgets do: a file in a list
/// scrolls to itself, and a label copies its text.
pub fn press_action(names: &[&str]) -> Option<usize> {
    const PREFERRED: &[&str] = &[
        "click", "press", "activate", "toggle", "jump", "open", "invoke", "select", "switch",
        "check", "uncheck", "expand", "collapse",
    ];
    const OTHER: &[&str] = &[
        "decrease",
        "decrement",
        "edit",
        "expand or contract",
        "increase",
        "increment",
        "menu",
        "nextpage",
        "popup",
        "previouspage",
        "release",
        "scrolldown",
        "scrollleft",
        "scrollright",
        "scrollup",
        "setfocus",
        "show menu",
        "showmenu",
    ];
    let other = |n: &str| n.contains('.') || OTHER.iter().any(|o| n.eq_ignore_ascii_case(o));
    PREFERRED
        .iter()
        .find_map(|want| names.iter().position(|n| n.eq_ignore_ascii_case(want)))
        .or_else(|| names.iter().position(|n| !other(n)))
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

/// The names of the actions an object offers.
async fn action_names(conn: &Connection, obj: &ObjRef) -> PlatformResult<Vec<String>> {
    let actions: Vec<(String, String, String)> =
        call(conn, &obj.bus, &obj.path, ACTION, "GetActions", &()).await?;
    Ok(actions.into_iter().map(|a| a.0).collect())
}

/// Which of the actions `names` does `op`.
fn action_for(op: &ElementOp, names: &[String]) -> Option<usize> {
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    match op {
        ElementOp::Open => open_action(&names),
        ElementOp::ShowMenu => menu_action(&names),
        _ => press_action(&names),
    }
}

/// Is this a field to type into? What it calls "activate" is what Return
/// does there: in a chat it sends the message. A press or a click by a
/// person only puts the cursor in it.
fn typed_into(role: u32) -> bool {
    matches!(
        role,
        role::ENTRY | role::PASSWORD_TEXT | role::SPIN_BUTTON | role::TEXT | role::TERMINAL
    )
}

/// Does this open a dialog? By custom its name then ends in "…".
fn opens_a_dialog(info: &NodeInfo) -> bool {
    let name = info.name.trim_end();
    name.ends_with('…') || name.ends_with("...")
}

/// Whether `obj` offers `op`, as far as can be told without doing it.
/// `gtk3`: its app is made with GTK 3, which runs a dialog inside the
/// accessibility action that opens it, and answers nothing until the dialog
/// is closed. A click has no such trouble.
pub async fn offers(
    conn: &Connection,
    obj: &ObjRef,
    op: &ElementOp,
    gtk3: bool,
) -> PlatformResult<bool> {
    if !matches!(op, ElementOp::Press | ElementOp::Open | ElementOp::ShowMenu) {
        return Ok(true);
    }
    let info = read_node(conn, obj, false).await?;
    if typed_into(info.role) {
        return Ok(*op == ElementOp::Press);
    }
    if !info.has(ACTION) || gtk3 && opens_a_dialog(&info) {
        return Ok(false);
    }
    Ok(action_for(op, &action_names(conn, obj).await?).is_some())
}

/// Give a number box the number that `text` says. As text it would look
/// taken, but GTK reads a box's text only when the focus leaves it, and a
/// button pressed through AT-SPI does not move the focus: the app would go
/// on with the old number.
async fn set_number(conn: &Connection, obj: &ObjRef, text: &str) -> PlatformResult<()> {
    let (b, p) = (obj.bus.as_str(), obj.path.as_str());
    let bound = async |name| property::<f64>(conn, b, p, VALUE, name).await.ok();
    let (min, max) = (bound("MinimumValue").await, bound("MaximumValue").await);
    let range = min.zip(max).filter(|(a, b)| a < b);
    let n = text.trim().parse::<f64>().ok().filter(|n| n.is_finite());
    match (n, range) {
        (Some(n), Some((min, max))) if n < min || n > max => {}
        (Some(n), _) => {
            let set = (VALUE, "CurrentValue", Variant::from(n));
            return call(conn, b, p, PROPERTIES, "Set", &set).await;
        }
        (None, _) => {}
    }
    Err(PlatformError::NotTaken(match range {
        Some((min, max)) => format!(
            "this box takes a number from {} to {}",
            number(min),
            number(max)
        ),
        None => "this box takes a number".into(),
    }))
}

/// Do `op` to `obj`. `gtk3`: as in [`offers`].
pub async fn perform(
    conn: &Connection,
    obj: &ObjRef,
    op: ElementOp,
    gtk3: bool,
) -> PlatformResult<()> {
    let info = read_node(conn, obj, false).await?;
    let (b, p) = (obj.bus.as_str(), obj.path.as_str());
    let refused = |what: &str| PlatformError::Backend(format!("the app refused to {what}"));
    let number_box = info.role == role::SPIN_BUTTON && info.has(VALUE);
    let op = match op {
        ElementOp::Press if typed_into(info.role) => ElementOp::Focus,
        ElementOp::Open | ElementOp::ShowMenu if typed_into(info.role) => {
            return Err(PlatformError::unsupported(
                "a text field offers no such thing; it is clicked in auto or drive mode",
            ));
        }
        op => op,
    };
    match op {
        ElementOp::Press | ElementOp::Open | ElementOp::ShowMenu => {
            if !info.has(ACTION) {
                return Err(PlatformError::unsupported(
                    "this element has no AT-SPI action; it is clicked in auto or drive mode",
                ));
            }
            if gtk3 && opens_a_dialog(&info) {
                return Err(PlatformError::unsupported(
                    "pressed this way it opens a dialog, and the app answers nothing until that \
                     is closed; it is clicked in auto or drive mode",
                ));
            }
            let names = action_names(conn, obj).await?;
            let none = match op {
                ElementOp::Open => {
                    "this element cannot be opened; it is double-clicked in auto or drive mode"
                }
                ElementOp::ShowMenu => {
                    "this element shows no menu; it is right-clicked in auto or drive mode"
                }
                _ => "this element cannot be pressed; it is clicked in auto or drive mode",
            };
            let i = action_for(&op, &names).ok_or_else(|| PlatformError::unsupported(none))?;
            let done: bool = call(conn, b, p, ACTION, "DoAction", &(i as i32,)).await?;
            done.then_some(())
                .ok_or_else(|| refused(&format!("do {:?}", names[i])))
        }
        ElementOp::Focus => {
            if !info.has(COMPONENT) {
                return Err(PlatformError::unsupported("this element cannot take focus"));
            }
            // GTK 4 has the call, and never does it.
            let done: bool = call(conn, b, p, COMPONENT, "GrabFocus", &())
                .await
                .map_err(|e| match e {
                    PlatformError::Unsupported(_) => PlatformError::unsupported(
                        "this app focuses nothing when asked; a text field is clicked in auto \
                         or drive mode",
                    ),
                    e => e,
                })?;
            done.then_some(()).ok_or_else(|| refused("focus it"))
        }
        ElementOp::SetValue(v) => {
            // Emptied, it waits for what is typed next.
            if number_box && !v.trim().is_empty() {
                return set_number(conn, obj, &v).await;
            }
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
            if done
                && number_box
                && let Some(now) = read_value(conn, obj, &info).await
            {
                return set_number(conn, obj, &now).await;
            }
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
    by_id: HashMap<u64, Known>,
    generation: u64,
}

/// An object seen.
struct Known {
    obj: ObjRef,
    generation: u64,
    /// The window or popup it is in, where its app gives positions in that.
    holder: Option<ObjRef>,
}

impl Handles {
    fn insert(&mut self, obj: &ObjRef, holder: Option<ObjRef>) -> NativeHandle {
        let id = obj.identity();
        let known = Known {
            obj: obj.clone(),
            generation: self.generation,
            holder,
        };
        self.by_id.insert(id, known);
        NativeHandle(id)
    }

    /// `obj` is handed out again, or for the first time.
    fn keep(&mut self, obj: &ObjRef) {
        let holder = self.holder(obj);
        self.insert(obj, holder);
    }

    fn get(&self, h: NativeHandle) -> Option<ObjRef> {
        self.by_id.get(&h.0).map(|k| k.obj.clone())
    }

    fn holder(&self, obj: &ObjRef) -> Option<ObjRef> {
        self.by_id.get(&obj.identity())?.holder.clone()
    }

    fn next_generation(&mut self) {
        self.generation += 1;
        if self.by_id.len() > MAX_HANDLES {
            let keep = self.generation.saturating_sub(2);
            self.by_id.retain(|_, k| k.generation >= keep);
        }
    }
}

/// What deskmage knows of an app (by bus name; a bus name is never
/// reused while the bus runs).
#[derive(Clone, Debug, Default)]
struct AppInfo {
    pid: Option<u32>,
    /// What it calls itself on the bus, often its program's name.
    name: String,
    /// What the desktop calls it ("Calculator"), if it is installed there.
    shown: Option<String>,
    identity: Option<String>,
    /// It is made with GTK 4, which gives positions in the window only.
    /// `None`: it has not said what it is made with.
    gtk4: Option<bool>,
    gtk3: bool,
}

impl AppInfo {
    /// Without this answer its positions cannot be told, nor which of its
    /// fields hide what is in them.
    fn gtk4(&self) -> PlatformResult<bool> {
        self.gtk4
            .ok_or_else(|| PlatformError::Timeout(format!("{} is still starting", self.called())))
    }

    fn called(&self) -> &str {
        self.shown.as_ref().unwrap_or(&self.name)
    }
}

/// How long an app gets to say what it is. One that still has not then
/// never will, and is not a GTK 4 app: those do.
const SAYS_WITHIN: Duration = Duration::from_secs(10);

/// Which GTK an app is made with, if any.
fn gtk(toolkit: &str, version: &str) -> Option<u32> {
    let major = version.split('.').next().and_then(|v| v.parse().ok());
    major.filter(|_| toolkit.eq_ignore_ascii_case("gtk"))
}

struct Inner {
    conn: OnceCell<Connection>,
    /// Whether the toolkits have been asked for their events.
    registered: OnceCell<()>,
    /// Where windows are (X11; Wayland does not say).
    windows: Option<Arc<dyn Windows>>,
    handles: Mutex<Handles>,
    apps: Mutex<HashMap<String, AppInfo>>,
    /// The apps that have not said what they are, and since when.
    silent: Mutex<HashMap<String, Instant>>,
    /// The apps whose changes reach the router (bus names, most recent
    /// last): those that were in front or in a snapshot.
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

    /// A call to the app on `bus` came to `r`. If it did not answer, say
    /// which app that is, and not which call.
    fn told<T>(&self, bus: &str, r: PlatformResult<T>) -> PlatformResult<T> {
        r.map_err(|e| match (e, lock(&self.apps).get(bus)) {
            (PlatformError::Timeout(_), Some(a)) => {
                PlatformError::Timeout(format!("{} does not answer", a.called()))
            }
            (e, _) => e,
        })
    }

    async fn app(&self, conn: &Connection, bus: &str) -> AppInfo {
        if let Some(a) = lock(&self.apps).get(bus) {
            return a.clone();
        }
        let about = |key| property::<String>(conn, bus, ROOT_PATH, APPLICATION, key);
        let (pid, name, toolkit, version) = tokio::join!(
            pid_of(conn, bus),
            property::<String>(conn, bus, ROOT_PATH, ACCESSIBLE, "Name"),
            about("ToolkitName"),
            about("Version"),
        );
        let known = self.has_said(bus, &[&name, &toolkit, &version]);
        let pid = pid.ok();
        let name = name.unwrap_or_default();
        let identity = pid.and_then(apps::app_identity);
        let shown = {
            let names = [identity.clone(), Some(name.clone())];
            let look = move || {
                let names: Vec<&str> = names.iter().flatten().map(String::as_str).collect();
                apps::Installed::here().name_of(&names)
            };
            tokio::task::spawn_blocking(look).await.ok().flatten()
        };
        let gtk = gtk(&toolkit.unwrap_or_default(), &version.unwrap_or_default());
        let info = AppInfo {
            pid,
            name,
            shown,
            identity,
            gtk4: known.then_some(gtk >= Some(4)),
            gtk3: gtk == Some(3),
        };
        // One that is starting is asked again.
        if !known {
            return info;
        }
        let mut apps = lock(&self.apps);
        if apps.len() > 256 {
            apps.clear();
        }
        apps.insert(bus.to_string(), info.clone());
        info
    }

    /// Whether these answers of an app are all there will be. An app is on
    /// the bus before it answers there.
    fn has_said(&self, bus: &str, answers: &[&PlatformResult<String>]) -> bool {
        let mut silent = lock(&self.silent);
        let missing: Vec<_> = answers.iter().filter_map(|a| a.as_ref().err()).collect();
        if missing.is_empty() {
            silent.remove(bus);
            return true;
        }
        if silent.len() > 256 {
            silent.clear();
        }
        let since = *silent.entry(bus.to_string()).or_insert_with(Instant::now);
        let hangs = |e: &&PlatformError| matches!(e, PlatformError::Timeout(_));
        !missing.iter().any(hangs) && since.elapsed() > SAYS_WITHIN
    }

    async fn context(&self, conn: &Connection, bus: &str, window: Option<String>) -> AppContext {
        let a = self.app(conn, bus).await;
        AppContext {
            name: a
                .shown
                .or(Some(a.name).filter(|n| !n.is_empty()))
                .or(a.identity.clone())
                .unwrap_or_default(),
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

    /// The desktop's windows now; none if it does not answer. `None` where
    /// it does not tell (Wayland).
    async fn windows(&self) -> Option<Vec<Window>> {
        let w = self.windows.clone()?;
        let list = tokio::task::spawn_blocking(move || w.list());
        let list = tokio::time::timeout(CALL_TIMEOUT, list).await;
        let list = list.ok().and_then(Result::ok).and_then(Result::ok);
        Some(list.unwrap_or_default())
    }

    /// The window in front, as the display server has it.
    async fn active(&self) -> Option<Window> {
        self.windows().await?.into_iter().find(|w| w.active)
    }

    /// The window in front, as the accessibility bus has it, and what it
    /// says about itself.
    async fn active_window(&self, conn: &Connection) -> PlatformResult<Option<(ObjRef, NodeInfo)>> {
        let (apps, front) = tokio::join!(apps(conn), self.active());
        active_window(conn, apps?, front.and_then(|w| w.pid)).await
    }

    /// The apps with a window, by the names the desktop has for them, the
    /// topmost first.
    async fn open_apps(&self) -> PlatformResult<Vec<String>> {
        let mut names: Vec<String> = Vec::new();
        if let Some(windows) = self.windows().await {
            let look = move || {
                let installed = apps::Installed::here();
                let windows = windows.iter().rev().filter(|w| !w.popup && !w.fixture);
                windows.map(|w| name_of(&installed, w).0).collect()
            };
            names = tokio::task::spawn_blocking(look).await.unwrap_or_default();
        } else {
            let conn = self.conn().await?;
            for app in apps(&conn).await? {
                if app_shown(&conn, &app).await == Some(true) {
                    let a = self.app(&conn, &app.bus).await;
                    names.push(a.shown.unwrap_or(a.name));
                }
            }
        }
        let mut seen = HashSet::new();
        names.retain(|n| !n.is_empty() && seen.insert(n.clone()));
        Ok(names)
    }

    async fn activate(&self, id: u32) -> PlatformResult<()> {
        let Some(w) = self.windows.clone() else {
            return Err(PlatformError::unsupported("raising a window on Wayland"));
        };
        tokio::task::spawn_blocking(move || w.activate(id))
            .await
            .map_err(|e| PlatformError::Backend(format!("raising a window: {e}")))?
    }

    /// The app of a window, by what the display server says of it: for one
    /// that is not on the accessibility bus.
    async fn context_of(&self, w: Window) -> AppContext {
        let about = tokio::task::spawn_blocking(move || {
            let (name, program) = name_of(&apps::Installed::here(), &w);
            AppContext {
                name,
                bundle_id: program.or_else(|| w.class.first().cloned()),
                pid: w.pid.and_then(|p| i32::try_from(p).ok()),
                window_title: Some(w.title).filter(|t| !t.is_empty()),
                url: None,
            }
        });
        about.await.unwrap_or_default()
    }

    /// Puts what a walk of the app `a` saw on the screen, if the app gives
    /// positions in its windows. Returns which nodes are popups, and the
    /// window or popup each node is in.
    async fn place(
        &self,
        conn: &Connection,
        a: &AppInfo,
        nodes: &mut [Walked],
    ) -> (HashSet<usize>, Vec<Option<ObjRef>>) {
        if a.gtk4 != Some(true) {
            return Default::default();
        }
        let Some(windows) = self.windows().await else {
            return Default::default();
        };
        let popups = layout::popups(conn, nodes, a.pid, &windows).await;
        let holders = layout::on_screen(nodes, &popups, a.pid, &windows)
            .into_iter()
            .map(|h| h.map(|h| nodes[h as usize].obj.clone()))
            .collect();
        (popups, holders)
    }

    /// Where `r`, a position of `obj` in its window, is on the screen.
    async fn on_screen(
        &self,
        conn: &Connection,
        a: &AppInfo,
        obj: &ObjRef,
        r: Rect,
    ) -> Option<Rect> {
        let Some(windows) = self.windows().await else {
            return Some(r);
        };
        let known = lock(&self.handles).holder(obj);
        let mut at = known.unwrap_or_else(|| obj.clone());
        // One not seen in a walk: its window is above it.
        for _ in 0..64 {
            let info = read_node(conn, &at, true).await.ok()?;
            let up = parent(conn, &at).await;
            let window = up.as_ref().is_none_or(|p| p.path == ROOT_PATH);
            let mut here = [Walked {
                obj: at,
                info,
                parent: None,
            }];
            let popup = !window
                && !layout::popups(conn, &here, a.pid, &windows)
                    .await
                    .is_empty();
            if window || popup {
                let [Walked { info, .. }] = &mut here;
                let active = info.states.has(state::ACTIVE);
                let own = info.extents?;
                return Place::of(&windows, a.pid, &info.name, own, active, popup)
                    .map(|p| p.put(r));
            }
            at = up?;
        }
        None
    }

    /// `obj` as it is now. It can be acted on by the handle it comes with,
    /// also if no snapshot has seen it.
    async fn live(&self, conn: &Connection, obj: &ObjRef) -> PlatformResult<LiveElement> {
        let a = self.app(conn, &obj.bus).await;
        let gtk4 = a.gtk4()?;
        let (info, parent_label) = tokio::join!(read_node(conn, obj, gtk4), async {
            let p = parent(conn, obj).await?;
            property::<String>(conn, &p.bus, &p.path, ACCESSIBLE, "Name")
                .await
                .ok()
                .filter(|n| !n.is_empty())
        });
        let mut info = info?;
        if goes_by_its_text(&info) {
            // The rule of a snapshot, so that the names agree.
            let inside = walk(conn, obj.clone(), NAME_DEPTH, NAME_OBJECTS, true, gtk4).await;
            if let Some(name) = inside.ok().as_deref().and_then(|w| text_inside(w, 0)) {
                info.name = name.to_string();
            }
        }
        if gtk4 && let Some(r) = info.extents {
            info.extents = self.on_screen(conn, &a, obj, r).await;
        }
        let app = self.context(conn, &obj.bus, None).await;
        lock(&self.handles).keep(obj);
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
            None => match self.active_window(&conn).await? {
                Some((w, info)) => (w.app_root(), Some(info.name)),
                None => {
                    let w = self.active().await.ok_or_else(nothing_active)?;
                    let title = w.title.clone();
                    let root = match w.pid {
                        Some(pid) => app_for_pid(&conn, pid).await.ok(),
                        None => None,
                    };
                    let Some(root) = root else {
                        return Err(not_on_the_bus(&self.context_of(w).await.name));
                    };
                    (root, Some(title))
                }
            },
        };
        let depth = scope.max_depth.unwrap_or(self.max_depth);
        let a = self.app(&conn, &root.bus).await;
        let (max, gtk4) = (self.max_elements, a.gtk4()?);
        // The popups that are open. Unknown on Wayland, and needed for GTK 4.
        let popups: Option<Vec<Rect>> = if gtk4 {
            let mine = |w: &Window| w.popup && w.shown && w.pid == a.pid;
            let open = |all: Vec<Window>| all.into_iter().filter(mine).map(|w| w.frame).collect();
            self.windows().await.map(open)
        } else {
            Some(Vec::new())
        };
        let walked = match popups.filter(|_| scope.visible_only) {
            Some(p) => walk_in_view(&conn, root.clone(), depth, max, gtk4, &p).await,
            None => walk(&conn, root.clone(), depth, max, scope.visible_only, gtk4).await,
        };
        let mut walked = self.told(&root.bus, walked)?;
        let (_, mut holders) = self.place(&conn, &a, &mut walked).await;
        holders.resize(walked.len(), None);
        layout::unwrap_buttons(&mut walked);
        name_by_text(&mut walked);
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
            .zip(holders)
            .map(|(w, holder)| RawElement {
                handle: handles.insert(&w.obj, holder),
                identity: w.obj.identity(),
                role: roles::role_of(w.info.role, w.info.states),
                label: w.info.name.clone(),
                value: w.info.value.clone(),
                frame: w.info.extents.unwrap_or_default(),
                enabled: w.info.states.enabled(),
                focused: w.info.states.focused(),
                selected: w.info.states.selected() && !in_menu(w.info.role),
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
        let (window, tracked) = tokio::join!(self.active_window(&conn), async {
            let obj = tracked?;
            let el = self.live(&conn, &obj).await.ok()?;
            el.focused.then_some((obj, el))
        });
        // A control in an app that is not in front keeps its focus, and
        // gets no keys.
        let Some((window, _)) = window? else {
            return Ok(None);
        };
        if let Some((obj, el)) = tracked
            && obj.bus == window.bus
        {
            return Ok(Some(el));
        }
        let walked = walk(&conn, window, 64, self.max_elements, true, false).await?;
        let Some(w) = walked.iter().rev().find(|w| w.info.states.focused()) else {
            return Ok(None);
        };
        *lock(&self.focus) = Some(w.obj.clone());
        self.live(&conn, &w.obj).await.map(Some)
    }

    /// The active window's default button. GTK 4 does not tell which one
    /// it is: its dialogs start with the focus on it.
    async fn default_button(&self) -> PlatformResult<Option<LiveElement>> {
        let conn = self.conn().await?;
        let Some((window, _)) = self.active_window(&conn).await? else {
            return Ok(None);
        };
        if self.app(&conn, &window.bus).await.gtk4()? {
            return Ok(None);
        }
        let walked = walk(&conn, window, 64, self.max_elements, true, false).await?;
        let button = walked.iter().find(|w| {
            w.info.states.has(state::IS_DEFAULT)
                && roles::role_of(w.info.role, w.info.states) == Role::Button
        });
        match button {
            Some(b) => self.live(&conn, &b.obj).await.map(Some),
            None => Ok(None),
        }
    }

    async fn hit_test(&self, at: Point) -> PlatformResult<Option<LiveElement>> {
        let conn = self.conn().await?;
        let Some((window, info)) = self.active_window(&conn).await? else {
            return Ok(None);
        };
        let a = self.app(&conn, &window.bus).await;
        if a.gtk4()? {
            // It cannot be asked by a point on the screen.
            let max = self.max_elements;
            let mut nodes = walk(&conn, window, 64, max, true, true).await?;
            let (popups, holders) = self.place(&conn, &a, &mut nodes).await;
            let Some(i) = layout::topmost(&nodes, &popups, at) else {
                return Ok(None);
            };
            let obj = nodes[i].obj.clone();
            lock(&self.handles).insert(&obj, holders.get(i).cloned().flatten());
            return self.live(&conn, &obj).await.map(Some);
        }
        if info.extents.is_some_and(|r| !r.contains(at)) {
            return Ok(None);
        }
        let obj = object_at(&conn, window, at).await;
        self.live(&conn, &obj).await.map(Some)
    }

    async fn frontmost(&self) -> PlatformResult<AppContext> {
        let conn = self.conn().await?;
        if let Some((window, info)) = self.active_window(&conn).await? {
            self.watch_app(&window.bus);
            return Ok(self.context(&conn, &window.bus, Some(info.name)).await);
        }
        let window = self.active().await.ok_or_else(nothing_active)?;
        Ok(self.context_of(window).await)
    }

    /// Ask the toolkits for their events: they send only what someone has
    /// asked for.
    async fn register(&self, conn: &Connection) {
        let ask = async || {
            for class in events::REGISTERED {
                let _: PlatformResult<()> = call(
                    conn,
                    REGISTRY,
                    REGISTRY_PATH,
                    "org.a11y.atspi.Registry",
                    "RegisterEvent",
                    &(*class, Vec::<String>::new(), ""),
                )
                .await;
            }
        };
        self.registered.get_or_init(ask).await;
    }

    /// Follow events: focus always; the watched apps' (or `only`'s)
    /// changes into `router`.
    async fn follow(
        self: Arc<Self>,
        router: Option<Arc<EventRouter>>,
        only: Option<u32>,
    ) -> PlatformResult<()> {
        let conn = self.conn().await?;
        self.register(&conn).await;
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
        // An app that comes to the front is the one worked in next.
        if n == AxNotification::FocusedWindowChanged {
            self.watch_app(&s.obj.bus);
        }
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
    /// The backend for the whole desktop. The accessibility bus is
    /// connected to at first use.
    pub fn new() -> PlatformResult<Self> {
        let windows = match Session::current().display {
            DisplayKind::X11 => X11Windows::new().ok(),
            DisplayKind::Wayland | DisplayKind::None => None,
        };
        let windows = windows.map(|w| Arc::new(w) as Arc<dyn Windows>);
        let bus = BusThread::start("deskmage-atspi")?;
        Ok(Self::with_bus(bus, None, windows))
    }

    /// Only ever observes and acts in `pid`.
    pub fn scoped_to(pid: i32) -> PlatformResult<Self> {
        let mut a = Self::new()?;
        a.scope = Some(pid);
        Ok(a)
    }

    /// Over a connection already made on `bus`'s thread (tests).
    fn with_bus(
        bus: BusThread,
        conn: Option<Connection>,
        windows: Option<Arc<dyn Windows>>,
    ) -> Self {
        LinuxAccessibility {
            bus,
            inner: Arc::new(Inner {
                conn: OnceCell::new_with(conn),
                registered: OnceCell::new(),
                windows,
                handles: Mutex::new(Handles::default()),
                apps: Mutex::new(HashMap::new()),
                silent: Mutex::new(HashMap::new()),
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
                    let (conn, inner) = (conn.clone(), inner.clone());
                    set.spawn(async move {
                        let bus = app.bus.clone();
                        let a = inner.app(&conn, &bus).await;
                        let gtk4 = a.gtk4();
                        let hides = *gtk4.as_ref().unwrap_or(&true);
                        let mut walked = walk_whole(&conn, app, depth, max, hides).await;
                        if let Ok(w) = &mut walked {
                            inner.place(&conn, &a, &mut w.nodes).await;
                        }
                        (bus, walked.and_then(|w| gtk4.map(|_| w)))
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
                    out.extend(a.shown);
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

    fn has_access_keys(&self) -> bool {
        true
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
                    inner.told(&obj.bus, inner.live(&conn, &obj).await)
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
                    let gtk3 = inner.app(&conn, &obj.bus).await.gtk3;
                    inner.told(&obj.bus, perform(&conn, &obj, op, gtk3).await)
                })
                .await
        })
    }

    fn offers<'a>(&'a self, handle: NativeHandle, op: &'a ElementOp) -> PlatformFuture<'a, bool> {
        Box::pin(async move {
            let obj = self.object(handle)?;
            let (inner, op) = (self.inner.clone(), op.clone());
            self.bus
                .run(async move {
                    let conn = inner.conn().await?;
                    let gtk3 = inner.app(&conn, &obj.bus).await.gtk3;
                    inner.told(&obj.bus, offers(&conn, &obj, &op, gtk3).await)
                })
                .await
        })
    }

    fn focused(&self) -> PlatformFuture<'_, Option<LiveElement>> {
        let inner = self.inner.clone();
        Box::pin(self.bus.run(async move { inner.focused().await }))
    }

    fn default_button(
        &self,
        _near: Option<NativeHandle>,
        _pid: Option<i32>,
    ) -> PlatformFuture<'_, Option<LiveElement>> {
        let inner = self.inner.clone();
        Box::pin(self.bus.run(async move { inner.default_button().await }))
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
        if let Some(pid) = self.scope {
            return Box::pin(async move {
                Err(PlatformError::PermissionDenied(format!(
                    "deskmage is scoped to process {pid} and opens no other app"
                )))
            });
        }
        let (inner, name) = (self.inner.clone(), name.to_string());
        Box::pin(
            self.bus
                .run(async move { open::open_app(&inner, &name).await }),
        )
    }

    fn apps(&self) -> PlatformFuture<'_, Vec<String>> {
        let inner = self.inner.clone();
        Box::pin(self.bus.run(async move { inner.open_apps().await }))
    }

    fn today(&self) -> PlatformFuture<'_, Option<String>> {
        Box::pin(date_command())
    }

    fn installed(&self) -> PlatformFuture<'_, Vec<String>> {
        Box::pin(async {
            tokio::task::spawn_blocking(|| apps::Installed::here().names())
                .await
                .map_err(|e| PlatformError::Backend(format!("looking for the apps: {e}")))
        })
    }

    fn navigate<'a>(&'a self, url: &'a str) -> PlatformFuture<'a, Option<AppContext>> {
        let url = url.to_string();
        let opened = self.bus.run(async move { open::open_url(&url).await });
        Box::pin(async move { opened.await.map(|()| None) })
    }

    fn watch(&self, pid: i32, router: Arc<EventRouter>) -> PlatformResult<StreamHandle> {
        let pid = u32::try_from(pid).map_err(|_| PlatformError::NotFound(format!("pid {pid}")))?;
        let task = self
            .bus
            .spawn(self.inner.clone().follow(Some(router), Some(pid)));
        Ok(StreamHandle::new(move || task.abort()))
    }
}

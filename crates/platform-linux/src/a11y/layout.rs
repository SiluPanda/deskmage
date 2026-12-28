//! Where the controls of an app are on the screen, if it only says where
//! they are in its window: GTK 4 anywhere, and every app on Wayland.
//!
//! Where the window is, the X server knows ([`crate::windows`]), or on Wayland
//! KDE's KWin ([`crate::kwin`]) or GNOME's shell ([`super::shell`]). A popup
//! of GTK 4 (a menu, a popover) or of Qt is drawn as a window of its own. An
//! app of GTK 4 gives positions in it as if it lay over the control that
//! opened it, and one of Qt from the corner of the popup.
//!
//! GTK 4 has no position of a control ready: it adds up how far each thing
//! is inside of what it is in. That goes wrong at the pages of a stack
//! ([`Above`]). It is also wrong by the padding of the control (GTK 4.14) or
//! of all it is in (since 4.16), which nothing tells; in GNOME's apps the
//! middle of a control stays in it all the same.
//!
//! Chromium (Chrome, and what is made with Electron) counts in the units of
//! apps, and in a web page in pixels. On a screen that is scaled a page then
//! seems to be larger than what it is in ([`finer`]). What is at a point it
//! is asked in pixels, in a page or not.

use std::collections::HashSet;

use deskmage_core::geometry::{Point, Rect};
use zbus::Connection;

use super::roles::{self, role, state};
use super::{
    ACCESSIBLE, COMPONENT, COORD_WINDOW, NodeInfo, ObjRef, Walked, children, extents, parent,
    states,
};
use crate::dbus::call;
use crate::windows::{Place, Window, fits};

/// `ATSPI_COMPONENT_LAYER_POPUP`.
pub const LAYER_POPUP: u32 = 5;

/// A popup that is no higher is a tooltip, which takes no click: it says a
/// line or two.
pub const TOOLTIP_HEIGHT: f64 = 60.0;

/// The windows that an app's positions can be in.
#[derive(Clone, Debug, Default)]
pub struct Seen {
    pub windows: Vec<Window>,
    /// Of the app's, only the one in front is among them, with what lies
    /// over it (GNOME's shell does not tell which others are the app's).
    pub front_only: bool,
}

/// What a thing in a GTK 4 app is in, and what that is in, as they say
/// where they are.
///
/// A page of a stack is no widget, and gives the position of the one that is
/// on it for its own. That then counts twice for everything on the page,
/// which is as far off as the page is inside of the stack.
#[derive(Clone, Copy, Debug, Default)]
pub struct Above {
    outer: Option<Rect>,
    inner: Option<Rect>,
    /// How much too far right and down it all is.
    pub off: Point,
}

impl Above {
    /// One further down, to what is at `own`: puts that right.
    pub fn down_to(self, own: &mut Option<Rect>) -> Above {
        let said = *own;
        let mut off = self.off;
        if let (Some(stack), Some(page), Some(on_it)) = (self.outer, self.inner, said) {
            let by = Point::new(page.x - stack.x, page.y - stack.y);
            // Nothing else has room for one as large as itself, further in.
            if on_it == Rect::new(page.x + by.x, page.y + by.y, page.w, page.h) {
                off = Point::new(off.x + by.x, off.y + by.y);
            }
        }
        *own = said.map(|r| nearer(r, off));
        Above {
            outer: self.inner,
            inner: said,
            off,
        }
    }
}

/// How far from where its app says it is a control of GTK 4 may be: by the
/// room that is left free in it, or in all it is in, which nothing tells.
/// (libadwaita's dialogs leave 24 to 30.)
pub const GTK4_OFF: f64 = 32.0;

/// `r`, said to be too far by `off`.
pub fn nearer(r: Rect, off: Point) -> Rect {
    Rect::new(r.x - off.x, r.y - off.y, r.w, r.h)
}

/// How much too far the things of a GTK 4 app say they are, that are in one
/// another: the innermost first.
pub async fn offs(conn: &Connection, up: &[ObjRef]) -> Vec<Point> {
    let mut above = Above::default();
    let mut offs = Vec::with_capacity(up.len());
    for obj in up.iter().rev() {
        let mut own = extents(conn, obj, COORD_WINDOW).await.ok().flatten();
        above = above.down_to(&mut own);
        offs.push(above.off);
    }
    offs.reverse();
    offs
}

/// Whether `obj` says that it is a popup: by its layer in a GTK 4 app, and by
/// its role in one of Qt.
pub async fn is_popup(conn: &Connection, obj: &ObjRef) -> bool {
    let layer = call::<_, u32>(conn, &obj.bus, &obj.path, COMPONENT, "GetLayer", &());
    layer.await == Ok(LAYER_POPUP) || is(conn, obj, role::POPUP_MENU).await
}

/// Which of `nodes` are popups with a window of their own: those that say
/// so. Only the ones as large as a popup on the screen are asked.
pub async fn popups(
    conn: &Connection,
    nodes: &[Walked],
    pid: Option<u32>,
    windows: &[Window],
) -> HashSet<usize> {
    let open: Vec<&Window> = windows
        .iter()
        .filter(|w| w.popup && w.shown && w.pid == pid)
        .collect();
    let mut out = HashSet::new();
    if open.is_empty() {
        return out;
    }
    for (i, n) in nodes.iter().enumerate() {
        let own = n.info.extents.unwrap_or_default();
        if open.iter().any(|w| fits(w.frame, own).is_some()) && is_popup(conn, &n.obj).await {
            out.insert(i);
        }
    }
    out
}

/// Whether `nodes[i]` is a window of the app. (A walk begins at one, or at
/// the app.)
pub fn is_window(nodes: &[Walked], i: usize) -> bool {
    match nodes[i].parent {
        Some(up) => nodes[up as usize].info.role == role::APPLICATION,
        None => nodes[i].info.role != role::APPLICATION,
    }
}

/// Marks the windows among `nodes` as active that are, and are `silent`
/// about it: something in them has the focus.
pub fn name_active(nodes: &mut [Walked], silent: impl Fn(&NodeInfo) -> bool) {
    let mut windows: Vec<usize> = Vec::with_capacity(nodes.len());
    for (i, n) in nodes.iter().enumerate() {
        let up = n.parent.filter(|_| !is_window(nodes, i));
        windows.push(up.map_or(i, |p| windows[p as usize]));
    }
    for i in 0..nodes.len() {
        let window = windows[i];
        if nodes[i].info.states.focused() && silent(&nodes[window].info) {
            let states = &mut nodes[window].info.states;
            *states = states.with(state::ACTIVE);
        }
    }
}

/// The window or popup (a node) that each of `nodes` is in, and its place
/// on the screen. Where that is not found there is none, rather than a
/// wrong one.
pub fn places(
    nodes: &[Walked],
    popups: &HashSet<usize>,
    pid: Option<u32>,
    seen: &Seen,
) -> Vec<(Option<u32>, Option<Place>)> {
    // Parents come first in a walk.
    let mut places: Vec<(Option<u32>, Option<Place>)> = Vec::with_capacity(nodes.len());
    for (i, n) in nodes.iter().enumerate() {
        let outer = n.parent.map_or((None, None), |p| places[p as usize]);
        let popup = popups.contains(&i);
        places.push(if popup || is_window(nodes, i) {
            let active = n.info.states.has(state::ACTIVE);
            let listed = !seen.front_only || if popup { outer.1.is_some() } else { active };
            let place =
                n.info.extents.filter(|_| listed).and_then(|own| {
                    Place::of(&seen.windows, pid, &n.info.name, own, active, popup)
                });
            (Some(i as u32), place)
        } else {
            outer
        });
    }
    places
}

/// The menu (a node) that each of `nodes`, of a GTK 3 app, is in, if it was
/// opened from something in a window. Such a menu is drawn as a window of
/// its own, which the app does not tell of, and what it says of positions in
/// it is wrong. (A menu that a right click opens is told of, as a window.)
pub fn in_open_menus(nodes: &[Walked]) -> Vec<Option<u32>> {
    let mut told = vec![false; nodes.len()];
    let mut menus: Vec<Option<u32>> = Vec::with_capacity(nodes.len());
    for (i, n) in nodes.iter().enumerate() {
        told[i] = n.info.role == role::WINDOW || n.parent.is_some_and(|p| told[p as usize]);
        let up = n.parent.filter(|_| !told[i]);
        menus.push(up.and_then(|p| {
            let menu = nodes[p as usize].info.role == role::MENU;
            if menu { Some(p) } else { menus[p as usize] }
        }));
    }
    menus
}

/// Whether what is in `up` (the innermost first), of a GTK 3 app, is in
/// such a menu of `window`.
pub async fn is_in_a_menu(conn: &Connection, up: &[&ObjRef], window: &ObjRef) -> bool {
    for obj in up {
        if is(conn, obj, role::MENU).await {
            return !is(conn, window, role::WINDOW).await;
        }
    }
    false
}

/// Whether each of `nodes`, of a Chromium app, is in a list of a web page
/// that is open.
pub fn in_open_lists(nodes: &[Walked]) -> Vec<bool> {
    let mut lists: Vec<bool> = Vec::with_capacity(nodes.len());
    for n in nodes {
        let up = n.parent.map(|p| p as usize);
        lists.push(up.is_some_and(|p| lists[p] || is_a_list(nodes, p)));
    }
    lists
}

/// Whether `nodes[i]`, of a Chromium app, is what opens below a list box.
pub fn is_a_list(nodes: &[Walked], i: usize) -> bool {
    let of = nodes[i].parent.map(|p| nodes[p as usize].info.role);
    nodes[i].info.role == role::MENU && of == Some(role::COMBO_BOX)
}

/// The list box that `item`, of a Chromium app, can be chosen in, if it is
/// in one. It may be in a group there.
pub async fn box_of(conn: &Connection, item: &ObjRef) -> Option<ObjRef> {
    let mut up = parent(conn, item).await?;
    for _ in 0..2 {
        let of = parent(conn, &up).await?;
        if is(conn, &up, role::MENU).await && is(conn, &of, role::COMBO_BOX).await {
            return Some(of);
        }
        up = of;
    }
    None
}

/// Whether an app that opens a list in a window of its own does so at
/// `frame`. Chromium says that its lists are below their box, also where
/// there is only room above it, and it tells of all that is in a list, also
/// of what one has to scroll to.
pub fn is_in_a_popup(windows: &[Window], pid: Option<u32>, frame: Rect) -> bool {
    let holds = |w: &Window| {
        let within = |a: f64, b: f64| a <= b + 2.0;
        within(w.frame.x, frame.x)
            && within(w.frame.y, frame.y)
            && within(frame.max_x(), w.frame.max_x())
            && within(frame.max_y(), w.frame.max_y())
    };
    let mut open = windows.iter().filter(|w| w.popup && w.shown);
    open.any(|w| w.pid == pid && holds(w))
}

/// How many times finer a page of Chromium counts than what it is in,
/// `holder`, if it says it is at `page`. It is in the middle of that and as
/// large, across or down (its developer tools take a part of it), but for a
/// margin: Chrome puts a frame around two pages side by side. `None`: it is
/// not, and so does not tell.
pub fn finer(page: Rect, holder: Rect) -> Option<f64> {
    const MARGIN: f64 = 16.0;
    /// The steps in which Wayland scales what is drawn.
    const STEPS: f64 = 120.0;
    if page.is_empty() || holder.is_empty() {
        return None;
    }
    let (middle, of) = (page.center(), holder.center());
    [middle.x / of.x, middle.y / of.y]
        .into_iter()
        .find_map(|k| {
            let k = (k * STEPS).round() / STEPS;
            let (left, right) = (page.x / k - holder.x, holder.max_x() - page.max_x() / k);
            let (above, below) = (page.y / k - holder.y, holder.max_y() - page.max_y() / k);
            let inside = [left, right, above, below].iter().all(|room| *room >= -2.0);
            let fills = |a: f64, b: f64| a.max(b) <= MARGIN && (a - b).abs() <= 2.0;
            (k >= 1.0 && inside && (fills(left, right) || fills(above, below))).then_some(k)
        })
}

/// A page of Chromium that something is in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Page {
    /// The node.
    pub node: u32,
    /// How many times finer it counts than its window does, if that is told.
    pub finer: Option<f64>,
}

/// The page that each of `nodes`, of a Chromium app, is in, if any. A page
/// in a page counts as that does, and all those of a window alike.
pub fn pages(nodes: &[Walked]) -> Vec<Option<Page>> {
    let mut pages: Vec<Option<Page>> = Vec::with_capacity(nodes.len());
    let mut windows: Vec<usize> = Vec::with_capacity(nodes.len());
    for (i, n) in nodes.iter().enumerate() {
        let up = n.parent.map(|p| p as usize);
        windows.push(match up.filter(|_| !is_window(nodes, i)) {
            Some(up) => windows[up],
            None => i,
        });
        let begins = || {
            let mut up = std::iter::successors(n.parent, |p| nodes[*p as usize].parent);
            let holder = up.find_map(|p| nodes[p as usize].info.extents);
            let finer = n.info.extents.zip(holder).and_then(|(p, h)| finer(p, h));
            Page {
                node: i as u32,
                finer,
            }
        };
        let outer = up.and_then(|p| pages[p]);
        pages.push(outer.or_else(|| (n.info.role == role::DOCUMENT_WEB).then(begins)));
    }
    let told: Vec<(usize, f64)> = pages
        .iter()
        .zip(&windows)
        .filter_map(|(page, window)| Some((*window, page.as_ref()?.finer?)))
        .collect();
    for (page, window) in pages.iter_mut().zip(windows) {
        if let Some(page) = page.as_mut().filter(|p| p.finer.is_none()) {
            page.finer = told.iter().find(|(w, _)| *w == window).map(|(_, k)| *k);
        }
    }
    pages
}

/// Whether `obj` has the role `what`.
pub async fn is(conn: &Connection, obj: &ObjRef, what: u32) -> bool {
    call::<_, u32>(conn, &obj.bus, &obj.path, ACCESSIBLE, "GetRole", &()).await == Ok(what)
}

/// The page in `up` (the innermost first), of a Chromium app: the outermost.
pub async fn page_in<'a>(conn: &Connection, up: &[&'a ObjRef]) -> Option<&'a ObjRef> {
    for obj in up.iter().rev() {
        if is(conn, obj, role::DOCUMENT_WEB).await {
            return Some(obj);
        }
    }
    None
}

/// Where `page` says it is now, and what it is in.
pub async fn page_now(conn: &Connection, page: &ObjRef, coords: u32) -> Option<(Rect, Rect)> {
    let own = extents(conn, page, coords).await.ok()??;
    let mut up = parent(conn, page).await?;
    for _ in 0..16 {
        if let Ok(Some(holder)) = extents(conn, &up, coords).await {
            return Some((own, holder));
        }
        up = parent(conn, &up).await?;
    }
    None
}

/// [`Page::finer`], for `page` in `window` as they are now.
pub async fn finer_now(
    conn: &Connection,
    page: &ObjRef,
    window: &ObjRef,
    coords: u32,
) -> Option<f64> {
    let tells = async |page: &ObjRef| {
        let (own, holder) = page_now(conn, page, coords).await?;
        finer(own, holder)
    };
    if let Some(k) = tells(page).await {
        return Some(k);
    }
    for other in pages_of(conn, window).await {
        if let Some(k) = tells(&other).await {
            return Some(k);
        }
    }
    None
}

/// The pages that show in `window`, of a Chromium app: what they are in are
/// panels, and nothing else that it has.
pub async fn pages_of(conn: &Connection, window: &ObjRef) -> Vec<ObjRef> {
    let mut pages = Vec::new();
    let mut level = vec![window.clone()];
    for _ in 0..24 {
        let mut next = Vec::new();
        for obj in &level {
            for kid in children(conn, obj).await.unwrap_or_default() {
                let role = call::<_, u32>(conn, &kid.bus, &kid.path, ACCESSIBLE, "GetRole", &());
                let (role, states) = tokio::join!(role, states(conn, &kid));
                if !states.is_ok_and(|s| s.on_screen()) {
                    continue;
                }
                match role {
                    Ok(role::DOCUMENT_WEB) => pages.push(kid),
                    Ok(role::PANEL | role::FILLER) => next.push(kid),
                    _ => {}
                }
            }
        }
        level = next;
        if level.is_empty() {
            break;
        }
    }
    pages
}

/// The node a click at `at` is for: in a popup if one is open there, else
/// in the window that is the walk's root. Of children that overlap, the
/// last is on top. What has no name and takes no clicks is only a part of
/// what it is in, and gives way to what it covers.
pub fn topmost(nodes: &[Walked], popups: &HashSet<usize>, at: Point) -> Option<usize> {
    let mut kids: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    for (i, n) in nodes.iter().enumerate() {
        if let Some(p) = n.parent
            && !popups.contains(&i)
        {
            kids[p as usize].push(i);
        }
    }
    let mut tops: Vec<usize> = popups.iter().copied().collect();
    tops.sort_unstable_by(|a, b| b.cmp(a));
    tops.push(0);
    tops.into_iter()
        .find(|t| under(nodes, *t, at))
        .map(|t| deepest(nodes, &kids, t, at))
}

/// What is at `at` in an open menu or list, which the screen has at `popup`.
/// `nodes` are of the window it was opened in, which is at `place`: there it
/// is in what opened it, and that is somewhere else.
pub fn in_an_open_menu(nodes: &[Walked], place: Place, popup: Rect, at: Point) -> Option<usize> {
    let opens = |role| {
        matches!(
            role,
            role::MENU | role::MENU_ITEM | role::POPUP_MENU | role::COMBO_BOX
        )
    };
    let of_a_menu = |i: usize| {
        let up = |i: &usize| nodes[*i].parent.map(|p| p as usize);
        std::iter::successors(up(&i), up).any(|p| opens(nodes[p].info.role))
    };
    let there = |i: &usize| {
        let frame = nodes[*i].info.extents.map(|r| place.put(r));
        let is_in = |r: Rect| r.intersection(&popup).is_some_and(|c| c.approx_eq(&r, 1.0));
        frame.is_some_and(|r| r.contains(at) && is_in(r)) && of_a_menu(*i)
    };
    // The walk was level by level: the last is the deepest.
    (0..nodes.len()).rev().find(there)
}

fn under(nodes: &[Walked], i: usize, at: Point) -> bool {
    let frame = nodes.get(i).and_then(|n| n.info.extents);
    frame.is_some_and(|r| r.contains(at))
}

fn deepest(nodes: &[Walked], kids: &[Vec<usize>], i: usize, at: Point) -> usize {
    let part = |i: usize| {
        let n = &nodes[i].info;
        n.name.is_empty() && !roles::role_of(n.role, n.states).is_interactive()
    };
    kids[i]
        .iter()
        .rev()
        .filter(|k| under(nodes, **k, at))
        .map(|k| deepest(nodes, kids, *k, at))
        .find(|d| !part(*d))
        .unwrap_or(i)
}

/// A GTK 4 menu button is two buttons, one in the other with the same name,
/// and only the inner one can be pressed. The outer one is made the group
/// that it is, so that the name means one thing.
pub fn unwrap_buttons(nodes: &mut [Walked]) {
    let button = |n: &Walked| matches!(n.info.role, role::BUTTON | role::TOGGLE_BUTTON);
    for i in 0..nodes.len() {
        let Some(outer) = nodes[i].parent.map(|p| p as usize) else {
            continue;
        };
        if button(&nodes[i])
            && button(&nodes[outer])
            && !nodes[i].info.name.is_empty()
            && nodes[i].info.name == nodes[outer].info.name
        {
            nodes[outer].info.role = role::FILLER;
            nodes[outer].info.name.clear();
        }
    }
}

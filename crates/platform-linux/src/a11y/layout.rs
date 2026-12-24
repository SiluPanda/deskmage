//! Where the controls of a GTK 4 app are on the screen.
//!
//! GTK 4 answers (0, 0) for every position on the screen, and gives right
//! ones within the window. Where the window is, the X server knows
//! ([`crate::windows`]). A popup (a menu, a popover) is a window of its
//! own there, while its app gives positions in it as if it lay over the
//! control that opened it.

use std::collections::HashSet;

use deskmage_core::geometry::Point;
use zbus::Connection;

use super::roles::{self, role, state};
use super::{COMPONENT, Walked};
use crate::dbus::call;
use crate::windows::{Place, Window, fits};

/// `ATSPI_COMPONENT_LAYER_POPUP`.
pub const LAYER_POPUP: u32 = 5;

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
        if open.iter().any(|w| fits(w.frame, own).is_some()) {
            let (bus, path) = (&n.obj.bus, &n.obj.path);
            let layer = call::<_, u32>(conn, bus, path, COMPONENT, "GetLayer", &()).await;
            if layer == Ok(LAYER_POPUP) {
                out.insert(i);
            }
        }
    }
    out
}

/// Turns the positions of `nodes` from their windows' into the screen's.
/// Returns the window or popup (a node) each one is in. Where that is not
/// found on the screen, there is no position, rather than a wrong one.
pub fn on_screen(
    nodes: &mut [Walked],
    popups: &HashSet<usize>,
    pid: Option<u32>,
    windows: &[Window],
) -> Vec<Option<u32>> {
    // Parents come first in a walk.
    let mut places: Vec<(Option<u32>, Option<Place>)> = Vec::with_capacity(nodes.len());
    for (i, n) in nodes.iter().enumerate() {
        let up = n.parent.map(|p| p as usize);
        let window = roles::is_window(n.info.role)
            && up.is_none_or(|p| nodes[p].info.role == role::APPLICATION);
        let popup = popups.contains(&i);
        places.push(if window || popup {
            let active = n.info.states.has(state::ACTIVE);
            let place = n
                .info
                .extents
                .and_then(|own| Place::of(windows, pid, &n.info.name, own, active, popup));
            (Some(i as u32), place)
        } else {
            up.map_or((None, None), |p| places[p])
        });
    }
    for (n, (_, place)) in nodes.iter_mut().zip(&places) {
        n.info.extents = n.info.extents.and_then(|r| place.map(|p| p.put(r)));
    }
    places.into_iter().map(|(holder, _)| holder).collect()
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

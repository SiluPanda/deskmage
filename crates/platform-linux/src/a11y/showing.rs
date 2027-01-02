//! What shows in a web page, told in one answer.
//!
//! Most of a page is not on the screen. A walk that asks every part of it
//! whether it shows takes long for a long page, and it misses what floats over
//! that: a dialog, a notice about cookies, a button to chat. In the page's tree
//! such a thing may be in a part that was scrolled out of the window, such as
//! its end, or in something without a size, as all that is in it floats. A
//! browser says of these that they do not show, and nobody looks into them.
//!
//! So the app is asked for everything in the page that shows, and goes through
//! it by itself. A walk then reads only that. What it did not come by is in
//! something that does not show, and is looked for from there ([`rest`]).

use std::collections::{HashMap, HashSet};

use deskmage_core::geometry::Rect;
use deskmage_core::platform::PlatformResult;
use tokio::task::JoinSet;
use zbus::{Connection, OwnedObjectPath};

use super::roles::{States, role, state};
use super::{IN_FLIGHT, ObjRef, Walked, call, extents, parent};

pub(super) const COLLECTION: &str = "org.a11y.atspi.Collection";

/// What `GetMatches` looks for: states, attributes, roles and interfaces, each
/// with how many of them an object has to have, and whether it is to be the rest.
pub(super) type Rule = (
    Vec<i32>,
    i32,
    HashMap<String, String>,
    i32,
    Vec<i32>,
    i32,
    Vec<String>,
    i32,
    bool,
);
/// `ATSPI_Collection_MATCH_ALL`. An object has all of none, too.
const ALL: i32 = 1;
/// `ATSPI_Collection_SORT_ORDER_CANONICAL`: each one before what is in it.
const IN_ORDER: u32 = 1;

/// So often a walk looks for what it did not come by. Something in what it then
/// finds may not show, and hold more that does.
pub(super) const ROUNDS: u32 = 3;
/// How far up it goes from there.
const UP: usize = 64;

/// Everything in `page` that shows, each one before what is in it. `None`: its
/// app does not tell, or there is more than `most`.
pub(super) async fn all(conn: &Connection, page: &ObjRef, most: usize) -> Option<Vec<ObjRef>> {
    let shows = States::of(&[state::SHOWING, state::VISIBLE]).to_words();
    let shows = shows.map(|w| w as i32).to_vec();
    let (no_attributes, no_roles) = (HashMap::new(), vec![0; 4]);
    let rule: Rule = (
        shows,
        ALL,
        no_attributes,
        ALL,
        no_roles,
        ALL,
        Vec::new(),
        ALL,
        false,
    );
    let most = i32::try_from(most).unwrap_or(i32::MAX);
    let (bus, path) = (page.bus.as_str(), page.path.as_str());
    let found: PlatformResult<Vec<(String, OwnedObjectPath)>> = call(
        conn,
        bus,
        path,
        COLLECTION,
        "GetMatches",
        &(rule, IN_ORDER, most, true),
    )
    .await;
    let found = found.ok().filter(|all| all.len() < most as usize)?;
    let found = found.into_iter().map(ObjRef::from_wire);
    Some(found.filter(|o| !o.is_null() && o != page).collect())
}

/// A page that a walk came by, and whose app told what shows in it.
#[derive(Debug)]
pub(super) struct Page {
    /// The part of the window that what is in it shows in.
    pub view: Option<Rect>,
    pub shows: Vec<ObjRef>,
}

/// Something of a page that a walk left out: in which one of its objects that is,
/// and as how manieth.
pub(super) type LeftOut = HashMap<ObjRef, (u32, usize)>;

/// Something that shows and that a walk did not come by.
#[derive(Debug, PartialEq)]
pub(super) struct Missed {
    pub obj: ObjRef,
    /// The innermost object of the walk that it is in, and as how manieth there
    /// it goes.
    pub parent: u32,
    pub rank: usize,
    pub view: Option<Rect>,
}

/// What shows in `pages` and is not among what a walk has `seen`: of those in one
/// another only the outermost. Positions are asked in `coords`. What may have to be
/// looked for again stays in `pages`.
pub(super) async fn rest(
    conn: &Connection,
    pages: &mut [Page],
    nodes: &[Walked],
    seen: &HashSet<ObjRef>,
    left_out: &LeftOut,
    coords: u32,
) -> Vec<Missed> {
    let mut all = Vec::new();
    for page in pages {
        page.shows.retain(|o| !seen.contains(o));
        let holders = holders(conn, &page.shows, page.view, coords).await;
        let shows = std::mem::take(&mut page.shows).into_iter().zip(holders);
        let held: Vec<(ObjRef, ObjRef)> = shows.filter_map(|(o, h)| Some((o, h?))).collect();
        page.shows = held.iter().map(|(obj, _)| obj.clone()).collect();
        let missed: HashSet<&ObjRef> = page.shows.iter().collect();
        let mut places: HashMap<ObjRef, Option<(u32, usize)>> = HashMap::new();
        for (obj, holder) in held {
            let place = match places.get(&holder) {
                Some(place) => *place,
                None => {
                    let place = place_of(conn, holder.clone(), nodes, left_out, &missed).await;
                    places.insert(holder, place);
                    place
                }
            };
            if let Some((parent, rank)) = place {
                all.push(Missed {
                    obj,
                    parent,
                    rank,
                    view: page.view,
                });
            }
        }
    }
    all
}

/// What each of these is in, if it has a place in `view`. Of much that has none
/// Chromium says that it shows: of each empty part of a page, wherever that is.
async fn holders(
    conn: &Connection,
    of: &[ObjRef],
    view: Option<Rect>,
    coords: u32,
) -> Vec<Option<ObjRef>> {
    let mut found = vec![None; of.len()];
    for (at, some) in of.chunks(IN_FLIGHT).enumerate() {
        let mut set = JoinSet::new();
        for (i, obj) in some.iter().enumerate() {
            let (conn, obj) = (conn.clone(), obj.clone());
            set.spawn(async move {
                let place = extents(&conn, &obj, coords).await.ok().flatten();
                let shows = place.is_some_and(|r| view.is_none_or(|v| r.intersects(&v)));
                let holder = match shows {
                    true => parent(&conn, &obj).await,
                    false => None,
                };
                (i, holder)
            });
        }
        while let Some(answer) = set.join_next().await {
            if let Ok((i, holder)) = answer {
                found[at * IN_FLIGHT + i] = holder;
            }
        }
    }
    found
}

/// Where in a walk that goes which is in `obj`, something that it did not list.
/// `None` also if that is in something else that was `missed`: the walk goes there
/// first. And what is in a closed list does not show, although Chromium says so of
/// what is chosen there.
async fn place_of(
    conn: &Connection,
    mut obj: ObjRef,
    nodes: &[Walked],
    left_out: &LeftOut,
    missed: &HashSet<&ObjRef>,
) -> Option<(u32, usize)> {
    for _ in 0..UP {
        if let Some((holder, rank)) = left_out.get(&obj) {
            let is_a_list = nodes[*holder as usize].info.role == role::COMBO_BOX;
            return (!is_a_list).then_some((*holder, *rank));
        }
        if missed.contains(&obj) {
            return None;
        }
        if let Some(i) = nodes.iter().position(|n| n.obj == obj) {
            return Some((i as u32, usize::MAX));
        }
        obj = parent(conn, &obj).await?;
    }
    None
}

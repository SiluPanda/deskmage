//! Pages that an app made with Chromium does not tell of yet.
//!
//! Such an app tells of what is in its windows only once somebody has asked
//! for what only screen readers want to know. Then it makes a tree of a page
//! that is there already, which takes a moment. But of a page that has not come
//! all the way (a picture in it is still to come) it tells no sooner than
//! something in it changes, and that may be never: a page that a person reads
//! is empty for whoever asks. Asked what is at a point in the page, it looks
//! there, and tells of the page along with that.
//!
//! An app made with Firefox's tells of its pages at once, but it asks them
//! where everything is, and some of the names, no sooner than somebody asks it
//! for that. Until it has heard, its answers are empty.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use deskmage_core::geometry::{Point, Rect};
use zbus::Connection;

use super::roles::{self, role, state};
use super::{ObjRef, Walked, object_at};

/// A page is told of within so long, or not at all. (One of three thousand
/// rows took a second, and others took three on a busy computer.)
pub(super) const WITHIN: Duration = Duration::from_secs(5);
/// The same of its windows, which take no time to tell of. An app may have none.
const WINDOWS_WITHIN: Duration = Duration::from_millis(1500);

/// A page with nothing in it that looks like one which is not told of. Any
/// other one has a name at least.
const BLANK: &str = "about:blank";

/// A window with a page that is not told of, or an app whose windows are not.
#[derive(Debug, PartialEq)]
pub(super) struct Untold {
    pub window: ObjRef,
    /// It is given so long for that.
    pub within: Duration,
    /// The app says that there is a page in it, and that nothing is in that.
    pub empty: bool,
    /// The middle of what the page is in.
    middle: Option<Point>,
}

/// The window of an app, made with Chromium, whose page is not told of, if
/// there is one. `nodes`: a walk from the app. In the window in front that is
/// so, or in any if that has no page: a bubble of the browser's has none. Asked
/// nothing yet, it may not even tell of its windows: then it is the app.
pub(super) fn untold(nodes: &[Walked]) -> Option<Untold> {
    let is_page = |i: usize| nodes[i].info.role == role::DOCUMENT_WEB;
    let up = |i: usize| nodes[i].parent.map(|p| p as usize);
    let above = |i: usize| std::iter::successors(up(i), |p| up(*p));
    let window = |i: usize| {
        let all = std::iter::once(i).chain(above(i));
        all.take_while(|a| *a != 0).last().unwrap_or(0)
    };
    let windows = (1..nodes.len()).filter(|i| up(*i) == Some(0));
    let windows: Vec<usize> = windows
        .filter(|w| roles::is_window(nodes[*w].info.role))
        .collect();
    // A page can have others in it, and an empty one of these is no wonder.
    let outer = |i: &usize| is_page(*i) && !above(*i).any(is_page);
    let pages = (1..nodes.len()).filter(outer);
    let mut pages: Vec<(usize, usize)> = pages.map(|i| (i, window(i))).collect();
    let front = windows
        .iter()
        .find(|w| nodes[**w].info.states.has(state::ACTIVE));
    if let Some(f) = front.filter(|f| pages.iter().any(|(_, w)| w == *f)) {
        pages.retain(|(_, w)| w == f);
    }
    let middle = |i: usize| {
        let frame = |i: usize| nodes[i].info.extents.filter(|r| !r.is_empty());
        let holders = std::iter::once(i).chain(above(i));
        holders.filter_map(frame).next().map(|r: Rect| r.center())
    };
    if pages.is_empty() {
        // It tells of no page at all.
        let Some(w) = front.or(windows.first()).copied() else {
            return Some(Untold {
                window: nodes.first()?.obj.clone(),
                within: WINDOWS_WITHIN,
                empty: false,
                middle: None,
            });
        };
        // Nor has it one to tell of, if all there is are dialogs, such as
        // Chrome's with its terms. Their buttons are told of along with them.
        let is_dialog = |w: &usize| nodes[*w].info.role == role::DIALOG;
        let is_button = |i: usize| nodes[i].info.role == role::BUTTON && window(i) == w;
        if windows.iter().all(is_dialog) && (1..nodes.len()).any(is_button) {
            return None;
        }
        return Some(Untold {
            window: nodes[w].obj.clone(),
            within: WITHIN,
            empty: false,
            middle: middle(w),
        });
    }
    let has_something = |page: usize| {
        let named = !nodes[page].info.name.is_empty();
        named || (page + 1..nodes.len()).any(|i| up(i) == Some(page))
    };
    let blank = |w: usize| nodes[w].info.name.starts_with(BLANK);
    let empty = |(page, w): &&(usize, usize)| !has_something(*page) && !blank(*w);
    let (page, w) = pages.iter().find(empty)?;
    Some(Untold {
        window: nodes[*w].obj.clone(),
        within: WITHIN,
        empty: true,
        middle: middle(*page),
    })
}

/// A page on the screen of which an app made with Firefox's does not know where
/// that is. Then it does not know that of what is in it, either.
pub(super) fn unplaced(nodes: &[Walked]) -> Option<&ObjRef> {
    let is_page = |n: &Walked| n.info.role == role::DOCUMENT_WEB;
    let up = |n: &Walked| n.parent.map(|p| &nodes[p as usize]);
    let outer = |n: &&Walked| is_page(n) && !std::iter::successors(up(n), |p| up(p)).any(is_page);
    let unplaced = |n: &&Walked| n.info.states.on_screen() && n.info.extents.is_none();
    let page = nodes.iter().filter(outer).find(unplaced);
    page.map(|n| &n.obj)
}

impl Untold {
    /// Asks what is in the page. How many pixels there are to a unit only the
    /// page itself would tell, and a point is given in pixels.
    pub(super) async fn ask(&self, conn: &Connection, coords: u32) {
        let Some(Point { x, y }) = self.middle else {
            return;
        };
        for k in [1.0, 1.5, 2.0] {
            object_at(conn, self.window.clone(), Point::new(x * k, y * k), coords).await;
        }
    }
}

/// Since when the page in a window is not told of, or where a page is.
#[derive(Debug, Default)]
pub(super) struct Waited(HashMap<ObjRef, Instant>);

impl Waited {
    /// Whether to look at the app on `bus` once more, as it does not tell of
    /// the page in the window `what`, or where the page `what` is, for up to
    /// `within`. Some windows have none (the browser's own task manager), so each
    /// is waited for once, until it is told of.
    pub(super) fn look_again(
        &mut self,
        bus: &str,
        what: Option<&ObjRef>,
        within: Duration,
        now: Instant,
    ) -> bool {
        self.0.retain(|w, _| w.bus != bus || Some(w) == what);
        let Some(what) = what else {
            return false;
        };
        if self.0.len() > 256 {
            self.0.clear();
        }
        let since = *self.0.entry(what.clone()).or_insert(now);
        now.duration_since(since) < within
    }
}

#[cfg(test)]
mod tests {
    use super::super::NodeInfo;
    use super::super::roles::States;
    use super::*;

    const BUS: &str = ":1.31";

    /// A walk from an app: what each object is, in which one it is, whether it
    /// is the active window, and what it is called.
    fn walk(of: &[(u32, u32, bool, &str)]) -> Vec<Walked> {
        let object = |(i, &(role, parent, active, name)): (usize, &(u32, u32, bool, &str))| {
            let on = [state::SHOWING, state::VISIBLE, state::ACTIVE];
            let size = f64::from(u8::from(role != role::DOCUMENT_WEB)) * 100.0;
            Walked {
                obj: ObjRef::new(BUS, i.to_string()),
                info: NodeInfo {
                    role,
                    name: name.into(),
                    states: States::of(&on[..if active { 3 } else { 2 }]),
                    extents: Some(Rect::new(i as f64, 0.0, size, size)).filter(|r| !r.is_empty()),
                    ..NodeInfo::default()
                },
                parent: (i > 0).then_some(parent),
                off: Point::default(),
            }
        };
        of.iter().enumerate().map(object).collect()
    }

    #[test]
    fn a_page_is_not_told_of_if_nothing_is_in_it() {
        const APP: (u32, u32, bool, &str) = (role::APPLICATION, 0, false, "Chrome");
        const PAGE: u32 = role::DOCUMENT_WEB;
        let (frame, button) = (role::FRAME, role::BUTTON);
        // Which window it is in, whether the page is there, and where its
        // middle is.
        let empty = |w: &str, x: f64| Some((w.to_string(), true, x + 50.0));
        let none = |w: &str, x: f64| Some((w.to_string(), false, x + 50.0));
        for (what, nodes, want) in [
            (
                "not even a window",
                vec![APP],
                Some(("0".into(), false, -1.0)),
            ),
            (
                "a dialog in a window of its own",
                vec![
                    APP,
                    (role::DIALOG, 0, true, "Terms of Service"),
                    (role::PANEL, 1, false, ""),
                    (button, 2, false, "Cancel"),
                ],
                None,
            ),
            (
                "one that is not told of yet",
                vec![APP, (role::DIALOG, 0, true, "Terms of Service")],
                none("1", 1.0),
            ),
            (
                "one over a window without a page yet",
                vec![
                    APP,
                    (frame, 0, false, "Shop"),
                    (role::DIALOG, 0, true, "Save password?"),
                    (button, 2, false, "Save"),
                ],
                none("2", 2.0),
            ),
            (
                "a page with a button",
                vec![
                    APP,
                    (frame, 0, true, "Shop"),
                    (PAGE, 1, false, ""),
                    (button, 2, false, "Go"),
                ],
                None,
            ),
            (
                "an empty one in a panel",
                vec![
                    APP,
                    (frame, 0, true, "Shop"),
                    (role::PANEL, 1, false, ""),
                    (PAGE, 2, false, ""),
                    (button, 1, false, "Reload"),
                ],
                empty("1", 2.0),
            ),
            (
                "two that have nothing to tell",
                vec![
                    APP,
                    (frame, 0, false, "about:blank - Chrome"),
                    (PAGE, 1, false, ""),
                    (frame, 0, false, "Nothing - Chrome"),
                    (PAGE, 3, false, "Nothing"),
                ],
                None,
            ),
            (
                "an empty one in a page",
                vec![
                    APP,
                    (frame, 0, true, "Shop"),
                    (PAGE, 1, false, ""),
                    (PAGE, 2, false, "Ad"),
                ],
                None,
            ),
            (
                "no page yet, and that will be one",
                vec![APP, (frame, 0, true, "about:blank - Chrome")],
                none("1", 1.0),
            ),
            (
                "none yet",
                vec![APP, (frame, 0, false, "Mail"), (frame, 0, true, "Shop")],
                none("2", 2.0),
            ),
            (
                "the other window's",
                vec![
                    APP,
                    (frame, 0, true, "Shop"),
                    (PAGE, 1, false, ""),
                    (button, 2, false, "Go"),
                    (frame, 0, false, "Mail"),
                    (PAGE, 4, false, ""),
                ],
                None,
            ),
            (
                "the one under a bubble",
                vec![
                    APP,
                    (frame, 0, false, "Shop"),
                    (PAGE, 1, false, ""),
                    (role::DIALOG, 0, true, "Save password?"),
                ],
                empty("1", 1.0),
            ),
            (
                "a bubble over one that is told of",
                vec![
                    APP,
                    (frame, 0, false, "Shop"),
                    (PAGE, 1, false, ""),
                    (button, 2, false, "Go"),
                    (role::DIALOG, 0, true, "Save password?"),
                ],
                None,
            ),
        ] {
            let found = untold(&walk(&nodes));
            let x = |u: &Untold| u.middle.map_or(-1.0, |m| m.x);
            let found = found.map(|u| (u.window.path.clone(), u.empty, x(&u)));
            assert_eq!(found, want, "{what}");
        }
    }

    #[test]
    fn a_page_is_unplaced_if_it_is_on_the_screen_and_nobody_knows_where() {
        let (frame, page) = (role::FRAME, role::DOCUMENT_WEB);
        let app = (role::APPLICATION, 0, false, "Firefox");
        // The page of a tab that is not in front, one that is, and an
        // advertisement in that.
        let window = [(frame, 0, true, "Shop"), (page, 1, false, "News")];
        let front = [(page, 1, false, "Shop"), (page, 3, false, "Ad")];
        let all = [&[app], &window[..], &front[..]].concat();
        for (shown, placed, want) in [
            (&[2, 3, 4][..], &[][..], Some("2")),
            (&[3, 4], &[], Some("3")),
            (&[3, 4], &[3], None),
            (&[3, 4], &[3, 4], None),
            (&[], &[], None),
        ] {
            let mut nodes = walk(&all);
            for (i, n) in nodes.iter_mut().enumerate().skip(2) {
                if !shown.contains(&i) {
                    n.info.states = States::default();
                }
                if placed.contains(&i) {
                    n.info.extents = Some(Rect::new(0.0, 80.0, 800.0, 600.0));
                }
            }
            let found = unplaced(&nodes).map(|o| o.path.as_str());
            assert_eq!(found, want, "{shown:?}, {placed:?}");
        }
    }

    #[test]
    fn a_page_is_waited_for_once() {
        let start = Instant::now();
        let window = |bus: &str| ObjRef::new(bus, "1");
        let (chrome, other) = (window(BUS), window(":1.40"));
        let mut waited = Waited::default();
        for (ms, of, missed, again) in [
            (0, &chrome, false, false),
            // The first look at it, and the next ones.
            (100, &chrome, true, true),
            (400, &chrome, true, true),
            (500, &chrome, false, false),
            // It goes to a page that has nothing in it.
            (60_000, &chrome, true, true),
            (64_900, &chrome, true, true),
            (65_000, &chrome, true, false),
            (99_000, &chrome, true, false),
            // What another app does changes nothing for it.
            (99_100, &other, true, true),
            (99_200, &other, false, false),
            (99_300, &chrome, true, false),
            // It has one again, and leaves that.
            (99_400, &chrome, false, false),
            (99_500, &chrome, true, true),
        ] {
            let now = start + Duration::from_millis(ms);
            let told = waited.look_again(&of.bus, missed.then_some(of), WITHIN, now);
            assert_eq!(told, again, "{ms} ms");
        }
    }
}

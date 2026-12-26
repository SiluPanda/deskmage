//! Where windows are on GNOME's Wayland.
//!
//! Wayland tells no app where its windows are. But GNOME's shell, which
//! draws them, is an app on the accessibility bus as well, and there it
//! says where: not whose a window is, nor what it is called, only how they
//! lie over each other. So the window in front is told by its size, which
//! its app knows: it is the topmost of those at least as large.
//!
//! In the shell's tree (GNOME 46 and 50) the stage holds a group of all
//! there is, its first child is a group of the windows, and in that come
//! the wallpaper and then a panel for each window, menu and tooltip, the
//! topmost last.
//!
//! A window is drawn with the shadow that its app puts around it, and most
//! apps do not count that as a part of the window. How wide it is depends
//! on the toolkit (`SHADOWS`). A window with another one has no known
//! place: better none than a wrong one, which would be clicked.
//!
//! Beside the group of the windows are the desktop's own parts, which lie
//! over them: the bar, the dock, a message. The shell calls sensitive what
//! of these takes the pointer.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use deskmage_core::geometry::{Point, Rect};
use deskmage_core::platform::{PlatformError, PlatformResult};
use tokio::sync::OnceCell;
use tokio::task::JoinSet;
use tokio::time::Instant;
use zbus::Connection;

use super::open::answer_of;
use super::roles::state;
use super::{ACCESSIBLE, COORD_SCREEN, ObjRef, apps, children, extents, lock, states};
use crate::capture::{Connect, connect_display};
use crate::dbus::{next_message, property};
use crate::startup::{self, Announced};

/// What the shell calls itself.
pub const NAME: &str = "gnome-shell";

/// How many children are looked at for the windows. They are in the first,
/// or in the second while a menu of the shell's own is open.
const FIRST: usize = 4;

/// How deep in one of the desktop's own parts is looked for what takes the
/// pointer.
const DEEP: usize = 12;

/// How long a desktop without the shell is taken to stay without it.
const ASK_AGAIN: Duration = Duration::from_secs(10);

/// A window grows into its place for a quarter of a second when it opens.
/// What is drawn is at rest once it has been the same for this long.
const STILL_FOR: Duration = Duration::from_millis(100);
const STILL_WITHIN: Duration = Duration::from_secs(1);
const LOOK_AGAIN: Duration = Duration::from_millis(25);

/// The shadows that apps draw: how much wider and higher than its window
/// something is drawn, and where in that the window begins. Qt's windows do
/// not count their title bar either.
const SHADOWS: &[[f64; 4]] = &[
    // Maximized. GTK 3 and Chromium count the shadow in, and so do menus.
    [0.0, 0.0, 0.0, 0.0],
    // libadwaita before 1.8, and since; its message dialogs.
    [122.0, 122.0, 61.0, 55.0],
    [50.0, 50.0, 25.0, 25.0],
    [44.0, 44.0, 22.0, 22.0],
    // In one half of the screen.
    [40.0, 40.0, 20.0, 20.0],
    // GTK 4 without libadwaita.
    [28.0, 29.0, 14.0, 12.0],
    // Qt before 6.8, and since: this one also maximized.
    [6.0, 33.0, 3.0, 30.0],
    [22.0, 60.0, 11.0, 49.0],
    [0.0, 38.0, 0.0, 38.0],
];

/// What holds the windows in the shell's tree, and what holds that and all
/// that lies over them.
#[derive(Clone)]
struct Parts {
    all: ObjRef,
    windows: ObjRef,
}

/// The shell, as far as windows go.
#[derive(Default)]
pub struct Shell {
    /// Its app, or when that was last looked for in vain.
    app: Mutex<Option<Result<ObjRef, Instant>>>,
    parts: Mutex<Option<Parts>>,
    /// What was drawn when it last was at rest.
    still: Mutex<Option<Vec<Rect>>>,
    raises: OnceCell<bool>,
    /// How X11 programs reach it: it listens to launchers among them.
    x11: Option<Connect>,
}

impl Shell {
    /// The one of the desktop that deskmage runs on.
    pub fn here() -> Shell {
        Shell {
            x11: Some(Arc::new(connect_display)),
            ..Shell::default()
        }
    }

    /// The same, for launchers with `x11`.
    #[cfg(test)]
    pub fn told_by(self, x11: Connect) -> Shell {
        Shell {
            x11: Some(x11),
            ..self
        }
    }

    /// Tell it that the user asks for the app called `app` now. `None`: it
    /// cannot be told.
    pub async fn announce(&self, app: &str) -> Option<Announced> {
        startup::announce(self.x11.clone()?, app, startup::TOLD_WITHIN).await
    }

    /// One that raises the window that gets the keys, or may not.
    #[cfg(test)]
    pub fn raising(raises: bool) -> Shell {
        Shell {
            raises: OnceCell::new_with(Some(raises)),
            ..Shell::default()
        }
    }

    /// Whether this desktop is GNOME's.
    pub async fn is_there(&self, conn: &Connection) -> bool {
        self.app(conn).await.is_some()
    }

    async fn app(&self, conn: &Connection) -> Option<ObjRef> {
        match &*lock(&self.app) {
            Some(Ok(app)) => return Some(app.clone()),
            Some(Err(when)) if when.elapsed() < ASK_AGAIN => return None,
            _ => {}
        }
        let mut set = JoinSet::new();
        for app in apps(conn).await.ok()? {
            let conn = conn.clone();
            set.spawn(async move {
                let name = property::<String>(&conn, &app.bus, &app.path, ACCESSIBLE, "Name").await;
                name.is_ok_and(|n| n == NAME).then_some(app)
            });
        }
        let mut found = None;
        while let Some(answer) = set.join_next().await {
            if let Ok(Some(app)) = answer {
                found = Some(app);
                break;
            }
        }
        *lock(&self.app) = Some(found.clone().ok_or_else(Instant::now));
        found
    }

    /// What is drawn for windows, the topmost last, once it is at rest.
    /// `None`: that cannot be told, or no window is shown (the overview,
    /// the lock screen).
    pub async fn drawn(&self, conn: &Connection) -> Option<Vec<Rect>> {
        let mut now = self.look(conn).await?;
        if lock(&self.still).as_ref() == Some(&now) {
            return Some(now);
        }
        let shell = self.app(conn).await?;
        // It tells of a window that comes or goes, not of one that grows.
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(shell.bus.as_str())
            .build()
            .ok()?;
        let mut news = zbus::MessageStream::for_match_rule(rule, conn, None)
            .await
            .ok()?;
        let end = Instant::now() + STILL_WITHIN;
        let mut since = Instant::now();
        loop {
            let look = Instant::now() + LOOK_AGAIN;
            tokio::select! {
                Some(_) = next_message(&mut news) => {}
                () = tokio::time::sleep_until(look) => {}
            }
            let next = self.look(conn).await?;
            if next != now {
                (now, since) = (next, Instant::now());
            } else if since.elapsed() >= STILL_FOR {
                *lock(&self.still) = Some(now.clone());
                return Some(now);
            }
            if Instant::now() >= end {
                return None;
            }
        }
    }

    /// What is drawn for windows right now.
    async fn look(&self, conn: &Connection) -> Option<Vec<Rect>> {
        let known = lock(&self.parts).clone();
        if let Some(parts) = known {
            match read(conn, &parts.windows).await {
                Ok(drawn) => return drawn,
                Err(PlatformError::Timeout(_)) => return None,
                // It is another one now.
                Err(_) => *lock(&self.parts) = None,
            }
        }
        let shell = self.app(conn).await?;
        let parts = find(conn, &shell).await?;
        let drawn = read(conn, &parts.windows).await.ok()?;
        *lock(&self.parts) = Some(parts);
        drawn
    }

    /// Whether a click at `at` goes to the desktop itself, whatever window
    /// is drawn there: to its bar, its dock, a message. `None`: that cannot
    /// be told, or nobody has looked for the windows yet.
    pub async fn takes(&self, conn: &Connection, at: Point) -> Option<bool> {
        let parts = lock(&self.parts).clone()?;
        let mut there = children(conn, &parts.all).await.ok()?;
        there.retain(|part| *part != parts.windows);
        for _ in 0..DEEP {
            let mut set = JoinSet::new();
            for part in there.drain(..) {
                let conn = conn.clone();
                set.spawn(async move { over(&conn, &part, at).await });
            }
            while let Some(answer) = set.join_next().await {
                match answer.ok()? {
                    Ok(Over::Takes) => return Some(true),
                    Ok(Over::Holds(parts)) => there.extend(parts),
                    // It has just gone.
                    Ok(Over::Elsewhere) | Err(PlatformError::ElementGone) => {}
                    Err(_) => return None,
                }
            }
            if there.is_empty() {
                return Some(false);
            }
        }
        None
    }

    /// The window that its app gives the frame `own` and says is in front:
    /// which of `drawn` it is, and its frame on the screen.
    pub async fn front(&self, drawn: &[Rect], own: Rect) -> Option<(usize, Rect)> {
        let front = front(drawn, own)?;
        // Of two alike it is the upper one, if what gets the keys is
        // raised.
        if !front.only && !*self.raises.get_or_init(ask_whether_it_raises).await {
            return None;
        }
        Some((front.index, front.frame))
    }
}

/// What a part of the desktop itself is at a place on the screen.
enum Over {
    Elsewhere,
    Takes,
    /// It lets the pointer through, but what is in it may not.
    Holds(Vec<ObjRef>),
}

async fn over(conn: &Connection, part: &ObjRef, at: Point) -> PlatformResult<Over> {
    let there = extents(conn, part, COORD_SCREEN).await?;
    if !there.is_some_and(|r| r.contains(at)) {
        return Ok(Over::Elsewhere);
    }
    let states = states(conn, part).await?;
    if !states.on_screen() {
        return Ok(Over::Elsewhere);
    }
    if states.has(state::SENSITIVE) {
        return Ok(Over::Takes);
    }
    children(conn, part).await.map(Over::Holds)
}

/// The group in the tree of `shell` that holds the windows: what comes
/// first in it, the wallpaper, covers the whole screen.
async fn find(conn: &Connection, shell: &ObjRef) -> Option<Parts> {
    let stage = children(conn, shell).await.ok()?.into_iter().next()?;
    for all in children(conn, &stage).await.ok()?.into_iter().take(FIRST) {
        let Some(screen) = extents(conn, &all, COORD_SCREEN).await.ok().flatten() else {
            continue;
        };
        let groups = children(conn, &all).await.unwrap_or_default();
        for group in groups.into_iter().take(FIRST) {
            let first = children(conn, &group).await.unwrap_or_default();
            let Some(first) = first.into_iter().next() else {
                continue;
            };
            let at = extents(conn, &first, COORD_SCREEN).await.ok().flatten();
            if at.and_then(|r| r.intersection(&screen)) == Some(screen) {
                return Some(Parts {
                    all,
                    windows: group,
                });
            }
        }
    }
    None
}

/// Where what is in `group` is drawn. `None`: the group is not shown.
async fn read(conn: &Connection, group: &ObjRef) -> PlatformResult<Option<Vec<Rect>>> {
    let (shown, drawn) = tokio::join!(states(conn, group), children(conn, group));
    if !shown?.on_screen() {
        return Ok(None);
    }
    let mut set = JoinSet::new();
    // Without the wallpaper.
    for (i, w) in drawn?.into_iter().enumerate().skip(1) {
        let conn = conn.clone();
        set.spawn(async move { (i, extents(&conn, &w, COORD_SCREEN).await) });
    }
    let mut drawn = Vec::new();
    while let Some(answer) = set.join_next().await {
        let (i, at) =
            answer.map_err(|e| PlatformError::Backend(format!("looking for windows: {e}")))?;
        match at {
            // On another workspace, or minimized.
            Ok(None) | Err(PlatformError::ElementGone) => {}
            Ok(Some(at)) => drawn.push((i, at)),
            Err(e) => return Err(e),
        }
    }
    drawn.sort_by_key(|(i, _)| *i);
    Ok(Some(drawn.into_iter().map(|(_, at)| at).collect()))
}

/// Whether the window that gets the keys is put on top of the others. GNOME
/// does that, unless it is told not to.
async fn ask_whether_it_raises() -> bool {
    let setting = async |key: &str| {
        let where_it_is = ["get", "org.gnome.desktop.wm.preferences", key];
        answer_of("gsettings", where_it_is).await
    };
    let (focus, raise) = tokio::join!(setting("focus-mode"), setting("raise-on-click"));
    focus.as_deref() == Some("'click'") && raise.as_deref() == Some("true")
}

/// The window in front among what is drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Front {
    index: usize,
    frame: Rect,
    /// There is none like it at another place.
    only: bool,
}

/// The topmost of `drawn` that is as large as a window that its app gives
/// the frame `own`. What is smaller lies over it: a menu, a tooltip.
fn front(drawn: &[Rect], own: Rect) -> Option<Front> {
    // Pixels of the screen to one of the app's (2 on a HiDPI screen).
    let mut found = [1.0, 2.0, 3.0, 4.0].into_iter().filter_map(|k| {
        let as_large = |r: &Rect| r.w / k >= own.w - 1.0 && r.h / k >= own.h - 1.0;
        let index = drawn.iter().rposition(as_large)?;
        let frame = frame_in(drawn[index], own, k)?;
        let same = |r: &Rect| frame_in(*r, own, k).is_none_or(|f| f == frame);
        let only = drawn[..index].iter().all(same);
        Some(Front { index, frame, only })
    });
    let front = found.next()?;
    found.next().is_none().then_some(front)
}

/// The frame on the screen of the window `own`, if it can be the one that
/// is drawn, with its shadow, as `drawn`.
fn frame_in(drawn: Rect, own: Rect, k: f64) -> Option<Rect> {
    let near = |a: f64, b: f64| (a - b).abs() <= 1.0;
    if own.w <= 0.0 || own.h <= 0.0 {
        return None;
    }
    let (wider, higher) = (drawn.w / k - own.w, drawn.h / k - own.h);
    let (x, y) = if own.x != 0.0 || own.y != 0.0 {
        // Firefox counts from the corner of the shadow. That is as wide at
        // the left as at the right, and as much above and below together.
        let both = 2.0 * own.x;
        let fits = own.x >= 0.0 && own.y >= 0.0 && near(wider, both) && near(higher, both);
        fits.then_some((own.x, own.y))?
    } else {
        let fits = |[w, h, ..]: &&[f64; 4]| near(wider, *w) && near(higher, *h);
        let [_, _, x, y] = *SHADOWS.iter().find(fits)?;
        (x, y)
    };
    Some(Rect::new(
        drawn.x + x * k,
        drawn.y + y * k,
        own.w * k,
        own.h * k,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const EDITOR: Rect = Rect::new(0.0, 0.0, 800.0, 600.0);

    /// The frame of the window in front, if it is told.
    fn told(drawn: &[Rect], own: Rect) -> Option<(usize, Rect, bool)> {
        front(drawn, own).map(|f| (f.index, f.frame, f.only))
    }

    #[test]
    fn a_window_is_found_in_the_shadow_that_its_toolkit_draws() {
        let maximized = Rect::new(66.0, 32.0, 1374.0, 868.0);
        let own = |w, h| Rect::new(0.0, 0.0, w, h);
        for (drawn, own, frame) in [
            // As measured in GNOME 46 and 50: a maximized window,
            (maximized, own(1374.0, 868.0), maximized),
            // libadwaita's, old and new,
            (
                Rect::new(259.0, 99.0, 922.0, 722.0),
                EDITOR,
                Rect::new(320.0, 154.0, 800.0, 600.0),
            ),
            (
                Rect::new(100.0, 100.0, 850.0, 650.0),
                EDITOR,
                Rect::new(125.0, 125.0, 800.0, 600.0),
            ),
            // GTK 4's own,
            (
                Rect::new(338.0, 109.0, 828.0, 629.0),
                EDITOR,
                Rect::new(352.0, 121.0, 800.0, 600.0),
            ),
            // Qt's, below its title bar,
            (
                Rect::new(216.0, 182.0, 806.0, 633.0),
                EDITOR,
                Rect::new(219.0, 212.0, 800.0, 600.0),
            ),
            // GTK 3's, which counts its shadow in,
            (
                Rect::new(100.0, 50.0, 952.0, 652.0),
                own(952.0, 652.0),
                Rect::new(100.0, 50.0, 952.0, 652.0),
            ),
            // and Firefox's, which counts from its corner.
            (
                Rect::new(100.0, 50.0, 952.0, 652.0),
                Rect::new(26.0, 23.0, 900.0, 600.0),
                Rect::new(126.0, 73.0, 900.0, 600.0),
            ),
        ] {
            assert_eq!(told(&[drawn], own), Some((0, frame, true)), "{drawn:?}");
        }
        // A shadow that nobody has measured, and one that no app draws.
        assert_eq!(told(&[Rect::new(0.0, 0.0, 870.0, 670.0)], EDITOR), None);
        let firefox = Rect::new(26.0, 23.0, 900.0, 600.0);
        assert_eq!(told(&[Rect::new(0.0, 0.0, 1100.0, 800.0)], firefox), None);
        assert_eq!(told(&[], EDITOR), None);
        assert_eq!(told(&[maximized], Rect::default()), None);
    }

    #[test]
    fn a_window_is_known_under_its_menus_and_not_under_another_window() {
        let at = |x| Rect::new(x, 99.0, 922.0, 722.0);
        let frame = |x| Rect::new(x + 61.0, 154.0, 800.0, 600.0);
        let maximized = Rect::new(66.0, 32.0, 1374.0, 868.0);
        let menu = Rect::new(900.0, 150.0, 260.0, 400.0);
        let tip = Rect::new(500.0, 150.0, 80.0, 31.0);
        // What is under it does not matter, nor does what is smaller.
        let drawn = [maximized, at(259.0), menu, tip];
        assert_eq!(told(&drawn, EDITOR), Some((1, frame(259.0), true)));
        // Something larger on top may hide it, whatever that is.
        assert_eq!(told(&[at(259.0), maximized], EDITOR), None);
        // Of two alike it is the upper one, if any.
        let two = [at(20.0), at(259.0)];
        assert_eq!(told(&two, EDITOR), Some((1, frame(259.0), false)));
        // It does not matter which of these it is.
        let whole = Rect::new(0.0, 0.0, 1374.0, 868.0);
        assert_eq!(
            told(&[maximized, maximized], whole),
            Some((1, maximized, true))
        );
    }

    #[test]
    fn a_screen_with_two_pixels_to_the_apps_one_is_told_by_the_size() {
        let maximized = Rect::new(132.0, 64.0, 2748.0, 1736.0);
        let drawn = Rect::new(518.0, 198.0, 1844.0, 1444.0);
        // A menu as wide as the window has pixels.
        let menu = Rect::new(1200.0, 300.0, 820.0, 900.0);
        let frame = Rect::new(640.0, 308.0, 1600.0, 1200.0);
        let all = [maximized, drawn, menu];
        assert_eq!(told(&all, EDITOR), Some((1, frame, true)));
    }

    #[tokio::test]
    async fn of_two_alike_the_upper_one_is_in_front_only_if_windows_are_raised() {
        let at = |x| Rect::new(x, 99.0, 922.0, 722.0);
        let (one, two) = ([at(259.0)], [at(20.0), at(259.0)]);
        let frame = Rect::new(320.0, 154.0, 800.0, 600.0);
        for raises in [true, false] {
            let shell = Shell::raising(raises);
            assert_eq!(shell.front(&one, EDITOR).await, Some((0, frame)));
            let told = shell.front(&two, EDITOR).await;
            assert_eq!(told, raises.then_some((1, frame)), "{raises}");
        }
    }
}

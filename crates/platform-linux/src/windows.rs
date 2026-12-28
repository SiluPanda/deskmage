//! The windows of an X11 screen: whose they are, where they are, and
//! bringing one to the front.
//!
//! Accessibility alone does not do it. GTK 4 says where a control is in
//! its window, and never where the window is. And an app that already runs
//! is to come to the front, not to be started again.
//!
//! Wayland tells no app any of this. KDE's KWin tells all of it there
//! ([`crate::kwin`]), and GNOME's shell some ([`crate::a11y::shell`]).

use std::os::fd::AsRawFd;
use std::sync::Arc;

use deskmage_core::geometry::{Point, Rect};
use deskmage_core::platform::{PlatformError, PlatformResult, StreamHandle};
use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{self, AtomEnum, ConnectionExt as _, EventMask};
use x11rb::rust_connection::RustConnection;

use crate::capture::{Connect, connect_display, x_err};
use crate::poll_stop::PollStop;

/// One window.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Window {
    pub id: u32,
    /// The process that says it owns it.
    pub pid: Option<u32>,
    pub title: String,
    /// `WM_CLASS`: the instance's name, then the class.
    pub class: Vec<String>,
    /// Where it is on the screen, without the shadow its app draws.
    pub frame: Rect,
    /// The same with the shadow. (Told on X11.)
    pub outer: Rect,
    /// On the screen now (not minimized, nor on another workspace).
    pub shown: bool,
    /// The one that takes the keys.
    pub active: bool,
    /// A menu or the like: the window manager leaves it alone.
    pub popup: bool,
    /// A part of the desktop itself: a panel, or the wallpaper.
    pub fixture: bool,
}

/// The desktop's windows, as its display server knows them.
pub trait Windows: Send + Sync {
    /// All of them, the topmost last.
    fn list(&self) -> PlatformResult<Vec<Window>>;
    /// Those that a click at a place of the screen goes to, by their ids: the
    /// outermost first, then what is in it. There may be some that are not
    /// listed: frames, parts of a window, the desktop's own.
    fn at(&self, place: Point) -> PlatformResult<Vec<u32>>;
    /// How much larger than usual the desktop has its apps draw.
    fn scale(&self) -> f64 {
        1.0
    }
    /// Whether apps know where on the screen their windows are. On Wayland
    /// they do not, and count from the corner of the window.
    fn apps_know(&self) -> bool {
        true
    }
    /// Ask the window manager to bring `id` to the front.
    fn activate(&self, id: u32) -> PlatformResult<()>;
    /// Call `changed` whenever a window opens or closes, or another one
    /// comes to the front, until the handle is dropped.
    fn watch(&self, changed: Box<dyn Fn() + Send>) -> PlatformResult<StreamHandle>;
}

/// What a window's own coordinates need to be the screen's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    /// Pixels of the screen to one of the app's (2 on a HiDPI screen).
    scale: f64,
    x: f64,
    y: f64,
}

impl Place {
    /// The place of all of an app that gives positions on the screen, in
    /// units of so many pixels.
    pub fn in_units_of(pixels: f64) -> Place {
        Place {
            scale: pixels,
            x: 0.0,
            y: 0.0,
        }
    }

    /// The place of something in it that counts from the same corner, in
    /// units so many times smaller.
    pub fn finer(self, times: f64) -> Place {
        Place {
            scale: self.scale / times,
            ..self
        }
    }

    pub fn put(&self, r: Rect) -> Rect {
        Rect::new(
            r.x * self.scale + self.x,
            r.y * self.scale + self.y,
            r.w * self.scale,
            r.h * self.scale,
        )
    }

    /// What `p`, a point on the screen, is in the app's own coordinates.
    pub fn own(&self, p: Point) -> Point {
        Point::new((p.x - self.x) / self.scale, (p.y - self.y) / self.scale)
    }

    /// The place of what its app gives the frame `own`, and is at `frame`
    /// on the screen. `None`: it is not as large there.
    pub fn between(own: Rect, frame: Rect) -> Option<Place> {
        fits(frame, own).map(|k| Place {
            scale: k,
            x: frame.x - own.x * k,
            y: frame.y - own.y * k,
        })
    }

    /// The place of the window (or, with `popup`, the popup) that an app
    /// calls `title` and gives the frame `own` in its own coordinates.
    /// `None` when no window fits, or several do and nothing tells them
    /// apart: a wrong place would be clicked, or left unmasked.
    pub fn of(
        windows: &[Window],
        pid: Option<u32>,
        title: &str,
        own: Rect,
        active: bool,
        popup: bool,
    ) -> Option<Place> {
        // An app in a sandbox has another pid outside of it. It is then
        // known by its title alone.
        let known = |w: &&Window| pid.is_some() && w.pid == pid;
        let by_pid = windows.iter().any(|w| w.popup == popup && known(&w));
        let mut found: Vec<(&Window, Place)> = windows
            .iter()
            .filter(|w| w.shown && w.popup == popup)
            .filter(|w| known(w) || (!by_pid && !title.is_empty() && w.title == title))
            .filter_map(|w| {
                let at = Place::between(own, w.frame);
                // GTK 3 and Chromium count the shadow in, on Wayland.
                let at = at.or_else(|| Place::between(own, w.outer));
                at.map(|p| (w, p))
            })
            .collect();
        if popup {
            // The one opened last is on top.
            found.drain(..found.len().saturating_sub(1));
        }
        for tell in [
            &(|w: &Window| w.title == title) as &dyn Fn(&Window) -> bool,
            &|w: &Window| active && w.active,
        ] {
            if found.len() > 1 && found.iter().any(|(w, _)| tell(w)) {
                found.retain(|(w, _)| tell(w));
            }
        }
        let (w, place) = found.first()?;
        let same = found.iter().all(|(o, _)| o.frame == w.frame);
        same.then_some(*place)
    }
}

/// Whether a window that its app gives the size of `own` can be the one at
/// `frame`: how many pixels of the screen one of the app's then is.
pub fn fits(frame: Rect, own: Rect) -> Option<f64> {
    [1.0, 2.0, 3.0, 4.0].into_iter().find(|k| {
        let near = |a: f64, b: f64| (a - b * k).abs() <= *k;
        own.w > 0.0 && near(frame.w, own.w) && near(frame.h, own.h)
    })
}

/// Gives the popups among `windows` that are of the app with the process
/// `pid` this pid, if they have another: an app in a sandbox has one of its
/// own in there. It is the same for all its windows, of which one is called
/// `title`, and has the frame `own` by what its app says.
pub fn know_popups(windows: &mut [Window], pid: u32, title: &str, own: Rect) {
    if title.is_empty() || windows.iter().any(|w| w.pid == Some(pid)) {
        return;
    }
    let as_large = |w: &Window| fits(w.frame, own).is_some() || fits(w.outer, own).is_some();
    let its = |w: &&Window| w.shown && !w.popup && w.title == title && as_large(w);
    let mut inside: Vec<Option<u32>> = windows.iter().filter(its).map(|w| w.pid).collect();
    inside.dedup();
    if let [Some(there)] = inside[..] {
        let popups = windows.iter_mut().filter(|w| w.popup);
        for w in popups.filter(|w| w.pid == Some(there)) {
            w.pid = Some(pid);
        }
    }
}

/// How many pixels the unit of an app is that gives positions on the screen,
/// and says that a window of its is at `own`. GTK 3, Qt 6, Firefox and
/// Chromium use larger ones on an X11 screen that is scaled by `scale`.
/// `None`: `own` is none of `windows`, in any of them.
pub fn unit(windows: &[Window], own: Rect, scale: f64) -> Option<f64> {
    [1.0, 2.0, 3.0, 4.0, scale].into_iter().find(|k| {
        let near = |a: f64, b: f64| (a - b * k).abs() <= *k;
        let is =
            |r: Rect| near(r.x, own.x) && near(r.y, own.y) && near(r.w, own.w) && near(r.h, own.h);
        let shown = windows.iter().filter(|w| w.shown);
        !own.is_empty() && shown.into_iter().any(|w| is(w.frame) || is(w.outer))
    })
}

/// The scale that the X resources `text` ask for: `Xft.dpi`, of which 96 is
/// the usual.
fn scale_in(text: &str) -> Option<f64> {
    let dpi = text.lines().find_map(|l| l.strip_prefix("Xft.dpi:"))?;
    let scale = dpi.trim().parse::<f64>().ok()? / 96.0;
    (1.0..=8.0).contains(&scale).then_some(scale)
}

/// `v`, a position on the screen, as the X server takes it.
pub(crate) fn coord(v: f64) -> i16 {
    v.round().clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16
}

/// How much larger than usual the desktop at `root` has its apps draw.
pub fn apps_scale(conn: &RustConnection, root: u32) -> f64 {
    let (name, kind) = (AtomEnum::RESOURCE_MANAGER, AtomEnum::STRING);
    let asked = conn.get_property(false, root, name, kind, 0, 65536);
    let text = asked.ok().and_then(|r| r.reply().ok());
    let text = text.map(|r| first_text(&r.value)).unwrap_or_default();
    scale_in(&text).unwrap_or(1.0)
}

x11rb::atom_manager! {
    /// The atoms used here.
    Atoms: AtomsCookie {
        _NET_CLIENT_LIST_STACKING,
        _NET_CLIENT_LIST,
        _NET_ACTIVE_WINDOW,
        _NET_WM_PID,
        _NET_WM_NAME,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_DESKTOP,
        _NET_WM_WINDOW_TYPE_DOCK,
        _GTK_FRAME_EXTENTS,
    }
}

/// [`Windows`] of an X server.
pub struct X11Windows {
    conn: RustConnection,
    root: u32,
    atoms: Atoms,
    /// For a connection of its own to each watch.
    connect: Connect,
}

impl X11Windows {
    pub fn new() -> PlatformResult<X11Windows> {
        X11Windows::over(Arc::new(connect_display))
    }

    pub(crate) fn over(connect: Connect) -> PlatformResult<X11Windows> {
        let (conn, screen) = connect()?;
        let root = conn.setup().roots[screen].root;
        let atoms = Atoms::new(&conn).map_err(x_err)?.reply().map_err(x_err)?;
        Ok(X11Windows {
            conn,
            root,
            atoms,
            connect,
        })
    }
}

/// A property's text, up to its first NUL.
fn first_text(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

impl Windows for X11Windows {
    fn list(&self) -> PlatformResult<Vec<Window>> {
        let (c, a, root) = (&self.conn, &self.atoms, self.root);
        let ask = |w: u32, atom: u32, max: u32| {
            c.get_property(false, w, atom, AtomEnum::ANY, 0, max)
                .map_err(x_err)
        };
        let stacked = ask(root, a._NET_CLIENT_LIST_STACKING, 65536)?;
        let listed = ask(root, a._NET_CLIENT_LIST, 65536)?;
        let active = ask(root, a._NET_ACTIVE_WINDOW, 1)?;
        let tree = c.query_tree(root).map_err(x_err)?;
        let ids = |r: &xproto::GetPropertyReply| -> Vec<u32> {
            r.value32().map(|v| v.collect()).unwrap_or_default()
        };
        let stacked = stacked.reply().map_err(x_err)?;
        let listed = listed.reply().map_err(x_err)?;
        let mut managed = ids(&stacked);
        if managed.is_empty() {
            managed = ids(&listed);
        }
        let active = ids(&active.reply().map_err(x_err)?).first().copied();
        let top = tree.reply().map_err(x_err)?.children;
        // Without a window manager that keeps a list, the windows are the
        // root's children. (An empty list is one: no window is open.)
        let none: u32 = AtomEnum::NONE.into();
        let unlisted = stacked.type_ == none && listed.type_ == none;
        let others = top.into_iter().filter(|w| !managed.contains(w));
        let mut asked = Vec::new();
        for (w, listed) in managed
            .iter()
            .map(|w| (*w, true))
            .chain(others.map(|w| (w, false)))
        {
            asked.push((
                w,
                listed,
                c.get_window_attributes(w).map_err(x_err)?,
                c.get_geometry(w).map_err(x_err)?,
                c.translate_coordinates(w, root, 0, 0).map_err(x_err)?,
                ask(w, a._NET_WM_PID, 1)?,
                ask(w, a._NET_WM_NAME, 1024)?,
                ask(w, AtomEnum::WM_NAME.into(), 1024)?,
                ask(w, AtomEnum::WM_CLASS.into(), 256)?,
                ask(w, a._GTK_FRAME_EXTENTS, 4)?,
                ask(w, a._NET_WM_WINDOW_TYPE, 32)?,
            ));
        }
        let mut out = Vec::new();
        for (id, listed, attrs, size, at, pid, name, old_name, class, shadow, kind) in asked {
            // One that went away meanwhile is left out.
            let (Ok(attrs), Ok(size), Ok(at)) = (attrs.reply(), size.reply(), at.reply()) else {
                continue;
            };
            let pid = pid.reply().ok().and_then(|r| ids(&r).first().copied());
            // Of those the window manager does not manage, the ones an app
            // put its name to (and not the frames the manager draws).
            let popup = !listed && attrs.override_redirect;
            if !listed && !(unlisted && !popup) && !(popup && pid.is_some()) {
                continue;
            }
            let text = |r: Result<xproto::GetPropertyReply, _>| {
                r.map(|r: xproto::GetPropertyReply| r.value)
                    .unwrap_or_default()
            };
            let title = Some(first_text(&text(name.reply())))
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| first_text(&text(old_name.reply())));
            let class = text(class.reply())
                .split(|b| *b == 0)
                .map(first_text)
                .filter(|s| !s.is_empty())
                .collect();
            let kind = kind.reply().map(|r| ids(&r)).unwrap_or_default();
            let fixture = kind.contains(&a._NET_WM_WINDOW_TYPE_DESKTOP)
                || kind.contains(&a._NET_WM_WINDOW_TYPE_DOCK);
            let shadow = shadow.reply().map(|r| ids(&r)).unwrap_or_default();
            let [left, right, over, under] = <[u32; 4]>::try_from(shadow)
                .unwrap_or_default()
                .map(f64::from);
            let outer = Rect::new(
                at.dst_x.into(),
                at.dst_y.into(),
                size.width.into(),
                size.height.into(),
            );
            out.push(Window {
                id,
                pid,
                title,
                class,
                frame: Rect::new(
                    outer.x + left,
                    outer.y + over,
                    (outer.w - left - right).max(0.0),
                    (outer.h - over - under).max(0.0),
                ),
                outer,
                shown: attrs.map_state == xproto::MapState::VIEWABLE,
                active: active == Some(id),
                popup,
                fixture,
            });
        }
        Ok(out)
    }

    fn at(&self, place: Point) -> PlatformResult<Vec<u32>> {
        let (x, y) = (coord(place.x), coord(place.y));
        let mut found = Vec::new();
        let mut inside = self.root;
        loop {
            // It minds what windows let through (the shadow of one, all of a
            // picture that floats over the screen).
            let asked = self.conn.translate_coordinates(self.root, inside, x, y);
            let there = asked.map_err(x_err)?.reply().map_err(x_err)?;
            if there.child == x11rb::NONE {
                return Ok(found);
            }
            inside = there.child;
            found.push(inside);
        }
    }

    fn scale(&self) -> f64 {
        apps_scale(&self.conn, self.root)
    }

    fn activate(&self, id: u32) -> PlatformResult<()> {
        // 2: asked by the user's own tool, which the window manager heeds
        // where it would ignore an app that pushes itself forward.
        let ask = xproto::ClientMessageEvent::new(
            32,
            id,
            self.atoms._NET_ACTIVE_WINDOW,
            [2, x11rb::CURRENT_TIME, 0, 0, 0],
        );
        let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
        self.conn
            .send_event(false, self.root, mask, ask)
            .map_err(x_err)?
            .check()
            .map_err(x_err)
    }

    fn watch(&self, changed: Box<dyn Fn() + Send>) -> PlatformResult<StreamHandle> {
        let (conn, _) = (self.connect)()?;
        let about = [
            self.atoms._NET_CLIENT_LIST,
            self.atoms._NET_CLIENT_LIST_STACKING,
            self.atoms._NET_ACTIVE_WINDOW,
        ];
        let events =
            xproto::ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE);
        conn.change_window_attributes(self.root, &events)
            .map_err(x_err)?
            .check()
            .map_err(x_err)?;
        let io = |e: std::io::Error| PlatformError::Backend(format!("window watch: {e}"));
        let mut poll = mio::Poll::new().map_err(io)?;
        let stop = PollStop::new(&poll, mio::Token(1)).map_err(io)?;
        let fd = conn.stream().as_raw_fd();
        poll.registry()
            .register(
                &mut mio::unix::SourceFd(&fd),
                mio::Token(0),
                mio::Interest::READABLE,
            )
            .map_err(io)?;
        let stopping = Arc::clone(&stop);
        std::thread::Builder::new()
            .name("deskmage-windows".into())
            .spawn(move || {
                let mut ready = mio::Events::with_capacity(4);
                while !stopping.stopped() {
                    let mut news = false;
                    loop {
                        match conn.poll_for_event() {
                            Ok(Some(Event::PropertyNotify(e))) => news |= about.contains(&e.atom),
                            Ok(Some(_)) => {}
                            Ok(None) => break,
                            Err(_) => return,
                        }
                    }
                    if news {
                        changed();
                    }
                    if let Err(e) = poll.poll(&mut ready, None)
                        && e.kind() != std::io::ErrorKind::Interrupted
                    {
                        return;
                    }
                }
            })
            .map_err(io)?;
        Ok(stop.into_handle())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::x11fake::{FakeX, ROOT, State};

    fn window(id: u32, title: &str, frame: Rect) -> Window {
        Window {
            id,
            pid: Some(7),
            title: title.into(),
            frame,
            shown: true,
            ..Window::default()
        }
    }

    /// Where `own` (the app's frame of a window called `title`) comes out.
    fn put(windows: &[Window], title: &str, own: Rect, active: bool) -> Option<Rect> {
        Place::of(windows, Some(7), title, own, active, false).map(|p| p.put(own))
    }

    #[test]
    fn a_window_is_found_by_its_app_size_and_title_or_not_at_all() {
        let own = Rect::new(0.0, 0.0, 400.0, 300.0);
        let (a, b) = (
            Rect::new(50.0, 60.0, 400.0, 300.0),
            Rect::new(900.0, 200.0, 400.0, 300.0),
        );
        let one = window(1, "One", a);
        let mut two = window(2, "Two", b);
        let both = [one.clone(), two.clone()];
        assert_eq!(put(&both, "Two", own, false), Some(b));
        // The same title and size, and nothing that tells them apart.
        two.title = "One".into();
        let same = [one.clone(), two.clone()];
        assert_eq!(put(&same, "One", own, true), None);
        two.active = true;
        assert_eq!(put(&[one.clone(), two], "One", own, true), Some(b));
        // Another size, another app, not on screen, a popup.
        let wide = Rect::new(0.0, 0.0, 500.0, 300.0);
        assert_eq!(put(&both, "One", wide, false), None);
        let other = Window {
            pid: Some(8),
            ..one.clone()
        };
        assert_eq!(put(&[other, both[1].clone()], "One", own, false), Some(b));
        let hidden = Window {
            shown: false,
            ..one.clone()
        };
        assert_eq!(put(&[hidden], "One", own, false), None);
        let popup = Window { popup: true, ..one };
        assert_eq!(put(&[popup], "One", own, false), None);
    }

    #[test]
    fn an_app_in_a_sandbox_is_known_by_its_windows_title() {
        let at = Rect::new(50.0, 60.0, 400.0, 300.0);
        let own = Rect::new(0.0, 0.0, 400.0, 300.0);
        // Its pid outside of the sandbox is not the one it says.
        let w = Window {
            pid: Some(2),
            ..window(1, "Contacts", at)
        };
        assert_eq!(
            put(std::slice::from_ref(&w), "Contacts", own, true),
            Some(at)
        );
        assert_eq!(put(std::slice::from_ref(&w), "Calendar", own, true), None);
        assert_eq!(put(&[w], "", own, true), None);
    }

    #[test]
    fn the_menus_of_an_app_in_a_sandbox_are_known_by_its_window() {
        let own = Rect::new(0.0, 0.0, 400.0, 300.0);
        let menu = Rect::new(10.0, 40.0, 180.0, 200.0);
        let inside = |w: Window, pid| Window {
            pid: Some(pid),
            ..w
        };
        let shown = Rect::new(60.0, 100.0, 180.0, 200.0);
        let popup = Window {
            popup: true,
            ..window(2, "", shown)
        };
        let contacts = window(1, "Contacts", Rect::new(50.0, 60.0, 400.0, 300.0));
        let place = |windows: &[Window], title: &str| {
            let mut windows = windows.to_vec();
            know_popups(&mut windows, 7, title, own);
            let menu = Place::of(&windows, Some(7), "", menu, false, true).map(|p| p.put(menu));
            let is_there = Place::of(&windows, Some(7), title, own, true, false).is_some();
            (menu, is_there)
        };
        let all = [inside(contacts.clone(), 2), inside(popup.clone(), 2)];
        assert_eq!(place(&all, "Contacts"), (Some(shown), true));
        assert_eq!(place(&all, "Calendar"), (None, false));
        // Another app's popup; two apps with a window like that.
        let all = [inside(contacts.clone(), 2), inside(popup.clone(), 3)];
        assert_eq!(place(&all, "Contacts"), (None, true));
        let all = [
            inside(contacts.clone(), 2),
            inside(contacts.clone(), 3),
            inside(popup.clone(), 2),
        ];
        assert_eq!(place(&all, "Contacts").0, None);
        // One that is in no sandbox.
        let all = [contacts, popup.clone(), inside(popup, 2)];
        assert_eq!(place(&all, "Contacts"), (Some(shown), true));
    }

    #[test]
    fn a_screen_with_two_pixels_to_the_apps_one_is_scaled() {
        let w = window(1, "One", Rect::new(100.0, 40.0, 800.0, 601.0));
        let own = Rect::new(0.0, 0.0, 400.0, 300.0);
        let place = Place::of(&[w], Some(7), "One", own, true, false).unwrap();
        assert_eq!(
            place.put(Rect::new(10.0, 20.0, 30.0, 40.0)),
            Rect::new(120.0, 80.0, 60.0, 80.0)
        );
        assert_eq!(place.own(Point::new(120.0, 80.0)), Point::new(10.0, 20.0));
    }

    /// Measured with gedit and Chrome, on GNOME's X11 desktop at 200%.
    #[test]
    fn the_unit_of_an_app_shows_in_what_it_says_of_its_window() {
        let at = |outer: Rect, frame: Rect| Window {
            outer,
            ..window(1, "One", frame)
        };
        let gedit = at(
            Rect::new(80.0, 18.0, 1904.0, 1598.0),
            Rect::new(132.0, 64.0, 1800.0, 1494.0),
        );
        let own = Rect::new(40.0, 9.0, 952.0, 799.0);
        let all = [gedit.clone()];
        assert_eq!(unit(&all, own, 2.0), Some(2.0));
        assert_eq!(unit(&all, gedit.outer, 2.0), Some(1.0));
        assert_eq!(unit(&all, gedit.frame, 1.0), Some(1.0));
        // Qt 6.4 adds the place of its window to the size.
        let wrong = Rect::new(40.0, 9.0, 992.0, 808.0);
        assert_eq!(unit(&all, wrong, 2.0), None);
        assert_eq!(unit(&all, Rect::default(), 2.0), None);
        // One that is not on the screen says nothing.
        let hidden = Window {
            shown: false,
            ..gedit
        };
        assert_eq!(unit(&[hidden], own, 2.0), None);
        let frame = Rect::new(150.0, 75.0, 600.0, 450.0);
        let odd = [at(frame, frame)];
        let own = Rect::new(100.0, 50.0, 400.0, 300.0);
        assert_eq!(unit(&odd, own, 1.5), Some(1.5));
        assert_eq!(unit(&odd, own, 1.0), None);
    }

    #[test]
    fn the_scale_of_a_desktop_is_in_its_resources() {
        assert_eq!(scale_in("Xcursor.size:\t48\nXft.dpi:\t192\n"), Some(2.0));
        assert_eq!(scale_in("Xft.dpi: 120"), Some(1.25));
        assert_eq!(scale_in("Xft.antialias:\t1"), None);
        assert_eq!(scale_in("Xft.dpi:\t0"), None);
        assert_eq!(scale_in("Xft.dpi:\tmany"), None);
    }

    #[test]
    fn a_page_in_smaller_units_counts_from_the_same_corner() {
        let own = Rect::new(0.0, 0.0, 1050.0, 880.0);
        let place = Place::between(own, Rect::new(467.0, 125.0, 1050.0, 880.0)).unwrap();
        let page = place.finer(1.5);
        // Chrome's button "Top", at (10, 39) in its window, at 150%.
        assert_eq!(
            page.put(Rect::new(15.0, 58.5, 57.0, 31.5)),
            Rect::new(477.0, 164.0, 38.0, 21.0)
        );
        assert_eq!(page.own(Point::new(477.0, 164.0)), Point::new(15.0, 58.5));
    }

    #[test]
    fn the_popup_on_top_is_the_one_opened_last() {
        let size = Rect::new(206.0, 6.0, 274.0, 418.0);
        let popup = |id, x| Window {
            popup: true,
            ..window(id, "", Rect::new(x, 19.0, 274.0, 418.0))
        };
        let open = [popup(1, 300.0), popup(2, 1166.0)];
        let place = Place::of(&open, Some(7), "Main Menu", size, false, true).unwrap();
        assert_eq!(place.put(size), open[1].frame);
    }

    /// An editor with a shadow, an iconified window, a menu, the window
    /// manager's own window.
    fn screen() -> State {
        let mut st = State::default();
        st.windows = vec![
            (0x60_0001, 74, 40, 452, 352, true),
            (0x60_0002, 0, 0, 100, 100, false),
            (0x60_0003, 300, 90, 274, 418, true),
            (0x20_0001, 0, 0, 1920, 24, true),
        ];
        st.override_redirect = vec![0x60_0003, 0x20_0001];
        st.set_prop(
            ROOT,
            "_NET_CLIENT_LIST_STACKING",
            33,
            vec![0x60_0002, 0x60_0001],
        );
        st.set_prop(ROOT, "_NET_CLIENT_LIST", 33, vec![0x60_0001, 0x60_0002]);
        st.set_prop(ROOT, "_NET_ACTIVE_WINDOW", 33, vec![0x60_0001]);
        for w in [0x60_0001, 0x60_0002, 0x60_0003] {
            st.set_prop(w, "_NET_WM_PID", 6, vec![4711]);
        }
        st.set_prop(0x60_0001, "_GTK_FRAME_EXTENTS", 6, vec![26, 26, 23, 29]);
        st.set_text(0x60_0001, "_NET_WM_NAME", "Käse – Text Editor");
        st.set_text(
            0x60_0001,
            "WM_CLASS",
            "gnome-text-editor\0Gnome-text-editor\0",
        );
        st.set_text(0x60_0002, "WM_NAME", "Old");
        st
    }

    fn windows(fake: FakeX) -> (Arc<FakeX>, X11Windows) {
        let fake = Arc::new(fake);
        let f = fake.clone();
        let windows = X11Windows::over(Arc::new(move || Ok((f.connect(), 0)))).unwrap();
        (fake, windows)
    }

    #[test]
    fn the_windows_of_a_screen_are_listed_with_whose_they_are() {
        let (fake, w) = windows(FakeX::start(screen()).0);
        let list = w.list().unwrap();
        let ids: Vec<u32> = list.iter().map(|w| w.id).collect();
        assert_eq!(ids, [0x60_0002, 0x60_0001, 0x60_0003], "topmost last");
        let editor = &list[1];
        assert_eq!(editor.title, "Käse – Text Editor");
        assert_eq!(editor.class, ["gnome-text-editor", "Gnome-text-editor"]);
        assert_eq!(editor.pid, Some(4711));
        assert_eq!(editor.frame, Rect::new(100.0, 63.0, 400.0, 300.0));
        assert!(editor.shown && editor.active && !editor.popup);
        assert_eq!(list[0].title, "Old");
        assert!(!list[0].shown && !list[0].active);
        assert!(list[2].popup && list[2].shown);

        w.activate(0x60_0002).unwrap();
        let log = fake.take_log();
        assert_eq!(log, ["_NET_ACTIVE_WINDOW 0x600002 2 to 0x100"]);
    }

    #[test]
    fn what_a_click_goes_to_is_the_topmost_window_and_what_is_in_it() {
        let mut st = screen();
        // The editor, in a frame that the window manager drew, with a part
        // that is a window, too.
        st.windows.push((0x20_0002, 70, 30, 460, 362, true));
        st.inner = vec![(0x20_0002, 0x60_0001), (0x60_0001, 0x60_0009)];
        let (fake, w) = windows(FakeX::start(st).0);
        let at = |x, y| w.at(Point::new(x, y)).unwrap();
        assert_eq!(at(200.0, 60.4), [0x20_0002, 0x60_0001, 0x60_0009]);
        assert_eq!(at(560.0, 460.0), [0x60_0003]);
        assert_eq!(at(1500.0, 900.0), [0u32; 0]);
        // Of the bar on top, a click goes through all but its left part.
        let mut st = fake.state.lock().unwrap();
        st.inner.clear();
        st.lets_through = vec![(0x20_0001, 400)];
        drop(st);
        assert_eq!(at(100.0, 12.0), [0x20_0001]);
        assert_eq!(at(1000.0, 12.0), [0u32; 0]);
    }

    #[test]
    fn without_a_window_manager_the_roots_children_are_the_windows() {
        let mut st = screen();
        st.props.retain(|(w, _), _| *w != ROOT);
        let (_fake, w) = windows(FakeX::start(st).0);
        let ids: Vec<(u32, bool)> = w.list().unwrap().iter().map(|w| (w.id, w.popup)).collect();
        assert_eq!(
            ids,
            [(0x60_0001, false), (0x60_0002, false), (0x60_0003, true)]
        );
    }

    #[test]
    fn an_empty_list_of_windows_means_that_none_is_open() {
        let mut st = screen();
        for list in ["_NET_CLIENT_LIST_STACKING", "_NET_CLIENT_LIST"] {
            st.set_prop(ROOT, list, 33, Vec::new());
        }
        let (_fake, w) = windows(FakeX::start(st).0);
        // What is there besides are helpers' windows, which nobody sees.
        let ids: Vec<(u32, bool)> = w.list().unwrap().iter().map(|w| (w.id, w.popup)).collect();
        assert_eq!(ids, [(0x60_0003, true)]);
    }

    #[test]
    fn a_watch_rings_when_another_window_comes_to_the_front() {
        let (fake, w) = windows(FakeX::start(screen()).0);
        let (tx, rx) = std::sync::mpsc::channel();
        let ring = move || {
            let _ = tx.send(());
        };
        let watch = w.watch(Box::new(ring)).unwrap();
        assert!(fake.properties_watched());
        fake.root_property_changed("_NET_WORKAREA");
        fake.root_property_changed("_NET_ACTIVE_WINDOW");
        let wait = std::time::Duration::from_secs(10);
        rx.recv_timeout(wait).expect("it did not ring");
        drop(watch);
        // The thread has gone, and its end of the channel with it.
        let gone = Err(std::sync::mpsc::RecvTimeoutError::Disconnected);
        assert_eq!(rx.recv_timeout(wait), gone, "it rang for something else");
    }
}

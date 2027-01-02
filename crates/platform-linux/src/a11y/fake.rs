//! A fake desktop on the accessibility bus, for tests: the registry and
//! its apps, served by one peer with the AT-SPI interfaces' own
//! signatures. Objects are found by (destination bus name, path), as on a
//! real bus where each app is its own connection.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use zbus::message::Header;
use zbus::{OwnedObjectPath, fdo};

use super::roles::{States, role, state};
use super::showing::{COLLECTION, Rule};
use super::{
    ACCESSIBLE, ACTION, APPLICATION, COMPONENT, COORD_SCREEN, COORD_WINDOW, DOCUMENT,
    EDITABLE_TEXT, NULL_PATH, REGISTRY, ROOT_PATH, SELECTION, TEXT, VALUE, shell,
};

/// An AT-SPI relation: its type and the objects it points to.
type Relation = (u32, Vec<(String, OwnedObjectPath)>);

pub type Key = (String, String);

/// What is drawn for a window, as the shell has it.
pub type Drawn = (i32, i32, i32, i32);

/// The shell's bus name, and the objects in its tree that hold the windows.
pub const SHELL: &str = ":1.2";
pub const STAGE: &str = "/org/a11y/atspi/accessible/stage";
pub const WINDOWS: &str = "/org/a11y/atspi/accessible/windows";
/// An action that is done and not listed.
pub const UNLISTED: &str = "unlisted";
/// Where the shell says that what is not shown is.
const NOWHERE: Drawn = (i32::MIN, i32::MIN, i32::MIN, i32::MIN);

#[derive(Clone, Debug, Default)]
pub struct Node {
    pub role: u32,
    pub name: String,
    pub states: Vec<u32>,
    /// On the screen; in the window for a GTK 4 app, and on Wayland.
    pub extents: (i32, i32, i32, i32),
    /// For GTK 3 and Chromium on Wayland: the corner of the menu or popover
    /// that it is in. "In the window" counts from that.
    pub corner: (i32, i32),
    /// `ATSPI_COMPONENT_LAYER_…`.
    pub layer: u32,
    pub interfaces: Vec<&'static str>,
    pub children: Vec<Key>,
    pub parent: Option<Key>,
    pub text: String,
    /// Drawn in place of each character of the text.
    pub draws: Option<char>,
    pub actions: Vec<&'static str>,
    pub value: f64,
    /// The least and the greatest value. The same: it does not say.
    pub range: (f64, f64),
    pub caret: i32,
    /// The part of the text that is selected.
    pub selected: Option<(i32, i32)>,
    pub labelled_by: Option<Key>,
    pub attributes: HashMap<String, String>,
    /// Every call on it fails, as an app that does not answer in time.
    pub broken: bool,
    /// Only listing its children fails.
    pub broken_children: bool,
}

impl Node {
    pub fn new(role: u32, name: &str) -> Node {
        Node {
            role,
            name: name.into(),
            states: vec![
                state::ENABLED,
                state::SENSITIVE,
                state::SHOWING,
                state::VISIBLE,
            ],
            interfaces: vec![ACCESSIBLE, COMPONENT],
            caret: -1,
            ..Default::default()
        }
    }

    pub fn at(mut self, x: i32, y: i32, w: i32, h: i32) -> Node {
        self.extents = (x, y, w, h);
        self
    }

    pub fn from(mut self, x: i32, y: i32) -> Node {
        self.corner = (x, y);
        self
    }

    pub fn with(mut self, iface: &'static str) -> Node {
        self.interfaces.push(iface);
        self
    }

    pub fn state(mut self, s: u32) -> Node {
        self.states.push(s);
        self
    }

    pub fn without(mut self, s: u32) -> Node {
        self.states.retain(|x| *x != s);
        self
    }

    pub fn text(mut self, t: &str) -> Node {
        self.text = t.into();
        self.interfaces.push(TEXT);
        self
    }

    pub fn actions(mut self, a: &[&'static str]) -> Node {
        self.actions = a.to_vec();
        self.interfaces.push(ACTION);
        self
    }
}

/// What an editable text is asked for.
#[derive(Clone, Debug)]
pub enum Change {
    Contents(String),
    Insert(i32, String),
    Delete(i32, i32),
    Caret(i32),
}

impl Node {
    fn change(&mut self, change: Change) {
        let mut chars: Vec<char> = self.text.chars().collect();
        let within = |at: i32| (at.max(0) as usize).min(chars.len());
        match change {
            Change::Contents(new) => self.text = new,
            Change::Insert(at, new) => {
                let from = within(at);
                chars.splice(from..from, new.chars());
                self.text = chars.into_iter().collect();
                // A caret that is right there stays before the text, as
                // GTK 4's.
                if self.caret > at {
                    self.caret += new.chars().count() as i32;
                }
            }
            Change::Delete(start, end) => {
                let (from, to) = (within(start), within(end));
                chars.drain(from.min(to)..to);
                self.text = chars.into_iter().collect();
                (self.caret, self.selected) = (start, None);
            }
            Change::Caret(at) => (self.caret, self.selected) = (at, None),
        }
    }
}

/// How long Firefox takes for what it says it has done.
const AFTER_THAT: Duration = Duration::from_millis(60);

/// The desktop, and a log of what was asked of it.
#[derive(Debug)]
pub struct Desktop {
    pub nodes: HashMap<Key, Node>,
    pub pids: HashMap<String, u32>,
    /// The apps (bus names) made with GTK 4.
    pub gtk4: Vec<String>,
    /// Those made with Chromium. The others are made with GTK 3.
    pub chromium: Vec<String>,
    /// Those made with Firefox's: they say at once that a text has changed,
    /// and change it a moment later. What they are asked meanwhile is lost.
    /// Asked for more of a text than there is, they give nothing.
    pub gecko: Vec<String>,
    /// How many more times these are asked where a page of theirs is before
    /// they know that, or where anything in it is, or what it is called.
    pub unheard: u32,
    /// Those made with Qt.
    pub qt: Vec<String>,
    /// Nothing takes the focus when asked to.
    pub no_focus: bool,
    pub changing: Option<(Key, Instant, Change)>,
    pub lost: Vec<Change>,
    /// These say that they have changed, and never do.
    pub deaf: Vec<Key>,
    /// How many pixels a unit is of those made with Chromium, which are
    /// asked for points in pixels.
    pub pixels: f64,
    /// What one of these found in a page the last time, and how many more
    /// questions it answers with that, before it has looked again.
    pub found: Option<Key>,
    pub slow: u32,
    /// Those of them that tell of nothing in their windows, until they are
    /// asked for attributes; and how many more times a page is empty then,
    /// before it has its tree.
    pub asleep: Vec<String>,
    /// Until then, these do not even tell of their windows.
    pub shut: Vec<String>,
    pub late: u32,
    /// Those whose page has not come all the way: it is empty until somebody
    /// asks what is at a point in it.
    pub coming: Vec<String>,
    /// What is elsewhere in a page of one of them by now. The app hears that
    /// once somebody has asked what is at a point in the page, and gives so
    /// many more answers before it does.
    pub moves: Vec<(Key, (i32, i32, i32, i32))>,
    pub hears: u32,
    pub looks: bool,
    /// This moves on each time that somebody asks where it is, and how often
    /// that was.
    pub restless: Option<(Key, u32)>,
    /// The apps that were asked for attributes, each time.
    pub asked: Vec<String>,
    /// Those too early in their start to say so.
    pub starting: Vec<String>,
    /// How many more times the active window says that it is not.
    pub takes_back: u32,
    /// No app knows where its windows are.
    pub wayland: bool,
    /// What the shell draws the next times that it is asked, one after the
    /// other.
    pub next_drawn: VecDeque<Vec<Drawn>>,
    /// Calls that change something, in order.
    pub log: Vec<String>,
    /// Objects whose text was read.
    pub texts_read: Vec<Key>,
    /// Those that were asked, and did not answer.
    pub silent: Vec<Key>,
    pub registered: Vec<String>,
    /// Bumped at each registration, for tests to wait on.
    pub registrations: tokio::sync::watch::Sender<usize>,
}

pub type Shared = Arc<Mutex<Desktop>>;

impl Desktop {
    /// A browser brings something into view. GTK 4 says that it cannot, the
    /// others that they did not.
    fn scrolls(&mut self, k: &Key, how: String) -> fdo::Result<bool> {
        let browser = self.chromium.contains(&k.0) || self.gecko.contains(&k.0);
        if self.gtk4.contains(&k.0) {
            return Err(fdo::Error::NotSupported(String::new()));
        }
        if browser {
            self.log.push(how);
        }
        Ok(browser)
    }

    pub fn new() -> Desktop {
        let mut nodes = HashMap::new();
        let mut root = Node::new(role::FRAME, "main");
        root.role = 14; // ATSPI_ROLE_DESKTOP_FRAME
        root.interfaces = vec![ACCESSIBLE];
        nodes.insert((REGISTRY.into(), ROOT_PATH.into()), root);
        Desktop {
            nodes,
            pids: HashMap::new(),
            gtk4: Vec::new(),
            chromium: Vec::new(),
            gecko: Vec::new(),
            unheard: 0,
            qt: Vec::new(),
            no_focus: false,
            changing: None,
            lost: Vec::new(),
            deaf: Vec::new(),
            pixels: 1.0,
            found: None,
            slow: 0,
            asleep: Vec::new(),
            shut: Vec::new(),
            late: 0,
            coming: Vec::new(),
            moves: Vec::new(),
            hears: 0,
            looks: false,
            restless: None,
            asked: Vec::new(),
            starting: Vec::new(),
            takes_back: 0,
            wayland: false,
            next_drawn: VecDeque::new(),
            log: Vec::new(),
            texts_read: Vec::new(),
            silent: Vec::new(),
            registered: Vec::new(),
            registrations: tokio::sync::watch::Sender::new(0),
        }
    }

    /// An app on bus name `bus`, run by process `pid`.
    pub fn app(&mut self, bus: &str, pid: u32, name: &str) {
        self.pids.insert(bus.into(), pid);
        let mut node = Node::new(role::APPLICATION, name);
        node.states.clear();
        node.interfaces = vec![ACCESSIBLE, APPLICATION];
        node.parent = Some((REGISTRY.into(), ROOT_PATH.into()));
        self.nodes.insert((bus.into(), ROOT_PATH.into()), node);
        self.node(REGISTRY, ROOT_PATH)
            .children
            .push((bus.into(), ROOT_PATH.into()));
    }

    /// Add `node` at `path` in `bus`'s app, under `parent`.
    pub fn add(&mut self, bus: &str, path: &str, parent: &str, mut node: Node) {
        node.parent = Some((bus.into(), parent.into()));
        self.node(bus, parent)
            .children
            .push((bus.into(), path.into()));
        self.nodes.insert((bus.into(), path.into()), node);
    }

    /// Make this GNOME's Wayland, with `drawn` on the screen (1920×1080).
    pub fn gnome_wayland(&mut self, drawn: &[Drawn]) {
        self.wayland = true;
        self.app(SHELL, 4_000_002, shell::NAME);
        let group = |at: Drawn| Node::new(role::PANEL, "").at(at.0, at.1, at.2, at.3);
        let stage = Node::new(role::WINDOW, "").at(0, 54, 88, 55);
        let (all, bar) = (&format!("{STAGE}/all"), &format!("{STAGE}/bar"));
        self.add(SHELL, STAGE, ROOT_PATH, stage);
        self.add(SHELL, all, STAGE, group((0, 0, 1920, 1080)));
        // The group of the windows has no size of its own.
        self.add(SHELL, WINDOWS, all, group((0, 0, 0, 0)));
        self.add(SHELL, bar, all, group((0, 0, 1920, 32)));
        self.add(
            SHELL,
            &format!("{bar}/clock"),
            bar,
            group((900, 0, 120, 32)),
        );
        let wallpaper = &format!("{WINDOWS}/wallpaper");
        self.add(SHELL, wallpaper, WINDOWS, group((0, 0, 1920, 1080)));
        self.draw(drawn);
    }

    /// The shell draws these windows now, the topmost last, and has one more
    /// that is minimized.
    pub fn draw(&mut self, drawn: &[Drawn]) {
        self.node(SHELL, WINDOWS).children.truncate(1);
        for (i, at) in drawn.iter().chain([&NOWHERE]).enumerate() {
            let mut node = Node::new(role::PANEL, "").at(at.0, at.1, at.2, at.3);
            if *at == NOWHERE {
                node = node.without(state::SHOWING);
            }
            self.add(SHELL, &format!("{WINDOWS}/{i}"), WINDOWS, node);
        }
    }

    /// The shell shows a message at `at`, over the windows. What holds it is
    /// as large as the screen, and lets the pointer through.
    pub fn message(&mut self, at: Drawn) {
        let group = |at: Drawn| Node::new(role::PANEL, "").at(at.0, at.1, at.2, at.3);
        let (all, tray) = (&format!("{STAGE}/all"), &format!("{STAGE}/tray"));
        let holds = group((0, 32, 1920, 1048)).without(state::SENSITIVE);
        self.add(SHELL, tray, all, holds);
        self.add(SHELL, &format!("{tray}/message"), tray, group(at));
    }

    pub fn node(&mut self, bus: &str, path: &str) -> &mut Node {
        self.nodes
            .get_mut(&(bus.to_string(), path.to_string()))
            .unwrap_or_else(|| panic!("no node {bus} {path}"))
    }

    fn change(&mut self, k: &Key, change: Change) {
        if self.deaf.contains(k) {
            return;
        }
        if !self.gecko.contains(&k.0) {
            self.nodes.get_mut(k).unwrap().change(change);
        } else if self.changing.is_some() {
            self.lost.push(change);
        } else {
            self.changing = Some((k.clone(), Instant::now() + AFTER_THAT, change));
        }
    }

    /// What was to be done a moment later is done.
    fn catch_up(&mut self) {
        let due = |c: &mut (Key, Instant, Change)| c.1 <= Instant::now();
        if let Some((k, _, change)) = self.changing.take_if(due) {
            let typed = match &change {
                Change::Insert(at, new) => Some(at + new.chars().count() as i32),
                _ => None,
            };
            let node = self.nodes.get_mut(&k).unwrap();
            node.change(change);
            // As after typing.
            node.caret = typed.unwrap_or(node.caret);
        }
    }

    /// Whether the app on `bus` has to be asked for positions in its
    /// windows. The others take their window for the screen on Wayland.
    fn in_windows(&self, bus: &str) -> bool {
        let its = |apps: &[String]| apps.iter().any(|b| b == bus);
        its(&self.gtk4) || self.wayland && its(&self.qt)
    }

    /// Whether `k` is a page, or something in one.
    fn in_page(&self, k: &Key) -> bool {
        let mut up = std::iter::successors(Some(k), |k| self.nodes[*k].parent.as_ref());
        up.any(|k| self.nodes[k].role == role::DOCUMENT_WEB)
    }

    /// Whether `k` is in a page of Firefox that has yet to say where it is.
    fn is_unheard(&self, k: &Key) -> bool {
        self.unheard > 0 && self.gecko.contains(&k.0) && self.in_page(k)
    }

    /// An answer is given. Has the app heard from its page before that?
    fn hear(&mut self) {
        if !self.looks {
            return;
        }
        if self.hears > 0 {
            self.hears -= 1;
            return;
        }
        self.looks = false;
        for (what, place) in std::mem::take(&mut self.moves) {
            self.nodes.get_mut(&what).unwrap().extents = place;
        }
    }

    /// What Chromium says is at a point in `from`. In a page it answers with
    /// what it found the last time, if that is there too, and looks then.
    fn chromium_at(&mut self, from: &Key, x: i32, y: i32) -> Option<Key> {
        let is_page = |k: &Key| self.nodes[k].role == role::DOCUMENT_WEB;
        let there = |k: &Key, in_page: bool| {
            let pixels = if in_page { 1.0 } else { self.pixels };
            let at = |v: i32| f64::from(v) / pixels;
            let (left, top, w, h) = self.nodes[k].extents;
            let within =
                |v: f64, from: i32, size: i32| v >= f64::from(from) && v < f64::from(from + size);
            self.nodes[k].states.contains(&state::SHOWING)
                && within(at(x), left, w)
                && within(at(y), top, h)
        };
        let mut up = std::iter::successors(Some(from), |k| self.nodes[*k].parent.as_ref());
        let mut in_page = up.any(is_page);
        let mut now = from.clone();
        while let Some(next) = self.nodes[&now]
            .children
            .iter()
            .rev()
            .find(|k| there(k, in_page || is_page(k)))
        {
            in_page |= is_page(next);
            now = next.clone();
        }
        if in_page {
            let last = self.found.clone().filter(|k| there(k, true));
            match self.slow {
                0 => self.found = Some(now.clone()),
                _ => self.slow -= 1,
            }
            now = last.unwrap_or(now);
        }
        (now != *from).then_some(now)
    }

    pub fn shared(self) -> Shared {
        Arc::new(Mutex::new(self))
    }
}

fn key(h: &Header<'_>) -> Key {
    (
        h.destination().map(|d| d.to_string()).unwrap_or_default(),
        h.path().map(|p| p.to_string()).unwrap_or_default(),
    )
}

fn wire(k: &Key) -> (String, OwnedObjectPath) {
    (
        k.0.clone(),
        OwnedObjectPath::try_from(k.1.as_str()).unwrap(),
    )
}

/// Run `f` on the object a call is for, which must implement `iface`.
fn on<T>(
    s: &Shared,
    k: Key,
    iface: &str,
    f: impl FnOnce(&mut Desktop, &Key) -> fdo::Result<T>,
) -> fdo::Result<T> {
    let mut d = s.lock().unwrap();
    d.catch_up();
    let node = d
        .nodes
        .get(&k)
        .ok_or_else(|| fdo::Error::UnknownObject(format!("{} {}", k.0, k.1)))?;
    if node.broken {
        d.silent.push(k.clone());
        return Err(no_reply(&k));
    }
    if !node.interfaces.contains(&iface) {
        return Err(fdo::Error::UnknownInterface(iface.into()));
    }
    f(&mut d, &k)
}

fn no_reply(k: &Key) -> fdo::Error {
    fdo::Error::NoReply(format!("{} {} does not answer", k.0, k.1))
}

fn prop_key(h: Option<Header<'_>>) -> Key {
    h.as_ref().map(key).unwrap_or_default()
}

pub struct Accessible(pub Shared);

#[zbus::interface(name = "org.a11y.atspi.Accessible")]
impl Accessible {
    fn get_role(&self, #[zbus(header)] h: Header<'_>) -> fdo::Result<u32> {
        on(&self.0, key(&h), ACCESSIBLE, |d, k| Ok(d.nodes[k].role))
    }

    fn get_state(&self, #[zbus(header)] h: Header<'_>) -> fdo::Result<Vec<u32>> {
        on(&self.0, key(&h), ACCESSIBLE, |d, k| {
            let mut states = d.nodes[k].states.clone();
            if d.takes_back > 0 && states.contains(&state::ACTIVE) {
                d.takes_back -= 1;
                states.retain(|s| *s != state::ACTIVE);
            }
            Ok(States::of(&states).to_words().to_vec())
        })
    }

    fn get_interfaces(&self, #[zbus(header)] h: Header<'_>) -> fdo::Result<Vec<String>> {
        on(&self.0, key(&h), ACCESSIBLE, |d, k| {
            Ok(d.nodes[k]
                .interfaces
                .iter()
                .map(|i| i.to_string())
                .collect())
        })
    }

    fn get_children(
        &self,
        #[zbus(header)] h: Header<'_>,
    ) -> fdo::Result<Vec<(String, OwnedObjectPath)>> {
        on(&self.0, key(&h), ACCESSIBLE, |d, k| {
            if d.nodes[k].broken_children {
                return Err(no_reply(k));
            }
            if k.1 == WINDOWS
                && let Some(next) = d.next_drawn.pop_front()
            {
                d.draw(&next);
            }
            if d.shut.contains(&k.0) && k.1 == ROOT_PATH {
                return Ok(Vec::new());
            }
            if d.asleep.contains(&k.0) && k.1 != ROOT_PATH {
                let nothing = OwnedObjectPath::try_from(NULL_PATH).unwrap();
                return Ok(vec![(k.0.clone(), nothing)]);
            }
            if d.late > 0 && d.nodes[k].role == role::DOCUMENT_WEB {
                d.late -= 1;
                return Ok(Vec::new());
            }
            if d.coming.contains(&k.0) && d.nodes[k].role == role::DOCUMENT_WEB {
                return Ok(Vec::new());
            }
            Ok(d.nodes[k].children.iter().map(wire).collect())
        })
    }

    #[zbus(property)]
    fn child_count(&self, #[zbus(header)] h: Option<Header<'_>>) -> fdo::Result<i32> {
        on(&self.0, prop_key(h), ACCESSIBLE, |d, k| {
            Ok(d.nodes[k].children.len() as i32)
        })
    }

    fn get_attributes(
        &self,
        #[zbus(header)] h: Header<'_>,
    ) -> fdo::Result<HashMap<String, String>> {
        on(&self.0, key(&h), ACCESSIBLE, |d, k| {
            d.asleep.retain(|b| *b != k.0);
            d.shut.retain(|b| *b != k.0);
            d.asked.push(k.0.clone());
            let mut told = HashMap::from([("explicit-name".into(), "true".into())]);
            for name in ["tag", "valuetext"] {
                let its = d.nodes[k].attributes.get_key_value(name);
                told.extend(its.map(|(k, v)| (k.clone(), v.clone())));
            }
            Ok(told)
        })
    }

    fn get_relation_set(&self, #[zbus(header)] h: Header<'_>) -> fdo::Result<Vec<Relation>> {
        on(&self.0, key(&h), ACCESSIBLE, |d, k| {
            Ok(d.nodes[k]
                .labelled_by
                .iter()
                .map(|l| (super::RELATION_LABELLED_BY, vec![wire(l)]))
                .collect())
        })
    }

    #[zbus(property)]
    fn name(&self, #[zbus(header)] h: Option<Header<'_>>) -> fdo::Result<String> {
        on(&self.0, prop_key(h), ACCESSIBLE, |d, k| {
            let to_come = d.late > 0 || d.coming.contains(&k.0);
            let is_page = d.nodes[k].role == role::DOCUMENT_WEB;
            if is_page && (to_come || d.is_unheard(k)) {
                return Ok(String::new());
            }
            Ok(d.nodes[k].name.clone())
        })
    }

    #[zbus(property)]
    fn parent(
        &self,
        #[zbus(header)] h: Option<Header<'_>>,
    ) -> fdo::Result<(String, OwnedObjectPath)> {
        on(&self.0, prop_key(h), ACCESSIBLE, |d, k| {
            Ok(match &d.nodes[k].parent {
                Some(p) => wire(p),
                None => (String::new(), OwnedObjectPath::try_from(NULL_PATH).unwrap()),
            })
        })
    }
}

pub struct Application(pub Shared);

#[zbus::interface(name = "org.a11y.atspi.Application")]
impl Application {
    #[zbus(property)]
    fn toolkit_name(&self, #[zbus(header)] h: Option<Header<'_>>) -> fdo::Result<String> {
        on(&self.0, prop_key(h), APPLICATION, |d, k| {
            if d.starting.contains(&k.0) {
                // What GLib answers for an object that is not there yet.
                return Err(fdo::Error::UnknownMethod("no such object".into()));
            }
            let its = |all: &[String]| all.contains(&k.0);
            let name = match (its(&d.chromium), its(&d.gecko)) {
                (true, _) => "Chromium",
                (_, true) => "Gecko",
                _ if its(&d.qt) => "Qt",
                _ => "GTK",
            };
            Ok(name.into())
        })
    }

    #[zbus(property)]
    fn version(&self, #[zbus(header)] h: Option<Header<'_>>) -> fdo::Result<String> {
        on(&self.0, prop_key(h), APPLICATION, |d, k| {
            let four = d.gtk4.contains(&k.0);
            Ok(if four { "4.14.5" } else { "3.24.41" }.into())
        })
    }
}

pub struct Component(pub Shared);

#[zbus::interface(name = "org.a11y.atspi.Component")]
impl Component {
    fn get_extents(
        &self,
        coord_type: u32,
        #[zbus(header)] h: Header<'_>,
    ) -> fdo::Result<((i32, i32, i32, i32),)> {
        on(&self.0, key(&h), COMPONENT, |d, k| {
            d.hear();
            if let Some((_, times)) = d.restless.as_mut().filter(|(r, _)| r == k) {
                *times += 1;
                d.nodes.get_mut(k).unwrap().extents.1 += 3;
            }
            if d.is_unheard(k) {
                d.unheard -= u32::from(d.nodes[k].role == role::DOCUMENT_WEB);
                return Ok(((-1, -1, -1, -1),));
            }
            let (x, y, w, h) = d.nodes[k].extents;
            let (left, top) = d.nodes[k].corner;
            match (d.in_windows(&k.0), coord_type) {
                (true, COORD_WINDOW) | (false, COORD_SCREEN) => Ok(((x, y, w, h),)),
                (true, COORD_SCREEN) => Ok(((0, 0, w, h),)),
                (false, COORD_WINDOW) if d.wayland => Ok(((x - left, y - top, w, h),)),
                (_, other) => panic!("{} asked for coordinates of type {other}", k.0),
            }
        })
    }

    fn get_layer(&self, #[zbus(header)] h: Header<'_>) -> fdo::Result<u32> {
        on(&self.0, key(&h), COMPONENT, |d, k| Ok(d.nodes[k].layer))
    }

    fn get_accessible_at_point(
        &self,
        x: i32,
        y: i32,
        coord_type: u32,
        #[zbus(header)] h: Header<'_>,
    ) -> fdo::Result<((String, OwnedObjectPath),)> {
        on(&self.0, key(&h), COMPONENT, |d, k| {
            let in_window = coord_type == COORD_WINDOW;
            assert_eq!(in_window, d.in_windows(&k.0), "a point for {}", k.0);
            let nothing = || (k.0.clone(), OwnedObjectPath::try_from(NULL_PATH).unwrap());
            if d.chromium.contains(&k.0) {
                let hit = d.chromium_at(k, x, y);
                if d.in_page(k) || hit.as_ref().is_some_and(|k| d.in_page(k)) {
                    d.coming.retain(|b| *b != k.0);
                    d.looks = !d.moves.is_empty();
                    d.hear();
                }
                return Ok((hit.as_ref().map_or_else(nothing, wire),));
            }
            let inside = |n: &Node| {
                let (nx, ny, w, h) = n.extents;
                x >= nx && y >= ny && x < nx + w && y < ny + h
            };
            let hit = d.nodes[k]
                .children
                .iter()
                .find(|c| d.nodes.get(*c).is_some_and(inside))
                .map_or_else(nothing, wire);
            Ok((hit,))
        })
    }

    fn scroll_to(&self, kind: u32, #[zbus(header)] h: Header<'_>) -> fdo::Result<bool> {
        on(&self.0, key(&h), COMPONENT, |d, k| {
            d.scrolls(k, format!("ScrollTo {} {kind}", k.1))
        })
    }

    fn scroll_to_point(
        &self,
        coord_type: u32,
        x: i32,
        y: i32,
        #[zbus(header)] h: Header<'_>,
    ) -> fdo::Result<bool> {
        on(&self.0, key(&h), COMPONENT, |d, k| {
            let in_window = coord_type == COORD_WINDOW;
            assert_eq!(in_window, d.in_windows(&k.0), "a point for {}", k.0);
            d.scrolls(k, format!("ScrollToPoint {} {x} {y}", k.1))
        })
    }

    fn grab_focus(&self, #[zbus(header)] h: Header<'_>) -> fdo::Result<bool> {
        on(&self.0, key(&h), COMPONENT, |d, k| {
            if d.no_focus {
                return Ok(false);
            }
            for n in d.nodes.values_mut() {
                n.states.retain(|s| *s != state::FOCUSED);
            }
            d.nodes.get_mut(k).unwrap().states.push(state::FOCUSED);
            d.log.push(format!("GrabFocus {}", k.1));
            Ok(true)
        })
    }
}

pub struct Collection(pub Shared);

#[zbus::interface(name = "org.a11y.atspi.Collection")]
impl Collection {
    /// Each object that has all of the states in the rule, before what is in it.
    fn get_matches(
        &self,
        rule: Rule,
        sort: u32,
        count: i32,
        traverse: bool,
        #[zbus(header)] h: Header<'_>,
    ) -> fdo::Result<Vec<(String, OwnedObjectPath)>> {
        on(&self.0, key(&h), COLLECTION, |d, k| {
            let (states, kind, ..) = rule;
            assert_eq!((kind, sort, traverse), (1, 1, true));
            let states = states.iter().map(|w| *w as u32).collect::<Vec<u32>>();
            let asked = States::from_words(&states);
            let asked: Vec<u32> = (0..64).filter(|s| asked.has(*s)).collect();
            let (mut found, mut to_do) = (Vec::new(), vec![k.clone()]);
            while let Some(k) = to_do.pop() {
                let node = &d.nodes[&k];
                if asked.iter().all(|s| node.states.contains(s)) {
                    found.push(wire(&k));
                }
                to_do.extend(node.children.iter().rev().cloned());
            }
            found.truncate(usize::try_from(count).unwrap());
            Ok(found)
        })
    }
}

pub struct Action(pub Shared);

#[zbus::interface(name = "org.a11y.atspi.Action")]
impl Action {
    fn get_actions(
        &self,
        #[zbus(header)] h: Header<'_>,
    ) -> fdo::Result<Vec<(String, String, String)>> {
        on(&self.0, key(&h), ACTION, |d, k| {
            // Chromium only names them one by one.
            let name = |a: &&str| match d.chromium.contains(&k.0) {
                true => String::new(),
                false => a.to_string(),
            };
            let actions = d.nodes[k].actions.iter().filter(|a| **a != UNLISTED);
            Ok(actions
                .map(|a| (name(a), String::new(), String::new()))
                .collect())
        })
    }

    fn do_action(&self, index: i32, #[zbus(header)] h: Header<'_>) -> fdo::Result<bool> {
        on(&self.0, key(&h), ACTION, |d, k| {
            let node = d.nodes.get_mut(k).unwrap();
            let Some(name) = usize::try_from(index)
                .ok()
                .and_then(|i| node.actions.get(i))
            else {
                return Ok(false);
            };
            let name = name.to_string();
            if name == "toggle" {
                if node.states.contains(&state::CHECKED) {
                    node.states.retain(|s| *s != state::CHECKED);
                } else {
                    node.states.push(state::CHECKED);
                }
            }
            // A list of a page in Chromium.
            if name == "open" && node.role == role::COMBO_BOX {
                match node.states.iter().position(|s| *s == state::EXPANDED) {
                    Some(i) => _ = node.states.remove(i),
                    None => node.states.push(state::EXPANDED),
                }
            }
            d.log.push(format!("DoAction {} {name}", k.1));
            Ok(true)
        })
    }

    #[zbus(property)]
    fn n_actions(&self, #[zbus(header)] h: Option<Header<'_>>) -> fdo::Result<i32> {
        on(&self.0, prop_key(h), ACTION, |d, k| {
            Ok(d.nodes[k].actions.len() as i32)
        })
    }
}

pub struct Text(pub Shared);

#[zbus::interface(name = "org.a11y.atspi.Text")]
impl Text {
    fn get_text(
        &self,
        start_offset: i32,
        end_offset: i32,
        #[zbus(header)] h: Header<'_>,
    ) -> fdo::Result<String> {
        on(&self.0, key(&h), TEXT, |d, k| {
            d.texts_read.push(k.clone());
            let chars: Vec<char> = d.nodes[k].text.chars().collect();
            if d.gecko.contains(&k.0) && end_offset > chars.len() as i32 {
                return Ok(String::new());
            }
            let end = if end_offset < 0 {
                chars.len()
            } else {
                (end_offset as usize).min(chars.len())
            };
            let start = (start_offset.max(0) as usize).min(end);
            Ok(chars[start..end].iter().collect())
        })
    }

    /// The whole text, whatever `granularity`: these fields have one line.
    fn get_string_at_offset(
        &self,
        _offset: i32,
        _granularity: u32,
        #[zbus(header)] h: Header<'_>,
    ) -> fdo::Result<(String, i32, i32)> {
        on(&self.0, key(&h), TEXT, |d, k| {
            let n = &d.nodes[k];
            let len = n.text.chars().count();
            let drawn = match n.draws {
                Some(c) => c.to_string().repeat(len),
                None => n.text.clone(),
            };
            Ok((drawn, 0, len as i32))
        })
    }

    /// GTK 4 answers with an error if nothing is selected.
    fn get_selection(&self, num: i32, #[zbus(header)] h: Header<'_>) -> fdo::Result<(i32, i32)> {
        on(&self.0, key(&h), TEXT, |d, k| {
            let part = d.nodes[k].selected.filter(|_| num == 0);
            part.ok_or_else(|| fdo::Error::InvalidArgs(format!("Not a valid selection: {num}")))
        })
    }

    fn set_caret_offset(&self, offset: i32, #[zbus(header)] h: Header<'_>) -> fdo::Result<bool> {
        on(&self.0, key(&h), TEXT, |d, k| {
            d.change(k, Change::Caret(offset));
            d.log.push(format!("SetCaretOffset {} {offset}", k.1));
            Ok(true)
        })
    }

    #[zbus(property)]
    fn caret_offset(&self, #[zbus(header)] h: Option<Header<'_>>) -> fdo::Result<i32> {
        on(&self.0, prop_key(h), TEXT, |d, k| Ok(d.nodes[k].caret))
    }

    #[zbus(property)]
    fn character_count(&self, #[zbus(header)] h: Option<Header<'_>>) -> fdo::Result<i32> {
        on(&self.0, prop_key(h), TEXT, |d, k| {
            Ok(d.nodes[k].text.chars().count() as i32)
        })
    }
}

pub struct EditableText(pub Shared);

#[zbus::interface(name = "org.a11y.atspi.EditableText")]
impl EditableText {
    fn set_text_contents(
        &self,
        new_contents: String,
        #[zbus(header)] h: Header<'_>,
    ) -> fdo::Result<bool> {
        on(&self.0, key(&h), EDITABLE_TEXT, |d, k| {
            d.change(k, Change::Contents(new_contents.clone()));
            d.log
                .push(format!("SetTextContents {} {new_contents}", k.1));
            Ok(true)
        })
    }

    fn insert_text(
        &self,
        position: i32,
        text: String,
        length: i32,
        #[zbus(header)] h: Header<'_>,
    ) -> fdo::Result<bool> {
        on(&self.0, key(&h), EDITABLE_TEXT, |d, k| {
            // GTK's reading: `length` bytes of `text`.
            let take = &text[..(length.max(0) as usize).min(text.len())];
            d.change(k, Change::Insert(position, take.into()));
            d.log.push(format!("InsertText {} {position} {take}", k.1));
            Ok(true)
        })
    }

    fn delete_text(
        &self,
        start: i32,
        end: i32,
        #[zbus(header)] h: Header<'_>,
    ) -> fdo::Result<bool> {
        on(&self.0, key(&h), EDITABLE_TEXT, |d, k| {
            d.change(k, Change::Delete(start, end));
            d.log.push(format!("DeleteText {} {start} {end}", k.1));
            Ok(true)
        })
    }
}

pub struct Value(pub Shared);

#[zbus::interface(name = "org.a11y.atspi.Value")]
impl Value {
    // Not announced: zbus would read the new value back without a
    // header, and the fake finds objects by the header's destination.
    #[zbus(property(emits_changed_signal = "false"))]
    fn current_value(&self, #[zbus(header)] h: Option<Header<'_>>) -> fdo::Result<f64> {
        on(&self.0, prop_key(h), VALUE, |d, k| Ok(d.nodes[k].value))
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn minimum_value(&self, #[zbus(header)] h: Option<Header<'_>>) -> fdo::Result<f64> {
        on(&self.0, prop_key(h), VALUE, |d, k| Ok(d.nodes[k].range.0))
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn maximum_value(&self, #[zbus(header)] h: Option<Header<'_>>) -> fdo::Result<f64> {
        on(&self.0, prop_key(h), VALUE, |d, k| Ok(d.nodes[k].range.1))
    }

    #[zbus(property)]
    fn set_current_value(
        &self,
        value: f64,
        #[zbus(header)] h: Option<Header<'_>>,
    ) -> zbus::Result<()> {
        on(&self.0, prop_key(h), VALUE, |d, k| {
            // Browsers take the call too.
            let its = |apps: &[String]| apps.contains(&k.0);
            if !its(&d.chromium) && !its(&d.gecko) {
                d.nodes.get_mut(k).unwrap().value = value;
            }
            d.log.push(format!("CurrentValue {} {value}", k.1));
            Ok(())
        })
        .map_err(zbus::Error::from)
    }
}

pub struct Selection(pub Shared);

#[zbus::interface(name = "org.a11y.atspi.Selection")]
impl Selection {
    fn get_selected_child(
        &self,
        index: i32,
        #[zbus(header)] h: Header<'_>,
    ) -> fdo::Result<((String, OwnedObjectPath),)> {
        on(&self.0, key(&h), SELECTION, |d, k| {
            let all = d.nodes[k].children.iter();
            let mut chosen = all.filter(|c| d.nodes[*c].states.contains(&state::SELECTED));
            let nothing = || (k.0.clone(), OwnedObjectPath::try_from(NULL_PATH).unwrap());
            let one = usize::try_from(index).ok().and_then(|i| chosen.nth(i));
            Ok((one.map_or_else(nothing, wire),))
        })
    }
}

pub struct Document(pub Shared);

#[zbus::interface(name = "org.a11y.atspi.Document")]
impl Document {
    fn get_attribute_value(
        &self,
        attributename: String,
        #[zbus(header)] h: Header<'_>,
    ) -> fdo::Result<String> {
        on(&self.0, key(&h), DOCUMENT, |d, k| {
            Ok(d.nodes[k]
                .attributes
                .get(&attributename)
                .cloned()
                .unwrap_or_default())
        })
    }
}

pub struct Registry(pub Shared);

#[zbus::interface(name = "org.a11y.atspi.Registry")]
impl Registry {
    fn register_event(&self, event: String, _properties: Vec<String>, _app_bus_name: String) {
        let mut d = self.0.lock().unwrap();
        d.registered.push(event);
        d.registrations.send_modify(|n| *n += 1);
    }
}

/// The bus daemon's `GetConnectionUnixProcessID`.
pub struct Daemon(pub Shared);

#[zbus::interface(name = "org.freedesktop.DBus")]
impl Daemon {
    #[zbus(name = "GetConnectionUnixProcessID")]
    fn get_connection_unix_process_id(&self, bus_name: String) -> fdo::Result<u32> {
        self.0
            .lock()
            .unwrap()
            .pids
            .get(&bus_name)
            .copied()
            .ok_or(fdo::Error::NameHasNoOwner(bus_name))
    }
}

/// Serve `desktop` on a server builder.
pub fn serve<'a>(
    builder: zbus::connection::Builder<'a>,
    desktop: &Shared,
) -> zbus::connection::Builder<'a> {
    let at = "/org/a11y/atspi";
    builder
        .serve_at("/org/freedesktop/DBus", Daemon(desktop.clone()))
        .serve_at(super::REGISTRY_PATH, Registry(desktop.clone()))
        .serve_at_fallback(at, Accessible(desktop.clone()))
        .serve_at_fallback(at, Application(desktop.clone()))
        .serve_at_fallback(at, Component(desktop.clone()))
        .serve_at_fallback(at, Collection(desktop.clone()))
        .serve_at_fallback(at, Action(desktop.clone()))
        .serve_at_fallback(at, Text(desktop.clone()))
        .serve_at_fallback(at, EditableText(desktop.clone()))
        .serve_at_fallback(at, Value(desktop.clone()))
        .serve_at_fallback(at, Selection(desktop.clone()))
        .serve_at_fallback(at, Document(desktop.clone()))
}

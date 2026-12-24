//! A fake desktop on the accessibility bus, for tests: the registry and
//! its apps, served by one peer with the AT-SPI interfaces' own
//! signatures. Objects are found by (destination bus name, path), as on a
//! real bus where each app is its own connection.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use zbus::message::Header;
use zbus::{OwnedObjectPath, fdo};

use super::roles::{States, role, state};
use super::{
    ACCESSIBLE, ACTION, APPLICATION, COMPONENT, COORD_SCREEN, COORD_WINDOW, DOCUMENT,
    EDITABLE_TEXT, NULL_PATH, REGISTRY, ROOT_PATH, TEXT, VALUE,
};

/// An AT-SPI relation: its type and the objects it points to.
type Relation = (u32, Vec<(String, OwnedObjectPath)>);

pub type Key = (String, String);

#[derive(Clone, Debug, Default)]
pub struct Node {
    pub role: u32,
    pub name: String,
    pub states: Vec<u32>,
    /// On the screen; in the window for a GTK 4 app.
    pub extents: (i32, i32, i32, i32),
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

/// The desktop, and a log of what was asked of it.
#[derive(Debug)]
pub struct Desktop {
    pub nodes: HashMap<Key, Node>,
    pub pids: HashMap<String, u32>,
    /// The apps (bus names) made with GTK 4.
    pub gtk4: Vec<String>,
    /// Those too early in their start to say so.
    pub starting: Vec<String>,
    /// Calls that change something, in order.
    pub log: Vec<String>,
    /// Objects whose text was read.
    pub texts_read: Vec<Key>,
    pub registered: Vec<String>,
    /// Bumped at each registration, for tests to wait on.
    pub registrations: tokio::sync::watch::Sender<usize>,
}

pub type Shared = Arc<Mutex<Desktop>>;

impl Desktop {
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
            starting: Vec::new(),
            log: Vec::new(),
            texts_read: Vec::new(),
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

    pub fn node(&mut self, bus: &str, path: &str) -> &mut Node {
        self.nodes
            .get_mut(&(bus.to_string(), path.to_string()))
            .unwrap_or_else(|| panic!("no node {bus} {path}"))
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
    let node = d
        .nodes
        .get(&k)
        .ok_or_else(|| fdo::Error::UnknownObject(format!("{} {}", k.0, k.1)))?;
    if node.broken {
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
            Ok(States::of(&d.nodes[k].states).to_words().to_vec())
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
            Ok(d.nodes[k].children.iter().map(wire).collect())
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
            Ok("GTK".into())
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
            let (x, y, w, h) = d.nodes[k].extents;
            match (d.gtk4.contains(&k.0), coord_type) {
                (true, COORD_WINDOW) | (false, COORD_SCREEN) => Ok(((x, y, w, h),)),
                (true, COORD_SCREEN) => Ok(((0, 0, w, h),)),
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
        _coord_type: u32,
        #[zbus(header)] h: Header<'_>,
    ) -> fdo::Result<((String, OwnedObjectPath),)> {
        on(&self.0, key(&h), COMPONENT, |d, k| {
            let inside = |n: &Node| {
                let (nx, ny, w, h) = n.extents;
                x >= nx && y >= ny && x < nx + w && y < ny + h
            };
            let hit = d.nodes[k]
                .children
                .iter()
                .find(|c| d.nodes.get(*c).is_some_and(inside))
                .map(wire)
                .unwrap_or((k.0.clone(), OwnedObjectPath::try_from(NULL_PATH).unwrap()));
            Ok((hit,))
        })
    }

    fn grab_focus(&self, #[zbus(header)] h: Header<'_>) -> fdo::Result<bool> {
        on(&self.0, key(&h), COMPONENT, |d, k| {
            for n in d.nodes.values_mut() {
                n.states.retain(|s| *s != state::FOCUSED);
            }
            d.nodes.get_mut(k).unwrap().states.push(state::FOCUSED);
            d.log.push(format!("GrabFocus {}", k.1));
            Ok(true)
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
            Ok(d.nodes[k]
                .actions
                .iter()
                .map(|a| (a.to_string(), String::new(), String::new()))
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
            d.nodes.get_mut(k).unwrap().text = new_contents.clone();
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
            let node = d.nodes.get_mut(k).unwrap();
            let mut chars: Vec<char> = node.text.chars().collect();
            let at = (position.max(0) as usize).min(chars.len());
            chars.splice(at..at, take.chars());
            node.text = chars.into_iter().collect();
            d.log.push(format!("InsertText {} {position} {take}", k.1));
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
            d.nodes.get_mut(k).unwrap().value = value;
            d.log.push(format!("CurrentValue {} {value}", k.1));
            Ok(())
        })
        .map_err(zbus::Error::from)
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
        .serve_at_fallback(at, Action(desktop.clone()))
        .serve_at_fallback(at, Text(desktop.clone()))
        .serve_at_fallback(at, EditableText(desktop.clone()))
        .serve_at_fallback(at, Value(desktop.clone()))
        .serve_at_fallback(at, Document(desktop.clone()))
}

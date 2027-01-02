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
//! **GTK 4** gives positions in the window only. The window's own is added
//! to them ([`layout`]).
//!
//! **Chromium** (Chrome, and what is made with Electron) tells only which
//! windows it has, until somebody asks for an object's attributes. It takes
//! that for the sign of a screen reader, and tells of everything then. So
//! an app that is made with it is asked for them before it is looked at.
//!
//! **Wayland.** No app learns where its windows are, so all positions are
//! taken in the window there. GNOME's shell tells where the window in front
//! is ([`shell`]). What is in another window, or on another desktop, has no
//! known place ([`LiveElement::placed`] is off): it is pressed, filled in
//! and focused through accessibility as anywhere, and never clicked. A
//! screenshot is refused while a password field shows (see
//! [`LinuxAccessibility::secure_fields`]).

use std::collections::{HashMap, HashSet, VecDeque};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use deskmage_core::events::{AxNotification, EventRouter};
use deskmage_core::firewall::names_a_password;
use deskmage_core::geometry::{Point, Rect};
use deskmage_core::places::{self, Pages, Shown, Told};
use deskmage_core::platform::{
    ElementOp, Holder, LiveElement, ObserveScope, PlatformAccessibility, PlatformError,
    PlatformFuture, PlatformResult, SliderRange, StreamHandle, date_command,
};
use deskmage_core::runner::are_a_date;
use deskmage_core::snapshot::{
    AppContext, ElementSource, MAX_VALUE, NativeHandle, RawElement, RawSnapshot, Role, VALUE_END,
    is_shortened, shorten_value, shown_name,
};
use deskmage_core::under::is_layer;
use tokio::sync::OnceCell;
use tokio::task::JoinSet;
use zbus::{Connection, OwnedObjectPath, OwnedVariant, Variant};

use crate::dbus::{BusThread, CALL_TIMEOUT, call, next_message, property};
use crate::keys::{CHROMIUM_CLICK, FIREFOX_CLICK};
use crate::kwin::KwinWindows;
use crate::session::{DisplayKind, Session};
use crate::windows::{self, Place, Window, Windows, X11Windows, fits};
use layout::{Above, Seen};
use roles::{States, role, state};
use shell::Shell;

pub mod apps;
pub mod events;
pub mod layout;
mod open;
pub mod roles;
pub mod shell;
mod showing;
mod untold;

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
pub const SELECTION: &str = "org.a11y.atspi.Selection";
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
/// The most handles kept; older generations are dropped past it.
const MAX_HANDLES: usize = 50_000;
/// Most apps whose changes reach the router at once.
const MAX_WATCHED: usize = 8;
/// KDE's calculator presses the button of a digit for each key. That takes it
/// 100 ms, and a second press meanwhile makes the first one longer.
const KCALC_KEY_RESTS: Duration = Duration::from_millis(130);
/// How many menus of Qt apps are remembered: more than are ever open.
const MAX_MENUS: usize = 8;

/// How deep an element of a page is looked for the page.
const PAGE_DEPTH: usize = 256;

/// So many pages are asked for their address, for the one that is shown.
const MAX_PAGES: usize = 8;

/// So the paths begin of what WebKit has in a page. Its process for pages does
/// not say what it is made with.
const WEBKIT: &str = "/org/a11y/webkit/";

/// Of how many elements it is kept.
const MAX_KNOWN: usize = 256;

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
    /// It has a width and no height, or the other way round, as a banner of
    /// GTK 4 has that is folded away. The app says that it is showing.
    pub folded: bool,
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

    /// What it is called on the screen.
    fn label(&self) -> String {
        shown_name(&roles::role_of(self.role, self.states), self.name.clone())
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

/// How the objects of an app are read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reads {
    /// It is made with GTK 4.
    pub gtk4: bool,
    /// It is made with GTK 3.
    pub gtk3: bool,
    /// It is Chrome, or made with Electron.
    pub chromium: bool,
    /// It is Firefox, or Thunderbird.
    pub gecko: bool,
    /// Positions are taken in its windows, not on the screen.
    pub in_window: bool,
    /// It is GNOME's Files.
    pub files: bool,
}

impl Reads {
    /// GTK 3 and Chromium on Wayland, where they take their window for the
    /// screen. That is what they are asked for then: in the window, they
    /// would count what is in a popover or a menu from its own corner.
    fn window_is_its_screen(self) -> bool {
        (self.gtk3 || self.chromium) && self.in_window
    }

    /// What positions are asked in.
    fn coords(self) -> u32 {
        match self.in_window && !self.window_is_its_screen() {
            true => COORD_WINDOW,
            false => COORD_SCREEN,
        }
    }
}

async fn states(conn: &Connection, obj: &ObjRef) -> PlatformResult<States> {
    let words: Vec<u32> = call(conn, &obj.bus, &obj.path, ACCESSIBLE, "GetState", &()).await?;
    Ok(States::from_words(&words))
}

/// Where `obj` is, as its app has it.
async fn bounds(conn: &Connection, obj: &ObjRef, coords: u32) -> PlatformResult<Rect> {
    let (b, p) = (obj.bus.as_str(), obj.path.as_str());
    let (x, y, w, h): (i32, i32, i32, i32) =
        call(conn, b, p, COMPONENT, "GetExtents", &(coords,)).await?;
    Ok(Rect::new(x.into(), y.into(), w.into(), h.into()))
}

/// The same. `None`: nowhere, or it has no size.
async fn extents(conn: &Connection, obj: &ObjRef, coords: u32) -> PlatformResult<Option<Rect>> {
    let bounds = bounds(conn, obj, coords).await?;
    Ok(Some(bounds).filter(|r| !r.is_empty()))
}

/// Read one object: role, states, name, interfaces in parallel, then its
/// extents, value and (unnamed inputs) label.
pub async fn read_node(conn: &Connection, obj: &ObjRef, reads: Reads) -> PlatformResult<NodeInfo> {
    let gtk4 = reads.gtk4;
    let (b, p) = (obj.bus.as_str(), obj.path.as_str());
    let (role, states, name, interfaces) = tokio::join!(
        call::<_, u32>(conn, b, p, ACCESSIBLE, "GetRole", &()),
        states(conn, obj),
        property::<String>(conn, b, p, ACCESSIBLE, "Name"),
        call::<_, Vec<String>>(conn, b, p, ACCESSIBLE, "GetInterfaces", &()),
    );
    let mut info = NodeInfo {
        role: role?,
        states: states?,
        name: name.unwrap_or_default(),
        interfaces: interfaces.unwrap_or_default(),
        ..Default::default()
    };
    if info.states.has(state::DEFUNCT) {
        return Err(PlatformError::ElementGone);
    }
    if reads.files && matches!(info.role, role::TABLE_CELL | role::TABLE_ROW) {
        info.name = file_name(&info.name).to_string();
    }
    if gtk4 && info.role == role::MENU {
        // The open menu itself, not the title that opens one.
        info.role = role::POPUP_MENU;
    }
    let bounds = async {
        if !info.has(COMPONENT) {
            return None;
        }
        bounds(conn, obj, reads.coords()).await.ok()
    };
    let label = async {
        if !info.name.trim().is_empty() {
            return None;
        }
        let own = names_from_text(info.role) && info.has(TEXT);
        if own && !reads.gecko {
            let text = text_in(conn, b, p, 0, NAME_LENGTH).await?;
            let said = |t: &String| t.contains(|c: char| c != OBJECT && !c.is_whitespace());
            return Some(text.trim().to_string()).filter(said);
        }
        labelled_by(conn, obj).await
    };
    // Its texts are no objects of their own, whatever they stand in.
    let words = async {
        let read = info.secure() || text_valued(info.role) || !info.name.trim().is_empty();
        match reads.gecko && info.has(TEXT) && !read {
            true => words(conn, obj).await,
            false => None,
        }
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
    let (bounds, label, dots, value, words) = tokio::join!(bounds, label, dots, value, words);
    info.extents = bounds.filter(|r| !r.is_empty());
    info.folded = gtk4 && bounds.is_some_and(|r| r.is_empty() && r.w.max(r.h) > 0.0);
    info.value = value;
    if words.is_some() && roles::is_part_of_a_page(info.role) {
        info.role = role::STATIC;
    }
    if let Some(l) = words.or(label) {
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

/// The name in what GNOME's Files says of a file since version 49, to be
/// spoken: "Documents. Folder", "notes.txt. File. Starred". Its window shows
/// the name alone. (Only in English: the words are translated.)
fn file_name(said: &str) -> &str {
    let kind = |s: &'static str| said.strip_suffix(s).filter(|n| !n.is_empty());
    [". Folder", ". File", ". Folder. Starred", ". File. Starred"]
        .into_iter()
        .find_map(kind)
        .unwrap_or(said)
}

/// Of a text that is a name, this much is asked for, in characters; and of
/// what a page has in one paragraph.
const NAME_LENGTH: i32 = 200;
const WORDS_LENGTH: i32 = 2_000;

/// The text of an object from `from` to `to`, or to its end where that comes
/// first: asked for more than there is, Firefox answers with nothing.
async fn text_in(conn: &Connection, bus: &str, path: &str, from: i32, to: i32) -> Option<String> {
    ask_text(conn, bus, path, from, to).await.ok()
}

async fn ask_text(
    conn: &Connection,
    bus: &str,
    path: &str,
    from: i32,
    to: i32,
) -> PlatformResult<String> {
    let to = match property::<i32>(conn, bus, path, TEXT, "CharacterCount").await {
        Err(e) if is_late(&e) => return Err(e),
        all => all.map_or(to, |all| to.min(all)),
    };
    call(conn, bus, path, TEXT, "GetText", &(from, to)).await
}

/// Has the app not answered? The next question would take as long.
fn is_late(e: &PlatformError) -> bool {
    matches!(e, PlatformError::Timeout(_))
}

/// What stands in a browser's text for each object that is in it: a link, a
/// button, another paragraph.
const OBJECT: char = '\u{fffc}';

/// The words of a paragraph in Firefox, with those of its links. Nothing for
/// what only holds other things.
async fn words(conn: &Connection, obj: &ObjRef) -> Option<String> {
    let text = text_in(conn, &obj.bus, &obj.path, 0, WORDS_LENGTH).await?;
    if !text.contains(|c: char| c != OBJECT && !c.is_whitespace()) {
        return None;
    }
    let held = match text.contains(OBJECT) {
        true => children(conn, obj).await.unwrap_or_default(),
        false => Vec::new(),
    };
    let mut held = held.iter();
    let mut parts = text.split(OBJECT);
    let mut all = parts.next().unwrap_or_default().to_string();
    for part in parts {
        if let Some(o) = held.next() {
            all.push_str(&in_a_sentence(conn, o).await.unwrap_or_default());
        }
        all.push_str(part);
    }
    Some(all.trim().to_string())
}

/// What `obj` reads as in the text that it stands in: a link, say. The other
/// things there are read by themselves.
async fn in_a_sentence(conn: &Connection, obj: &ObjRef) -> Option<String> {
    let (b, p) = (obj.bus.as_str(), obj.path.as_str());
    let kind = call::<_, u32>(conn, b, p, ACCESSIBLE, "GetRole", &()).await;
    let words = match kind.ok()? {
        role::LINK => property::<String>(conn, b, p, ACCESSIBLE, "Name")
            .await
            .ok()?,
        kind if roles::runs_in_text(kind) => text_in(conn, b, p, 0, NAME_LENGTH).await?,
        _ => return None,
    };
    Some(words.replace(OBJECT, ""))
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

/// Is it a number that takes keys, and no text? The parts of a date in a page
/// are.
fn takes_keys_only(n: &NodeInfo) -> bool {
    n.role == role::SPIN_BUTTON && !n.states.has(state::EDITABLE)
}

/// Is it a box of the app `a` that takes a number, and no other text? In a page
/// it has the number from its text.
fn takes_a_number(n: &NodeInfo, a: &AppInfo) -> bool {
    let set = match a.browser() {
        true => !takes_keys_only(n),
        false => n.has(VALUE),
    };
    n.role == role::SPIN_BUTTON && set
}

/// Firefox calls a time what it calls any group. What is in it tells: such
/// numbers.
fn mark_times(nodes: &mut [Walked]) {
    let mut parts: HashMap<u32, Vec<usize>> = HashMap::new();
    for (i, n) in nodes.iter().enumerate() {
        if let Some(of) = n.parent.filter(|_| takes_keys_only(&n.info)) {
            parts.entry(of).or_default().push(i);
        }
    }
    for (of, parts) in parts {
        let names = parts.iter().map(|i| nodes[*i].info.name.as_str());
        if nodes[of as usize].info.role == role::PANEL && are_a_date(names) {
            nodes[of as usize].info.role = role::DATE_EDITOR;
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
    let mut text = match text_valued(info.role) && info.has(TEXT) {
        true => read_text(conn, b, p).await,
        false => None,
    };
    if in_parts(info)
        && let Some(t) = text.take_if(|t| t.contains(OBJECT))
    {
        let mut left = MOST_PARTS;
        let all = with_parts(conn, obj, t, &mut left, 0).await;
        text = Some(shorten_value(all));
    }
    let is_nothing = |t: &String| t.chars().all(|c| c == OBJECT || c.is_whitespace());
    if info.role == role::COMBO_BOX && text.as_ref().is_none_or(is_nothing) {
        // One to write in may be empty.
        let own = text.filter(|t| !t.contains(OBJECT));
        return chosen_in(conn, obj, info).await.or(own);
    }
    // The parts of a date in Chromium's pages have a number and an empty text.
    let is_part = takes_keys_only(info);
    if text.as_ref().is_some_and(|t| !(t.is_empty() && is_part)) {
        return text;
    }
    if info.has(VALUE) && !info.states.has(state::INDETERMINATE) {
        return property::<f64>(conn, b, p, VALUE, "CurrentValue")
            .await
            .ok()
            .map(number);
    }
    None
}

/// May what is written in it be in parts, as an editor's in Firefox is? There
/// each paragraph is an object of its own.
fn in_parts(n: &NodeInfo) -> bool {
    let is_a_box = matches!(
        n.role,
        role::SPIN_BUTTON | role::COMBO_BOX | role::AUTOCOMPLETE
    );
    n.states.has(state::EDITABLE) && !is_a_box
}

/// Is it? Firefox writes only in the paragraph with the cursor, which it may
/// take for all that is there, and an editor puts back what it did not do
/// itself.
async fn is_in_parts(conn: &Connection, obj: &ObjRef, info: &NodeInfo) -> bool {
    let (b, p) = (obj.bus.as_str(), obj.path.as_str());
    in_parts(info)
        && property::<i32>(conn, b, p, ACCESSIBLE, "ChildCount")
            .await
            .is_ok_and(|n| n > 0)
}

async fn attributes(conn: &Connection, obj: &ObjRef) -> PlatformResult<HashMap<String, String>> {
    call(conn, &obj.bus, &obj.path, ACCESSIBLE, "GetAttributes", &()).await
}

/// Is a field with these attributes a text box of the browser's own? Both
/// browsers tell of what element it is.
fn is_a_browsers_own(told: &HashMap<String, String>) -> bool {
    let tag = told.get("tag").map(|t| t.to_ascii_lowercase());
    matches!(tag.as_deref(), Some("textarea" | "input"))
}

/// So many of them are read, and so deep.
const MOST_PARTS: usize = 200;
const PARTS_DEPTH: usize = 6;

/// `text`, which `obj` says of itself with a sign for each thing that is in
/// it, with what these say: a link in its place, and a paragraph in lines of
/// its own. No more than `left` of them are read, and none once the app has
/// stopped answering. The rest is a gap.
fn with_parts<'a>(
    conn: &'a Connection,
    obj: &'a ObjRef,
    text: String,
    left: &'a mut usize,
    deep: usize,
) -> Pin<Box<dyn Future<Output = String> + Send + 'a>> {
    Box::pin(async move {
        if !text.contains(OBJECT) || deep == PARTS_DEPTH {
            return text.replace(OBJECT, "");
        }
        let mut parts = text.split(OBJECT);
        let mut all = parts.next().unwrap_or_default().to_string();
        let with_a_gap = |all: String| all + &" ".repeat(MAX_VALUE);
        let held = match children(conn, obj).await {
            Err(e) if is_late(&e) => {
                *left = 0;
                return with_a_gap(all);
            }
            held => held.unwrap_or_default(),
        };
        // In Firefox each of them has its sign. In Chromium the words beside
        // them are there, too, and have none.
        let has_words = held.len() > text.matches(OBJECT).count();
        let mut held = held.iter();
        // What comes after a paragraph is in a new line.
        let mut ended = false;
        for part in parts {
            let mut next = None;
            while next.is_none()
                && let Some(o) = held.next()
            {
                let asked = match *left {
                    0 => None,
                    _ => part_of_text(conn, o, has_words).await.ok(),
                };
                let Some(found) = asked else {
                    *left = 0;
                    return with_a_gap(all);
                };
                *left -= 1;
                next = found.map(|(kind, own)| (o, kind, own));
            }
            if let Some((o, kind, own)) = next {
                let own = with_parts(conn, o, own, left, deep + 1).await;
                let in_line =
                    matches!(kind, role::LINK | role::STATIC) || roles::runs_in_text(kind);
                if ended || !in_line && !all.is_empty() {
                    all.push('\n');
                }
                // A break at its end is there for the cursor.
                let end = if in_line {
                    None
                } else {
                    own.strip_suffix('\n')
                };
                all.push_str(end.unwrap_or(&own));
                ended = !in_line;
            }
            if !part.is_empty() {
                if std::mem::take(&mut ended) {
                    all.push('\n');
                }
                all.push_str(part);
            }
        }
        all
    })
}

/// The role and the text of `o`, for which there is a sign in the text around
/// it. `None`: there is none, as it is a few of the `words` there. An error, if
/// the app does not answer any more.
async fn part_of_text(
    conn: &Connection,
    o: &ObjRef,
    words: bool,
) -> PlatformResult<Option<(u32, String)>> {
    let (b, p) = (o.bus.as_str(), o.path.as_str());
    let (kind, text) = tokio::join!(
        call::<_, u32>(conn, b, p, ACCESSIBLE, "GetRole", &()),
        ask_text(conn, b, p, 0, MAX_VALUE as i32),
    );
    // Whatever else it says, it has a sign.
    let (kind, text) = match (kind, text) {
        (Err(e), _) | (_, Err(e)) if is_late(&e) => return Err(e),
        (kind, text) => (kind.unwrap_or_default(), text.unwrap_or_default()),
    };
    // (Bold words are static, too, and have the words in them.)
    if words && kind == role::STATIC {
        match property::<i32>(conn, b, p, ACCESSIBLE, "ChildCount").await {
            Err(e) if is_late(&e) => return Err(e),
            Ok(0) => return Ok(None),
            _ => {}
        }
    }
    Ok(Some((kind, text)))
}

/// The entry that is chosen in a list box. In the pages of Chromium the box
/// itself does not tell: what opens below it does, also while it is closed. In
/// Firefox that is there only while it is open, and the box tells by an
/// attribute. (Older ones are like Chromium.) `None`: it is what the box is
/// called by, as in Qt, where that may have what was chosen when it was last
/// open.
async fn chosen_in(conn: &Connection, of: &ObjRef, info: &NodeInfo) -> Option<String> {
    let is_one = |n: &String| !n.trim().is_empty() && *n != info.name;
    let tells = match info.has(SELECTION) {
        true => of.clone(),
        false => {
            let mut told = attributes(conn, of).await.ok()?;
            if !told.contains_key("tag") {
                return None;
            }
            if let Some(chosen) = told.remove("valuetext") {
                return Some(chosen).filter(is_one);
            }
            children(conn, of).await.ok()?.into_iter().next()?
        }
    };
    let (b, p) = (tells.bus.as_str(), tells.path.as_str());
    let first = call(conn, b, p, SELECTION, "GetSelectedChild", &(0i32,)).await;
    let entry = ObjRef::from_wire(first.ok()?);
    if entry.is_null() {
        return None;
    }
    let (b, p) = (entry.bus.as_str(), entry.path.as_str());
    let name = property::<String>(conn, b, p, ACCESSIBLE, "Name").await;
    name.ok().filter(is_one)
}

/// The names of all that can be chosen in the list box `of` of a web page, in
/// groups or not. `None`: it does not tell, or there are very many.
async fn entries_of(conn: &Connection, of: &ObjRef) -> Option<Vec<String>> {
    const MOST: usize = 300;
    if !attributes(conn, of).await.ok()?.contains_key("tag") {
        return None;
    }
    let list = children(conn, of).await.ok()?.into_iter().next()?;
    let mut left: VecDeque<ObjRef> = children(conn, &list).await.ok()?.into();
    let mut names = Vec::new();
    let mut asked = 0;
    while let Some(entry) = left.pop_front() {
        asked += 1;
        if asked > MOST {
            return None;
        }
        let within = children(conn, &entry).await.ok()?;
        let (b, p) = (entry.bus.as_str(), entry.path.as_str());
        let role: u32 = call(conn, b, p, ACCESSIBLE, "GetRole", &()).await.ok()?;
        // A group has entries in it, and an entry of Firefox its text.
        if !matches!(role, role::MENU_ITEM | role::LIST_ITEM) {
            for e in within.into_iter().rev() {
                left.push_front(e);
            }
            continue;
        }
        let name = property::<String>(conn, b, p, ACCESSIBLE, "Name").await;
        names.extend(name.ok().filter(|n| !n.trim().is_empty()));
    }
    Some(names)
}

/// The text of a field. Of a very long one only the beginning and the end are
/// asked for.
async fn read_text(conn: &Connection, bus: &str, path: &str) -> Option<String> {
    let start = text_in(conn, bus, path, 0, MAX_VALUE as i32 + 1).await?;
    if !is_shortened(&start) {
        return Some(start);
    }
    let n = property::<i32>(conn, bus, path, TEXT, "CharacterCount")
        .await
        .ok()?;
    let end = text_in(conn, bus, path, (n - VALUE_END as i32).max(0), n).await?;
    Some(shorten_value(start + &end))
}

/// A number as a person writes it (no `.0` on whole numbers). Chromium keeps
/// 0.6 in fewer bits, and tells of 0.6000000238418579.
fn number(v: f64) -> String {
    let short = v as f32;
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else if f64::from(short) == v {
        format!("{short}")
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
    let text = text_in(conn, bus, path, 0, NAME_LENGTH).await?;
    Some(text.trim().to_string()).filter(|t| !t.is_empty())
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
    ask_parent(conn, obj).await.ok().flatten()
}

async fn ask_parent(conn: &Connection, obj: &ObjRef) -> PlatformResult<Option<ObjRef>> {
    let v: OwnedVariant = call(
        conn,
        &obj.bus,
        &obj.path,
        PROPERTIES,
        "Get",
        &(ACCESSIBLE, "Parent"),
    )
    .await?;
    let up: Option<(String, OwnedObjectPath)> = v.try_into().ok();
    let up = up.map(|(bus, path)| ObjRef::new(bus, path.as_str()));
    Ok(up.filter(|up| !up.is_null()))
}

/// One object of a walk, with its parent's index in the walk.
#[derive(Clone, Debug)]
pub struct Walked {
    pub obj: ObjRef,
    pub info: NodeInfo,
    pub parent: Option<u32>,
    /// How much too far its app says it is. (`info` has that put right.)
    pub off: Point,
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
    reads: Reads,
) -> PlatformResult<Vec<Walked>> {
    let reach = Reach {
        visible_only,
        ..Reach::all(max_depth, max, reads)
    };
    walk_tree(conn, root, reach).await.map(|w| w.nodes)
}

/// `root`, and what under it is on the screen and at `at`, a point in the
/// same coordinates.
async fn walk_at(
    conn: &Connection,
    root: ObjRef,
    at: Point,
    max: usize,
    reads: Reads,
) -> PlatformResult<Vec<Walked>> {
    let reach = Reach {
        visible_only: true,
        at: Some(Rect::new(at.x, at.y, 1.0, 1.0)),
        ..Reach::all(64, max, reads)
    };
    walk_tree(conn, root, reach).await.map(|w| w.nodes)
}

/// How far a walk goes.
#[derive(Clone, Copy, Debug)]
struct Reach<'a> {
    max_depth: u32,
    max: usize,
    visible_only: bool,
    /// Only what is in view: without what is scrolled out of its window or
    /// scroll area, which GTK says is on the screen too. (A calendar has a
    /// year of it.) These are the app's open popups. GTK 4 gives positions
    /// in one as if it lay over the control that opened it, so it may seem
    /// to stick out of the window.
    in_view: Option<&'a [Rect]>,
    /// Only what is here.
    at: Option<Rect>,
    /// Ask the objects at `max_depth` for children too, to know whether
    /// any were left out.
    probe_beyond: bool,
    reads: Reads,
}

impl Reach<'_> {
    fn all(max_depth: u32, max: usize, reads: Reads) -> Self {
        Reach {
            max_depth,
            max,
            visible_only: false,
            in_view: None,
            at: None,
            probe_beyond: false,
            reads,
        }
    }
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

/// A web page of Chromium, and none that is in another one. Positions in it
/// can be in units of its own, and not in those of its window.
fn is_page(node: &NodeInfo, in_page: bool, reads: Reads) -> bool {
    node.role == role::DOCUMENT_WEB && reads.chromium && !in_page
}

/// The part of the window that what is inside `node` shows in, if `outer` is
/// the part for `node`, and `in_page` that is a page's. `None`: all of it, as
/// far as is known.
fn view_inside(
    node: &NodeInfo,
    outer: Option<Rect>,
    in_page: bool,
    popups: &[Rect],
    reads: Reads,
) -> Option<Rect> {
    let own = node.extents.filter(|r| !r.is_empty());
    match node.role {
        _ if is_page(node, in_page, reads) => own,
        role::SCROLL_PANE | role::VIEWPORT => match (outer, own) {
            (Some(a), Some(b)) => a.intersection(&b).or(Some(b)),
            (a, b) => a.or(b),
        },
        // It lists its popovers, and they can stick out of it.
        r if roles::is_window(r) && reads.gtk3 && reads.in_window => None,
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

/// An object that a walk goes to next.
#[derive(Clone, Debug)]
struct Next {
    obj: ObjRef,
    parent: Option<u32>,
    /// The part of the window that it shows in.
    view: Option<Rect>,
    /// It is in a web page.
    in_page: bool,
    /// It is in an open list of one. Chromium says of what reaches out of
    /// the page there that it is not on the screen.
    in_list: bool,
    /// Its page has told of all that shows in it.
    told: bool,
    /// As how manieth it is in what it is in.
    rank: usize,
    above: Above,
}

/// Each object is visited once: a tree that leads back into itself ends.
async fn walk_tree(conn: &Connection, root: ObjRef, reach: Reach<'_>) -> PlatformResult<Walk> {
    let mut walk = Walk::default();
    let mut seen: HashSet<ObjRef> = HashSet::from([root.clone()]);
    let mut level = vec![Next {
        obj: root,
        parent: None,
        view: reach.at,
        in_page: reach.at.is_some(),
        in_list: false,
        told: false,
        rank: 0,
        above: Above::default(),
    }];
    let mut depth = 0u32;
    // What shows in the pages that it came by, what it left out of these, and as
    // how manieth each of its objects is in another one.
    let (mut pages, mut shows) = (Vec::new(), HashSet::new());
    let (mut left_out, mut ranks) = (showing::LeftOut::new(), Vec::new());
    let mut rounds = 0;
    // How many it came by in what does not show.
    let mut looked = 0;
    'walk: while !level.is_empty() {
        let expand = depth < reach.max_depth;
        let mut next = Vec::new();
        for chunk in level.chunks(IN_FLIGHT) {
            if walk.nodes.len() >= reach.max {
                walk.miss(depth);
                break 'walk;
            }
            let mut set = JoinSet::new();
            for (i, node) in chunk.iter().cloned().enumerate() {
                let conn = conn.clone();
                let Reach {
                    max,
                    visible_only,
                    at,
                    probe_beyond,
                    reads,
                    ..
                } = reach;
                set.spawn(async move {
                    let Next {
                        obj,
                        parent,
                        view,
                        in_page,
                        in_list,
                        told,
                        rank,
                        above,
                    } = node;
                    let mut info = read_node(&conn, &obj, reads).await;
                    let above = match &mut info {
                        Ok(n) if reads.gtk4 => above.down_to(&mut n.extents),
                        _ => above,
                    };
                    let shown = |n: &NodeInfo| {
                        let in_view = n
                            .extents
                            .filter(|r| !r.is_empty())
                            .zip(view)
                            .is_none_or(|(r, v)| r.intersects(&v));
                        (n.states.on_screen() || in_list)
                            && !n.folded
                            && !is_hidden_cell(n)
                            && (in_view || is_page(n, in_page, reads))
                    };
                    let open = !visible_only || parent.is_none() || info.as_ref().is_ok_and(shown);
                    // Who wants to know whether anything was left out looks through
                    // what does not show, unless the page tells of all that does.
                    let through = probe_beyond && in_page && !told && !open;
                    let kids = async {
                        match info.is_ok() && (open || through) && (expand || probe_beyond) {
                            true => Some(children(&conn, &obj).await),
                            false => None,
                        }
                    };
                    let tells = (reads.chromium || reads.gecko)
                        && visible_only
                        && at.is_none()
                        && !in_page
                        && open
                        && info
                            .as_ref()
                            .is_ok_and(|n| n.role == role::DOCUMENT_WEB && n.extents.is_some());
                    let shows = async {
                        match tells {
                            true => showing::all(&conn, &obj, max).await,
                            false => None,
                        }
                    };
                    let (kids, shows) = tokio::join!(kids, shows);
                    let node = Next {
                        obj,
                        parent,
                        view,
                        in_page,
                        in_list,
                        told,
                        rank,
                        above,
                    };
                    (i, node, info, (open, through), kids, shows)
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
            for (_, node, info, (open, through), kids, shown) in got {
                let info = match info {
                    Ok(i) => i,
                    Err(e) if node.parent.is_none() => return Err(e),
                    Err(PlatformError::ElementGone) => continue,
                    Err(_) => {
                        walk.miss(depth);
                        continue;
                    }
                };
                if !open {
                    if let Some(parent) = node.parent.filter(|_| node.told) {
                        left_out.insert(node.obj, (parent, node.rank));
                        continue;
                    }
                    match kids.filter(|_| through) {
                        None | Some(Err(PlatformError::ElementGone)) => {}
                        Some(Err(_)) => walk.miss(depth + 1),
                        Some(Ok(kids)) if !kids.is_empty() && (!expand || looked >= reach.max) => {
                            walk.miss(depth + 1);
                        }
                        Some(Ok(kids)) => {
                            looked += kids.len();
                            let new = kids.into_iter().filter(|k| seen.insert(k.clone()));
                            next.extend(new.map(|obj| Next {
                                obj,
                                ..node.clone()
                            }));
                        }
                    }
                    continue;
                }
                if walk.nodes.len() >= reach.max {
                    walk.miss(depth);
                    break 'walk;
                }
                let idx = walk.nodes.len() as u32;
                ranks.push(node.rank);
                let inside = reach.in_view.and_then(|popups| {
                    view_inside(&info, node.view, node.in_page, popups, reach.reads)
                });
                let inside = reach.at.or(inside);
                let in_page = node.in_page || info.role == role::DOCUMENT_WEB;
                walk.nodes.push(Walked {
                    obj: node.obj,
                    info,
                    parent: node.parent,
                    off: node.above.off,
                });
                let in_list = node.in_list
                    || reach.reads.chromium && layout::is_a_list(&walk.nodes, idx as usize);
                let told = node.told || shown.is_some();
                if let Some(all) = shown {
                    shows.extend(all.iter().cloned());
                    pages.push(showing::Page {
                        view: inside,
                        shows: all,
                    });
                }
                // Who wants to know whether anything was left out reads it all.
                let only_what_shows = told && !in_list && !reach.probe_beyond;
                match kids {
                    None | Some(Err(PlatformError::ElementGone)) => {}
                    Some(Err(_)) => walk.miss(depth + 1),
                    Some(Ok(kids)) if !expand => {
                        if !kids.is_empty() {
                            walk.miss(depth + 1);
                        }
                    }
                    Some(Ok(kids)) => {
                        for (rank, obj) in kids.into_iter().enumerate() {
                            if only_what_shows && !shows.contains(&obj) {
                                left_out.entry(obj).or_insert((idx, rank));
                                continue;
                            }
                            if !seen.insert(obj.clone()) {
                                continue;
                            }
                            next.push(Next {
                                obj,
                                parent: Some(idx),
                                view: inside,
                                in_page,
                                in_list,
                                told,
                                rank,
                                above: node.above,
                            });
                        }
                    }
                }
            }
        }
        level = next;
        depth += 1;
        if level.is_empty() && depth <= reach.max_depth && rounds < showing::ROUNDS {
            rounds += 1;
            let (nodes, coords) = (&walk.nodes, reach.reads.coords());
            let rest = showing::rest(conn, &mut pages, nodes, &seen, &left_out, coords).await;
            let up = |i: u32| walk.nodes[i as usize].parent;
            let level_of = |i: u32| std::iter::successors(Some(i), |i| up(*i)).count() as u32;
            depth = rest
                .iter()
                .map(|m| level_of(m.parent))
                .min()
                .unwrap_or(depth);
            level.extend(rest.into_iter().map(|m| Next {
                obj: m.obj,
                parent: Some(m.parent),
                view: m.view,
                in_page: true,
                in_list: false,
                told: true,
                rank: m.rank,
                above: Above::default(),
            }));
            seen.extend(level.iter().map(|n| n.obj.clone()));
        }
    }
    walk.nodes = as_read(walk.nodes, &ranks);
    Ok(walk)
}

/// The objects of a walk as a person reads them: each one, then what is in
/// it, each there by its rank. (The walk itself goes level by level, which is
/// faster.) Without this, a button's text or a field's caption is far away from
/// it.
fn as_read(nodes: Vec<Walked>, ranks: &[usize]) -> Vec<Walked> {
    let mut inside: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    let mut to_do: Vec<usize> = Vec::new();
    for (i, n) in nodes.iter().enumerate() {
        match n.parent {
            Some(p) => inside[p as usize].push(i),
            None => to_do.push(i),
        }
    }
    for (n, kids) in nodes.iter().zip(&mut inside) {
        kids.sort_by_key(|k| ranks[*k]);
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
            let shown = states(conn, &w).await?.on_screen();
            PlatformResult::Ok(roles::is_window(role) && shown)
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
        "{app} is not on the accessibility bus. Browsers and Qt apps are only if the desktop's \
         accessibility is on when they start: `gsettings set org.gnome.desktop.interface \
         toolkit-accessibility true`"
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

/// How long to look for the window in front if none says that it is. An app
/// made with GTK 4 takes that back for some milliseconds on Wayland each time
/// a menu of it opens or closes.
const BACK_WITHIN: Duration = Duration::from_millis(100);

/// How often a page is looked for that an app made with Chromium does not tell
/// of yet, or one made with Firefox's has yet to hear from, unless the app tells
/// sooner of a change.
const PAGE_LOOK: Duration = Duration::from_millis(100);
/// After how long, and how often from then on, it is asked what is in that
/// page. Most come all the way before, and are told of as a whole.
const PAGE_ASKED: Duration = Duration::from_secs(1);

/// Has each of `pages` look where everything in it is ([`places`]).
async fn ask(conn: &Connection, pages: &Pages<ObjRef>, coords: u32) {
    for _ in 0..places::ASKS {
        for (page, at) in pages.pages() {
            let at = (at.x.round() as i32, at.y.round() as i32, coords);
            let (bus, path) = (page.bus.as_str(), page.path.as_str());
            let found: PlatformResult<(String, OwnedObjectPath)> =
                call(conn, bus, path, COMPONENT, "GetAccessibleAtPoint", &at).await;
            if found.is_err_and(|e| is_late(&e)) {
                return;
            }
        }
    }
}

/// Is any of what is in `pages` elsewhere than when it was read?
async fn has_moved(conn: &Connection, pages: &Pages<ObjRef>, coords: u32) -> bool {
    for (obj, was) in pages.marks() {
        match extents(conn, obj, coords).await {
            Ok(Some(now)) if Pages::<ObjRef>::has_moved(was, &now) => return true,
            Err(e) if is_late(&e) => return false,
            _ => {}
        }
    }
    false
}

/// The active window (a top-level with the ACTIVE state) of `apps`. Where
/// several say they are, it is the one of the process `front`; if that one
/// does not say so (a sandboxed app has another pid here), the first.
async fn active_window(
    conn: &Connection,
    apps: Vec<ObjRef>,
    front: Option<u32>,
    reads: Reads,
) -> PlatformResult<Option<(ObjRef, NodeInfo)>> {
    let mut set = JoinSet::new();
    for app in apps {
        let conn = conn.clone();
        set.spawn(async move {
            for w in children(&conn, &app).await.unwrap_or_default() {
                if states(&conn, &w).await.is_ok_and(|s| s.has(state::ACTIVE)) {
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
    let info = read_node(conn, &w, reads).await?;
    Ok(Some((w, info)))
}

/// Whether `window`, of the app `a`, may be the active one without a word of
/// it. Before 4.18, GTK 4 says that only of its ordinary windows, and not of
/// dialogs.
fn is_silent(a: &AppInfo, window: &NodeInfo) -> bool {
    let states = window.states;
    a.gtk4 == Some(true)
        && window.role != role::FRAME
        && states.on_screen()
        && !states.has(state::ACTIVE)
}

/// Whether something in `window` has the focus. In GTK 4 nothing has it but
/// in the active window.
async fn has_the_focus(conn: &Connection, window: &ObjRef) -> bool {
    /// Dialogs are small.
    const MOST: usize = 4000;
    let mut level = vec![window.clone()];
    let mut asked = 0;
    while !level.is_empty() && asked < MOST {
        asked += level.len();
        let mut next = Vec::new();
        for some in level.chunks(IN_FLIGHT) {
            let mut set = JoinSet::new();
            for obj in some {
                let (conn, obj) = (conn.clone(), obj.clone());
                set.spawn(async move { tokio::join!(states(&conn, &obj), children(&conn, &obj)) });
            }
            while let Some(answer) = set.join_next().await {
                let Ok((Ok(states), kids)) = answer else {
                    continue;
                };
                if states.focused() {
                    return true;
                }
                if states.on_screen() {
                    next.extend(kids.unwrap_or_default());
                }
            }
        }
        level = next;
    }
    false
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

/// Does Firefox press this, though it lists no action? It lists one only where
/// the element hears the click itself, and many pages hear it further out. Only
/// controls that have no others in them: a click in the middle of a list's
/// entry goes to the link there.
fn pressed_unlisted(a: &AppInfo, op: &ElementOp, role: u32, names: &[String]) -> bool {
    a.gecko
        && *op == ElementOp::Press
        && names.is_empty()
        && matches!(
            role,
            role::BUTTON
                | role::TOGGLE_BUTTON
                | role::CHECK_BOX
                | role::RADIO_BUTTON
                | role::PAGE_TAB
                | role::LINK
                | role::MENU_ITEM
                | role::CHECK_MENU_ITEM
                | role::RADIO_MENU_ITEM
        )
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
async fn offers(
    conn: &Connection,
    obj: &ObjRef,
    op: &ElementOp,
    a: &AppInfo,
) -> PlatformResult<bool> {
    let text = matches!(op, ElementOp::SetValue(_) | ElementOp::InsertText(_));
    if !text && !matches!(op, ElementOp::Press | ElementOp::Open | ElementOp::ShowMenu) {
        return Ok(true);
    }
    let info = read_node(conn, obj, Reads::default()).await?;
    if text {
        let sets = matches!(op, ElementOp::SetValue(_));
        let editable = info.states.has(state::EDITABLE);
        if !sets && a.browser() && takes_keys_only(&info) {
            return Ok(false);
        }
        if a.gecko && is_in_parts(conn, obj, &info).await {
            return Ok(false);
        }
        // Chromium lets a person write into its fields, and nobody else.
        let number = sets && info.has(VALUE) && !a.browser();
        return Ok(info.has(EDITABLE_TEXT) || number || !editable);
    }
    if typed_into(info.role) {
        return Ok(*op == ElementOp::Press);
    }
    if !info.has(ACTION) || a.gtk3 && opens_a_dialog(&info) {
        return Ok(false);
    }
    let names = action_names(conn, obj).await?;
    Ok(action_for(op, &names).is_some() || pressed_unlisted(a, op, info.role, &names))
}

/// Give a number box the number that `text` says. As text it would look
/// taken, but GTK reads a box's text only when the focus leaves it, and a
/// button pressed through AT-SPI does not move the focus: the app would go
/// on with the old number.
async fn set_number(conn: &Connection, obj: &ObjRef, text: &str) -> PlatformResult<()> {
    let n = number_for(conn, obj, text).await?;
    set_current(conn, obj, n).await
}

/// The least and the most that `obj` takes as a number, if it tells.
async fn range_of(conn: &Connection, obj: &ObjRef) -> Option<(f64, f64)> {
    let (b, p) = (obj.bus.as_str(), obj.path.as_str());
    let bound = async |name| property::<f64>(conn, b, p, VALUE, name).await.ok();
    let (min, max) = (bound("MinimumValue").await, bound("MaximumValue").await);
    min.zip(max).filter(|(a, b)| a < b)
}

/// The number that `text` says, if the box `obj` takes that.
async fn number_for(conn: &Connection, obj: &ObjRef, text: &str) -> PlatformResult<f64> {
    let range = range_of(conn, obj).await;
    let n = text.trim().parse::<f64>().ok().filter(|n| n.is_finite());
    match (n, range) {
        (Some(n), Some((min, max))) if n < min || n > max => {}
        (Some(n), _) => return Ok(n),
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

/// Set the number that `obj` has. Browsers take the call, and do nothing.
async fn set_current(conn: &Connection, obj: &ObjRef, n: f64) -> PlatformResult<()> {
    let (b, p) = (obj.bus.as_str(), obj.path.as_str());
    let current = async || {
        property::<f64>(conn, b, p, VALUE, "CurrentValue")
            .await
            .ok()
    };
    let (news, was) = tokio::join!(open::Bell::of_app(conn, b), current());
    let set = (VALUE, "CurrentValue", Variant::from(n));
    let () = call(conn, b, p, PROPERTIES, "Set", &set).await?;
    let end = tokio::time::Instant::now() + TEXT_CHANGES_WITHIN;
    loop {
        let late = tokio::time::Instant::now() >= end;
        let now = current().await;
        // One that does not tell is taken at its word.
        if now.is_none() || now != was || now == Some(n) {
            return Ok(());
        }
        if late {
            return Err(PlatformError::NotTaken(AS_BEFORE.into()));
        }
        let look = end.min(tokio::time::Instant::now() + TEXT_LOOK);
        tokio::select! {
            () = news.rung() => {}
            () = tokio::time::sleep_until(look) => {}
        }
    }
}

const AS_BEFORE: &str = "the app said that it took this, and shows what was there before";

/// How long Firefox may take to do to a text what it said it did: its page
/// can be busy with what the focus brought about.
const TEXT_CHANGES_WITHIN: Duration = Duration::from_secs(1);
const TEXT_LOOK: Duration = Duration::from_millis(20);
/// Of a text longer than this, only the length is compared.
const TEXT_COMPARED: i32 = 1_000;

/// A field of Firefox, whose text is about to be changed. Firefox says at once
/// that it did, does it a moment later, and for a moment more counts in the
/// text that was there. What it is asked meanwhile lands beside the text of
/// the field, and so does all that is typed after that: it is lost.
struct Changing<'a> {
    conn: &'a Connection,
    field: &'a ObjRef,
    /// Rings when a text of the app has become another one.
    news: open::Bell,
    length: i32,
    /// `None`: it is too long for that.
    text: Option<String>,
}

impl<'a> Changing<'a> {
    async fn of(conn: &'a Connection, field: &'a ObjRef) -> Option<Self> {
        let news = open::Bell::of_texts(conn, &field.bus).await;
        let (length, text) = text_of(conn, field).await?;
        Some(Self {
            conn,
            field,
            news,
            length,
            text,
        })
    }

    /// Returns once the text is another one than it was. `false`: it stays as
    /// it was, and so did all the other texts of the app.
    async fn done(&mut self) -> bool {
        let end = tokio::time::Instant::now() + TEXT_CHANGES_WITHIN;
        let mut rang = false;
        loop {
            let late = tokio::time::Instant::now() >= end;
            let Some((length, text)) = text_of(self.conn, self.field).await else {
                return true;
            };
            let changed = length != self.length || text != self.text;
            let unknown = rang || text.is_none();
            (self.length, self.text) = (length, text);
            if changed || late {
                return changed || unknown;
            }
            let look = end.min(tokio::time::Instant::now() + TEXT_LOOK);
            tokio::select! {
                () = self.news.rung() => rang = true,
                () = tokio::time::sleep_until(look) => {}
            }
        }
    }
}

/// How long the text of `field` is, and what it is, if it is not long.
async fn text_of(conn: &Connection, field: &ObjRef) -> Option<(i32, Option<String>)> {
    let (b, p) = (field.bus.as_str(), field.path.as_str());
    let length = property::<i32>(conn, b, p, TEXT, "CharacterCount").await;
    let length = length.ok()?;
    let text = match length <= TEXT_COMPARED {
        true => call(conn, b, p, TEXT, "GetText", &(0i32, length))
            .await
            .ok(),
        false => None,
    };
    Some((length, text))
}

/// Do `op` to `obj`, which is of the app `a`.
async fn perform(
    conn: &Connection,
    obj: &ObjRef,
    op: ElementOp,
    a: &AppInfo,
) -> PlatformResult<()> {
    let info = read_node(conn, obj, Reads::default()).await?;
    let (b, p) = (obj.bus.as_str(), obj.path.as_str());
    let refused = |what: &str| PlatformError::Backend(format!("the app refused to {what}"));
    let number_box = takes_a_number(&info, a) && !a.browser();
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
            if a.gtk3 && opens_a_dialog(&info) {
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
            let none = || PlatformError::unsupported(none);
            let listed = action_for(&op, &names);
            let unlisted = pressed_unlisted(a, &op, info.role, &names).then_some(0);
            let i = listed.or(unlisted).ok_or_else(none)?;
            let done: bool = call(conn, b, p, ACTION, "DoAction", &(i as i32,)).await?;
            done.then_some(()).ok_or_else(|| match names.get(i) {
                Some(name) => refused(&format!("do {name:?}")),
                None => none(),
            })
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
            match done {
                true => Ok(()),
                // Qt says no for what has no action for this, such as the text
                // in Kate, also if it has the focus.
                false if a.qt && info.states.focused() => Ok(()),
                false if a.qt => Err(PlatformError::unsupported(
                    "this app does not focus it when asked; a text field is clicked in auto or \
                     drive mode",
                )),
                false => Err(refused("focus it")),
            }
        }
        ElementOp::SetValue(_) | ElementOp::InsertText(_)
            if a.gecko && is_in_parts(conn, obj, &info).await =>
        {
            Err(PlatformError::unsupported(
                "the page of an editor hears only of what is typed",
            ))
        }
        ElementOp::SetValue(v) => {
            // Emptied, it waits for what is typed next.
            if number_box && !v.trim().is_empty() {
                return set_number(conn, obj, &v).await;
            }
            if a.gecko && info.has(EDITABLE_TEXT) {
                // Firefox offers it for a list and the parts of a date, too.
                if !info.states.has(state::EDITABLE) {
                    return Err(PlatformError::unsupported("no text can be written here"));
                }
                if info.role == role::SPIN_BUTTON && !v.trim().is_empty() {
                    number_for(conn, obj, &v).await?;
                }
            }
            if info.has(EDITABLE_TEXT) {
                let mut changing = match a.gecko && info.has(TEXT) {
                    true => Changing::of(conn, obj).await,
                    false => None,
                };
                if changing
                    .as_ref()
                    .is_some_and(|c| c.text.as_ref() == Some(&v))
                {
                    // That it does it again would not show.
                    return Ok(());
                }
                let done: bool =
                    call(conn, b, p, EDITABLE_TEXT, "SetTextContents", &(v.as_str(),)).await?;
                if let Some(changing) = changing.as_mut().filter(|_| done)
                    && !changing.done().await
                {
                    return Err(PlatformError::NotTaken(AS_BEFORE.into()));
                }
                return done.then_some(()).ok_or_else(|| refused("set its text"));
            }
            if info.has(VALUE) {
                let n: f64 = v.trim().parse().map_err(|_| {
                    PlatformError::unsupported(format!("{v:?} is not a number for this control"))
                })?;
                return set_current(conn, obj, n).await;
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
            let readable = info.has(TEXT);
            let mut changing = match a.gecko && readable {
                true => Changing::of(conn, obj).await,
                false => None,
            };
            // It may still tell of where the cursor was in a text that is gone.
            let end = changing.as_ref().map_or(i32::MAX, |c| c.length);
            let caret = async || {
                let at = property::<i32>(conn, b, p, TEXT, "CaretOffset").await;
                at.ok().filter(|at| *at >= 0).map(|at| at.min(end))
            };
            // As when it is typed, what is selected gives way.
            let selected = match readable {
                true => selection(conn, obj).await.filter(|(_, to)| *to <= end),
                false => None,
            };
            let at = if let Some((from, to)) = selected {
                let gone: bool = call(conn, b, p, EDITABLE_TEXT, "DeleteText", &(from, to)).await?;
                if !gone {
                    return Err(refused("replace the selected text"));
                }
                if let Some(changing) = &mut changing {
                    changing.done().await;
                }
                from
            } else if readable && let Some(at) = caret().await {
                at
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
                && !t.is_empty()
                && let Some(changing) = &mut changing
            {
                changing.done().await;
            }
            // GTK 4 leaves the caret before the text: the next one would go
            // in front of it. What an app has completed and selected stays.
            let after = at.saturating_add(i32::try_from(t.chars().count()).unwrap_or(i32::MAX));
            if done
                && readable
                && !a.gecko
                && caret().await.is_some_and(|c| c != after)
                && selection(conn, obj).await.is_none()
            {
                let _: PlatformResult<bool> =
                    call(conn, b, p, TEXT, "SetCaretOffset", &(after,)).await;
            }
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

/// The part of a field's text that is selected, from where to where. Some
/// apps answer with an empty one, others with an error, if there is none.
async fn selection(conn: &Connection, field: &ObjRef) -> Option<(i32, i32)> {
    let (b, p) = (field.bus.as_str(), field.path.as_str());
    let part: PlatformResult<(i32, i32)> = call(conn, b, p, TEXT, "GetSelection", &(0i32,)).await;
    part.ok()
        .map(|(a, z)| (a.min(z), a.max(z)))
        .filter(|(a, z)| *a >= 0 && z > a)
}

/// Close the open list that `item`, of a Chromium app and just chosen, is
/// in, if it is in one. Chromium leaves it open when that is done through
/// AT-SPI: the next Return would then choose another item, and the next
/// click only close the list.
async fn close_list(conn: &Connection, item: &ObjRef) {
    let Some(of) = layout::box_of(conn, item).await else {
        return;
    };
    let open = states(conn, &of)
        .await
        .is_ok_and(|s| s.has(state::EXPANDED));
    let names = action_names(conn, &of).await.unwrap_or_default();
    if let Some(i) = action_for(&ElementOp::Press, &names).filter(|_| open) {
        let (b, p) = (of.bus.as_str(), of.path.as_str());
        let _: PlatformResult<bool> = call(conn, b, p, ACTION, "DoAction", &(i as i32,)).await;
    }
}

/// The deepest object under `at` in `window`: a point on the screen, or
/// in the window, by `coords`.
pub async fn object_at(conn: &Connection, window: ObjRef, at: Point, coords: u32) -> ObjRef {
    let mut cur = window;
    let (x, y) = (at.x.round() as i32, at.y.round() as i32);
    for _ in 0..64 {
        let next: PlatformResult<(String, OwnedObjectPath)> = call(
            conn,
            &cur.bus,
            &cur.path,
            COMPONENT,
            "GetAccessibleAtPoint",
            &(x, y, coords),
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

/// What a point in `window` is looked up from: a popover of GTK 3 that is
/// open there, or `window` itself. That lists its popovers after what they
/// cover, and would find what is under one.
async fn opened_at(conn: &Connection, window: &ObjRef, at: Point, coords: u32) -> ObjRef {
    let kids = children(conn, window).await.unwrap_or_default();
    for kid in kids.into_iter().rev() {
        let (up, states, own) = tokio::join!(
            parent(conn, &kid),
            states(conn, &kid),
            extents(conn, &kid, coords)
        );
        // It belongs to the control that opened it.
        let popover = up.is_some_and(|up| up != *window);
        let there = own.ok().flatten().is_some_and(|r| r.contains(at));
        if popover && there && states.is_ok_and(|s| s.on_screen()) {
            return kid;
        }
    }
    window.clone()
}

/// Have its app bring `obj` into view: what scrolls it goes only as far as it
/// has to. `clear`: to the middle of the page, where nothing stays that was put
/// at an edge. Only browsers do that. GTK and Qt say that they did not, or do
/// not know the call.
async fn bring_into_view(
    conn: &Connection,
    obj: &ObjRef,
    clear: bool,
    coords: u32,
) -> PlatformResult<bool> {
    /// `ATSPI_SCROLL_ANYWHERE`.
    const ANYWHERE: u32 = 6;
    let (b, p) = (obj.bus.as_str(), obj.path.as_str());
    let done: PlatformResult<bool> = if clear {
        let pages = pages_around(conn, obj).await?;
        let Some(page) = pages.first() else {
            return Ok(false);
        };
        let (page, own) = tokio::join!(extents(conn, page, coords), bounds(conn, obj, coords));
        let (Some(page), own) = (page?, own?) else {
            return Ok(false);
        };
        let (from, to) = (own.center(), page.center());
        let aside = from.x < page.x || from.x >= page.max_x();
        let x = if aside { to.x - own.w / 2.0 } else { own.x };
        let to = (
            coords,
            x.round() as i32,
            (to.y - own.h / 2.0).round() as i32,
        );
        call(conn, b, p, COMPONENT, "ScrollToPoint", &to).await
    } else {
        call(conn, b, p, COMPONENT, "ScrollTo", &(ANYWHERE,)).await
    };
    match done {
        Err(PlatformError::Unsupported(_)) => Ok(false),
        done => done,
    }
}

/// The pages that `obj` is in, the outermost first. There is none around the
/// address bar, say. An error, if the app does not answer.
async fn pages_around(conn: &Connection, obj: &ObjRef) -> PlatformResult<Vec<ObjRef>> {
    let mut pages = Vec::new();
    let mut at = Some(obj.clone());
    for _ in 0..PAGE_DEPTH {
        let Some(it) = at else { break };
        let role = call::<_, u32>(conn, &it.bus, &it.path, ACCESSIBLE, "GetRole", &());
        let (role, up) = match tokio::join!(role, ask_parent(conn, &it)) {
            (Err(e), _) | (_, Err(e)) if is_late(&e) => return Err(e),
            (role, up) => (role, up.ok().flatten()),
        };
        at = up.filter(|up| up.path != ROOT_PATH);
        if role == Ok(role::DOCUMENT_WEB) {
            pages.insert(0, it);
        }
    }
    Ok(pages)
}

/// The first of `pages` that is on the web, or else the first that has an
/// address, and that. An app made with Chromium may show a page of the web in
/// one of its own.
async fn shown_page<'a>(
    conn: &Connection,
    pages: impl IntoIterator<Item = &'a ObjRef>,
) -> PlatformResult<Option<(ObjRef, String)>> {
    let mut shown = None;
    for page in pages {
        let Some(url) = document_url(conn, page).await? else {
            continue;
        };
        let on_the_web = ["http://", "https://"].iter().any(|s| url.starts_with(s));
        if on_the_web {
            return Ok(Some((page.clone(), url)));
        }
        shown = shown.or(Some((page.clone(), url)));
    }
    Ok(shown)
}

/// The pages in `walked`, the outer ones first: those in the window that is in
/// front. A dialog there has none: then it is over the only window with one.
fn pages_in(walked: &[Walked]) -> Vec<&ObjRef> {
    let window = |mut i: usize| {
        while let Some(up) = walked[i].parent.filter(|up| *up != 0) {
            i = up as usize;
        }
        i
    };
    let is_page = |w: &Walked| w.info.role == role::DOCUMENT_WEB && w.info.has(DOCUMENT);
    let pages = walked.iter().enumerate().filter(|(_, w)| is_page(w));
    let pages: Vec<_> = pages.map(|(i, w)| (window(i), &w.obj)).collect();
    let Some((first, _)) = pages.first() else {
        return Vec::new();
    };
    let is_active = |w: &Walked| roles::is_window(w.info.role) && w.info.states.has(state::ACTIVE);
    let front = walked.iter().position(is_active).map(window);
    let has_one = |at: &usize| pages.iter().any(|(window, _)| window == at);
    let front = front.filter(has_one).or_else(|| {
        let alone = pages.iter().all(|(window, _)| window == first);
        alone.then_some(*first)
    });
    let shown = pages.iter().filter(|(window, _)| Some(*window) == front);
    shown.map(|(_, page)| *page).take(MAX_PAGES).collect()
}

/// `obj` and what it is in, up to its window, which comes last. Empty: no
/// window was found.
async fn up_to_window(conn: &Connection, obj: &ObjRef) -> Vec<ObjRef> {
    let mut all = vec![obj.clone()];
    while all.len() <= 64 {
        match parent(conn, &all[all.len() - 1]).await {
            Some(up) if up.path != ROOT_PATH => all.push(up),
            _ => return all,
        }
    }
    Vec::new()
}

/// `obj`, then what holds it, up to its window: with the roles that a
/// snapshot has for them. But in an app made with GTK 4 a popover is in what
/// opened it, and lies over that, which its layer tells.
async fn holders(
    conn: &Connection,
    obj: &ObjRef,
    gtk4: bool,
) -> PlatformResult<Vec<(ObjRef, Holder)>> {
    let mut all = Vec::new();
    let mut at = obj.clone();
    let mut inner = None;
    while all.len() <= 64 {
        let (b, p) = (at.bus.as_str(), at.path.as_str());
        let (role, states, name, popup, up) = tokio::join!(
            call::<_, u32>(conn, b, p, ACCESSIBLE, "GetRole", &()),
            states(conn, &at),
            property::<String>(conn, b, p, ACCESSIBLE, "Name"),
            async { gtk4 && layout::is_popup(conn, &at).await },
            parent(conn, &at),
        );
        let button = matches!(role, Ok(role::BUTTON | role::TOGGLE_BUTTON));
        let name = name.ok().filter(|n| button && !n.is_empty());
        let role = match role? {
            role::MENU if gtk4 => role::POPUP_MENU,
            // As in `layout::unwrap_buttons`.
            _ if name.is_some() && name == inner => role::FILLER,
            role => role,
        };
        let role = match roles::role_of(role, states?) {
            Role::Group if popup => Role::Other("popover".into()),
            role => role,
        };
        let is_last = is_layer(&role);
        let holder = Holder {
            handle: NativeHandle(at.identity()),
            identity: at.identity(),
            role,
        };
        all.push((at.clone(), holder));
        inner = name;
        match up {
            Some(up) if up.path != ROOT_PATH => at = up,
            Some(_) => return Ok(all),
            None if is_last => return Ok(all),
            None => break,
        }
    }
    Err(PlatformError::ElementGone)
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
    /// What it is in, where its app gives positions in that.
    inside: Option<Arc<Inside>>,
    /// [`Walked::off`].
    off: Point,
}

/// What an object is in.
#[derive(Clone, Debug)]
struct Inside {
    /// The innermost window or popup, or a page of Chromium.
    holder: ObjRef,
    /// The window. (The holder is one, or is in one.)
    window: ObjRef,
    /// Where the holder was then, if that was known.
    place: Option<Place>,
}

impl Handles {
    fn insert(&mut self, obj: &ObjRef, inside: Option<Arc<Inside>>, off: Point) -> NativeHandle {
        let id = obj.identity();
        let known = Known {
            obj: obj.clone(),
            generation: self.generation,
            inside,
            off,
        };
        self.by_id.insert(id, known);
        NativeHandle(id)
    }

    /// `obj` is handed out again, or for the first time: as being `inside`,
    /// if it had no place yet.
    fn keep(&mut self, obj: &ObjRef, inside: Option<Arc<Inside>>, off: Point) {
        let before = self.inside(obj);
        let inside = match &before {
            Some(b) if b.place.is_some() => before,
            _ => inside.or(before),
        };
        self.insert(obj, inside, off);
    }

    /// `obj` may be asked for, too. What it is in is found out then.
    fn learn(&mut self, obj: &ObjRef) {
        if !self.by_id.contains_key(&obj.identity()) {
            self.insert(obj, None, Point::default());
        }
    }

    fn get(&self, h: NativeHandle) -> Option<ObjRef> {
        self.by_id.get(&h.0).map(|k| k.obj.clone())
    }

    fn inside(&self, obj: &ObjRef) -> Option<Arc<Inside>> {
        self.by_id.get(&obj.identity())?.inside.clone()
    }

    fn off(&self, obj: &ObjRef) -> Option<Point> {
        self.by_id.get(&obj.identity()).map(|k| k.off)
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
    qt: bool,
    chromium: bool,
    /// Firefox and Thunderbird.
    gecko: bool,
}

impl AppInfo {
    /// Without this answer its positions cannot be told, nor which of its
    /// fields hide what is in them.
    fn gtk4(&self) -> PlatformResult<bool> {
        self.gtk4
            .ok_or_else(|| PlatformError::Starting(self.called().to_string()))
    }

    fn called(&self) -> &str {
        self.shown.as_ref().unwrap_or(&self.name)
    }

    /// It shows pages. (Many other apps are made with Chromium.)
    fn browser(&self) -> bool {
        self.chromium || self.gecko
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

/// Where the nodes of a walk are.
struct Placed {
    /// Those that are popups.
    popups: HashSet<usize>,
    /// What each one is in, if positions are taken in that.
    inside: Vec<Option<Arc<Inside>>>,
    /// All that have a position have a known place on the screen.
    all: bool,
}

/// What a click goes to at a place in the window in front, on X11.
enum OnTop {
    /// That window.
    Front,
    /// A menu, or another popup of its app.
    Popup(Window),
    /// Another window of its app.
    Beside(Window),
    /// A window of another app.
    Another(Window),
}

struct Inner {
    conn: OnceCell<Connection>,
    /// Whether the toolkits have been asked for their events.
    registered: OnceCell<()>,
    /// Where windows are, on X11.
    windows: Option<Arc<dyn Windows>>,
    /// On Wayland, where only GNOME's shell says something of it.
    shell: Option<Shell>,
    /// Apps tell where things are in their window, and not on the screen: on
    /// Wayland.
    in_window: bool,
    /// Everything in the last snapshot has its place on the screen.
    all_placed: AtomicBool,
    /// What each app (by its bus name) last was found to count in, on X11,
    /// in pixels. (`None`: that could not be told.)
    units: Mutex<HashMap<String, Option<f64>>>,
    handles: Mutex<Handles>,
    apps: Mutex<HashMap<String, AppInfo>>,
    /// The apps that have not said what they are, and since when.
    silent: Mutex<HashMap<String, Instant>>,
    /// The apps whose changes reach the router (bus names, most recent
    /// last): those that were in front or in a snapshot.
    watched: Mutex<Vec<String>>,
    /// The object that last gained focus, from events.
    focus: Mutex<Option<ObjRef>>,
    /// The field of a Qt app that last did. Dolphin tells of a row after it,
    /// while the keys go into the field for the new name.
    field: Mutex<Option<ObjRef>>,
    /// The pages in apps made with Chromium or Firefox's that were waited for.
    untold: Mutex<untold::Waited>,
    /// The pages that they show, by their names on the bus.
    shown: Mutex<Shown<String, ObjRef>>,
    /// The app that was opened from here last (its desktop file's id).
    opened: Mutex<Option<String>>,
    /// The menus of Qt apps that came up, the latest last.
    menus: Mutex<Vec<ObjRef>>,
    /// The pages that elements which were read are in.
    pages: Mutex<HashMap<ObjRef, ObjRef>>,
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
        let toolkit = toolkit.unwrap_or_default();
        let gtk = gtk(&toolkit, &version.unwrap_or_default());
        let info = AppInfo {
            pid,
            name,
            shown,
            identity,
            gtk4: known.then_some(gtk >= Some(4)),
            gtk3: gtk == Some(3),
            qt: toolkit.eq_ignore_ascii_case("qt"),
            chromium: toolkit == "Chromium",
            gecko: toolkit == "Gecko",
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

    /// A walk of the app `a` from its `root`. In the pages of one made with
    /// Chromium, everything is where it is now ([`places`]), and in those of
    /// Firefox, it has a place.
    async fn walk_app(
        &self,
        conn: &Connection,
        a: &AppInfo,
        root: &ObjRef,
        reach: Reach<'_>,
    ) -> PlatformResult<Walk> {
        if a.gecko {
            return self.walk_heard(conn, root, reach).await;
        }
        if !a.chromium {
            return walk_tree(conn, root.clone(), reach).await;
        }
        let coords = reach.reads.coords();
        let mut walks = 0;
        loop {
            self.ask_pages(conn, &root.bus, coords, Duration::ZERO)
                .await;
            let seen = self.walk_told(conn, root, reach).await?;
            walks += 1;
            let told = seen.nodes.iter().map(|n| Told {
                element: n.obj.clone(),
                parent: n.parent,
                page: n.info.role == role::DOCUMENT_WEB,
                place: n.info.extents,
            });
            let Some(pages) = Pages::of(told) else {
                return Ok(seen);
            };
            if lock(&self.shown).are(root.bus.clone(), &pages) {
                ask(conn, &pages, coords).await;
            }
            if walks == places::WALKS || !has_moved(conn, &pages, coords).await {
                return Ok(seen);
            }
        }
    }

    /// Has the pages that the app on `bus` was last seen to show look where
    /// everything in them is, unless they did that within `fresh`.
    async fn ask_pages(&self, conn: &Connection, bus: &str, coords: u32, fresh: Duration) {
        let pages = lock(&self.shown).to_ask(&bus.to_string(), fresh);
        if let Some(pages) = pages {
            ask(conn, &pages, coords).await;
        }
    }

    /// A walk of an app made with Chromium. If it does not tell of its page,
    /// it is asked to, and is given a moment for that ([`untold`]).
    async fn walk_told(
        &self,
        conn: &Connection,
        root: &ObjRef,
        reach: Reach<'_>,
    ) -> PlatformResult<Walk> {
        let seen = walk_tree(conn, root.clone(), reach).await?;
        if self.page_to_come(&root.bus, &seen).is_none() {
            return Ok(seen);
        }
        let news = open::Bell::of_app(conn, &root.bus).await;
        if attributes(conn, root).await.is_err() {
            return Ok(seen);
        }
        let mut asked = Instant::now();
        loop {
            let seen = walk_tree(conn, root.clone(), reach).await?;
            let Some(page) = self.page_to_come(&root.bus, &seen) else {
                return Ok(seen);
            };
            if page.empty && asked.elapsed() >= PAGE_ASKED {
                page.ask(conn, reach.reads.coords()).await;
                asked = Instant::now();
            }
            let look = tokio::time::Instant::now() + PAGE_LOOK;
            tokio::select! {
                () = news.rung() => {}
                () = tokio::time::sleep_until(look) => {}
            }
        }
    }

    /// A walk of an app made with Firefox's. If it has yet to hear from a page
    /// where that is, it is walked again ([`untold::unplaced`]).
    async fn walk_heard(
        &self,
        conn: &Connection,
        root: &ObjRef,
        reach: Reach<'_>,
    ) -> PlatformResult<Walk> {
        let has_heard = |seen: &Walk| {
            let page = untold::unplaced(&seen.nodes);
            !lock(&self.untold).look_again(&root.bus, page, untold::WITHIN, Instant::now())
        };
        let seen = walk_tree(conn, root.clone(), reach).await?;
        if has_heard(&seen) {
            return Ok(seen);
        }
        let news = open::Bell::of_app(conn, &root.bus).await;
        loop {
            let seen = walk_tree(conn, root.clone(), reach).await?;
            if has_heard(&seen) {
                return Ok(seen);
            }
            let look = tokio::time::Instant::now() + PAGE_LOOK;
            tokio::select! {
                () = news.rung() => {}
                () = tokio::time::sleep_until(look) => {}
            }
        }
    }

    /// The page that the app on `bus`, one made with Chromium, does not tell
    /// of in `seen`, if it may yet do that.
    fn page_to_come(&self, bus: &str, seen: &Walk) -> Option<untold::Untold> {
        let untold = untold::untold(&seen.nodes);
        let window = untold.as_ref().map(|u| &u.window);
        let within = untold.as_ref().map_or(untold::WITHIN, |u| u.within);
        let again = lock(&self.untold).look_again(bus, window, within, Instant::now());
        untold.filter(|_| again)
    }

    fn watch_app(&self, bus: &str) {
        let mut w = lock(&self.watched);
        w.retain(|b| b != bus);
        w.push(bus.to_string());
        if w.len() > MAX_WATCHED {
            w.remove(0);
        }
    }

    /// `obj` has gained the focus. Is it a field of a Qt app?
    async fn note_field(&self, conn: &Connection, obj: &ObjRef) {
        if self.app(conn, &obj.bus).await.qt {
            let role = call(conn, &obj.bus, &obj.path, ACCESSIBLE, "GetRole", &());
            if role.await.is_ok_and(typed_into) {
                *lock(&self.field) = Some(obj.clone());
            }
        }
    }

    /// `obj` has come up. If it is a menu of a Qt app, only this tells of it:
    /// Qt leaves its popups out of the windows that it lists.
    async fn note_menu(&self, conn: &Connection, obj: &ObjRef) {
        if !self.app(conn, &obj.bus).await.qt {
            return;
        }
        let role = call(conn, &obj.bus, &obj.path, ACCESSIBLE, "GetRole", &());
        if role.await != Ok(role::POPUP_MENU) {
            return;
        }
        let mut menus = lock(&self.menus);
        menus.retain(|m| m != obj);
        menus.push(obj.clone());
        if menus.len() > MAX_MENUS {
            menus.remove(0);
        }
    }

    /// Adds to `nodes`, of the Qt app `a`, what it does not list: menus that
    /// are open, and a field with the focus that lies on its window (Dolphin's
    /// for a new name). They belong to the window in front. On X11, where Qt
    /// says where they are on the screen.
    async fn add_unlisted(&self, conn: &Connection, a: &AppInfo, nodes: &mut Vec<Walked>) {
        if !a.qt || self.windows.is_none() {
            return;
        }
        let windows = || (0..nodes.len()).filter(|i| layout::is_window(nodes, *i));
        let active = windows().find(|i| nodes[*i].info.states.has(state::ACTIVE));
        let (Some(window), Ok(reads)) = (active.or_else(|| windows().next()), self.reads(a)) else {
            return;
        };
        let bus = nodes[window].obj.bus.clone();
        let mut menus = lock(&self.menus).clone();
        menus.extend(lock(&self.field).clone());
        menus.retain(|m| m.bus == bus);
        for obj in menus {
            // The menus of a menu bar, and most fields, are in the tree.
            if nodes.iter().any(|n| n.obj == obj) {
                continue;
            }
            let room = self.max_elements.saturating_sub(nodes.len());
            let seen = walk(conn, obj, self.max_depth, room, true, reads).await;
            let seen = seen.unwrap_or_default();
            let there = |n: &NodeInfo| {
                let open = n.role == role::POPUP_MENU || typed_into(n.role) && n.states.focused();
                open && n.states.on_screen()
            };
            if !seen.first().is_some_and(|n| there(&n.info)) {
                continue;
            }
            let first = nodes.len() as u32;
            nodes.extend(seen.into_iter().map(|n| Walked {
                parent: Some(n.parent.map_or(window as u32, |p| first + p)),
                ..n
            }));
        }
    }

    /// Whether `obj` is in a menu that is open, and would stay so: Qt then
    /// does what the item says, and closes the menu only for a click.
    async fn stays_open(&self, conn: &Connection, a: &AppInfo, obj: &ObjRef) -> bool {
        if !a.qt || self.windows.is_none() {
            return false;
        }
        let Some(menu) = parent(conn, obj).await else {
            return false;
        };
        let role = call(conn, &menu.bus, &menu.path, ACCESSIBLE, "GetRole", &());
        role.await == Ok(role::POPUP_MENU) && states(conn, &menu).await.is_ok_and(|s| s.on_screen())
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

    /// The same, with the menus and popovers of the app `a` known for its
    /// own, by `mine`, the windows it tells of itself.
    async fn windows_with<'a>(
        &self,
        a: &AppInfo,
        mine: impl IntoIterator<Item = &'a NodeInfo>,
    ) -> Option<Vec<Window>> {
        let mut open = self.windows().await?;
        for w in mine {
            if let (Some(pid), Some(own)) = (a.pid, w.extents) {
                windows::know_popups(&mut open, pid, &w.name, own);
            }
        }
        Some(open)
    }

    /// How many pixels the unit is of an app on X11 that gives positions on
    /// the screen, and these of its windows. `None`: nothing tells, on a
    /// screen that is scaled.
    async fn unit(&self, windows: &[Rect]) -> Option<f64> {
        let on_screen = self.windows().await.unwrap_or_default();
        let desktop = self.windows.clone();
        let scale = tokio::task::spawn_blocking(move || desktop.map(|d| d.scale()));
        let scale = tokio::time::timeout(CALL_TIMEOUT, scale).await;
        let scale = scale.ok().and_then(Result::ok).flatten().unwrap_or(1.0);
        let tells = |own: &Rect| windows::unit(&on_screen, *own, scale);
        // As on a desktop that does not scale.
        let usual = (scale <= 1.05).then_some(1.0);
        windows.iter().find_map(tells).or(usual)
    }

    /// The window in front, as the display server has it.
    async fn active(&self) -> Option<Window> {
        self.windows().await?.into_iter().find(|w| w.active)
    }

    /// The window in front, as the accessibility bus has it, and what it
    /// says about itself. Where nothing else tells which one that is, it gets
    /// a moment to say so.
    async fn active_window(&self, conn: &Connection) -> PlatformResult<Option<(ObjRef, NodeInfo)>> {
        let found = self.active_window_now(conn).await?;
        if found.is_some() || self.active().await.is_some() {
            return Ok(found);
        }
        let news = open::Bell::of_windows(conn).await;
        let until = tokio::time::Instant::now() + BACK_WITHIN;
        loop {
            let late = tokio::time::Instant::now() >= until;
            let found = self.active_window_now(conn).await?;
            if late || found.is_some() {
                return Ok(found);
            }
            tokio::select! {
                () = news.rung() => {}
                () = tokio::time::sleep_until(until) => {}
            }
        }
    }

    async fn active_window_now(
        &self,
        conn: &Connection,
    ) -> PlatformResult<Option<(ObjRef, NodeInfo)>> {
        let (apps, front) = tokio::join!(apps(conn), self.active());
        let (apps, reads) = (apps?, self.reads_any());
        let front = front.and_then(|w| w.pid);
        let found = active_window(conn, apps.clone(), front, reads).await?;
        Ok(match found {
            Some(found) => Some(found),
            None => match self.active_dialog(conn, &apps).await {
                None if self.shell.is_some() => self.window_with_a_menu(conn, apps).await,
                None => self.window_the_server_has_in_front(conn).await,
                dialog => dialog,
            },
        })
    }

    /// The active window by what the X server says. Chromium does not say
    /// it of one that was so before anyone asked about its windows.
    async fn window_the_server_has_in_front(
        &self,
        conn: &Connection,
    ) -> Option<(ObjRef, NodeInfo)> {
        let w = self.active().await?;
        let root = app_for_pid(conn, w.pid?).await.ok()?;
        let a = self.app(conn, &root.bus).await;
        self.window_called(conn, &a, root, &w).await
    }

    /// The active window of `apps`, if it does not say that it is
    /// ([`is_silent`]).
    async fn active_dialog(
        &self,
        conn: &Connection,
        apps: &[ObjRef],
    ) -> Option<(ObjRef, NodeInfo)> {
        let reads = self.reads_any();
        for app in apps {
            let a = self.app(conn, &app.bus).await;
            if a.gtk4 != Some(true) {
                continue;
            }
            for window in children(conn, app).await.unwrap_or_default() {
                let Ok(mut info) = read_node(conn, &window, reads).await else {
                    continue;
                };
                if is_silent(&a, &info) && has_the_focus(conn, &window).await {
                    info.states = info.states.with(state::ACTIVE);
                    return Some((window, info));
                }
            }
        }
        None
    }

    /// The window that has a menu of GTK 3 open, if one has. The menu gets
    /// the keys then, so on Wayland the window says that it is not active.
    /// The menu is a window too, but one from a menu bar is not told of.
    async fn window_with_a_menu(
        &self,
        conn: &Connection,
        apps: Vec<ObjRef>,
    ) -> Option<(ObjRef, NodeInfo)> {
        let reads = self.reads_any();
        for app in apps {
            if !self.app(conn, &app.bus).await.gtk3 {
                continue;
            }
            for window in children(conn, &app).await.unwrap_or_default() {
                let nodes = walk(conn, window.clone(), 64, self.max_elements, true, reads).await;
                let nodes = nodes.unwrap_or_default();
                if nodes.first().is_some_and(|n| n.info.states.on_screen())
                    && layout::in_open_menus(&nodes).iter().any(Option::is_some)
                {
                    return Some((window, nodes.into_iter().next()?.info));
                }
            }
        }
        None
    }

    /// How an app's windows are read, whatever it is made with.
    fn reads_any(&self) -> Reads {
        Reads {
            in_window: self.in_window,
            ..Reads::default()
        }
    }

    /// How the objects of the app `a` are read.
    fn reads(&self, a: &AppInfo) -> PlatformResult<Reads> {
        let gtk4 = a.gtk4()?;
        Ok(Reads {
            gtk4,
            gtk3: a.gtk3,
            chromium: a.chromium,
            gecko: a.gecko,
            in_window: gtk4 || self.in_window,
            files: a.name == "org.gnome.Nautilus",
        })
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
                    // The desktop itself is no app, and neither are Ubuntu's
                    // icons on it. They go by the name of what runs them.
                    let runs = apps::program_of(a.name.as_ref()).is_none();
                    if a.name != shell::NAME && (a.shown.is_some() || !runs) {
                        names.push(a.shown.unwrap_or(a.name));
                    }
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

    /// The windows that positions of the app `a` can be in, as far as that
    /// is told. `window` is one of the app's, the active one if there is.
    async fn seen(
        &self,
        conn: &Connection,
        a: &AppInfo,
        window: Option<&NodeInfo>,
    ) -> Option<Seen> {
        let Some(shell) = &self.shell else {
            let open = self.windows_with(a, window).await;
            return open.map(|windows| Seen {
                windows,
                front_only: false,
            });
        };
        let window = window.filter(|w| w.states.has(state::ACTIVE))?;
        let mut own = window.extents?;
        if a.gtk3 || a.chromium {
            // Of a menu it says where in the window it has opened it.
            own = Rect::new(0.0, 0.0, own.w, own.h);
        }
        // Asked after the app: what it says of its window is then drawn.
        let drawn = shell.drawn(conn).await?;
        let (index, frame) = shell.front(&drawn, own).await?;
        let of = |frame, popup| Window {
            pid: a.pid,
            frame,
            popup,
            shown: true,
            ..Window::default()
        };
        let mut windows = vec![Window {
            title: window.name.clone(),
            active: true,
            ..of(frame, false)
        }];
        windows.extend(drawn[index + 1..].iter().map(|r| of(*r, true)));
        Some(Seen {
            windows,
            front_only: true,
        })
    }

    /// Puts what a walk of the app `a` saw on the screen, if its app does not
    /// say where that is there. What has no known place has none on X11, and
    /// keeps its position in the window on Wayland.
    async fn place(&self, conn: &Connection, a: &AppInfo, nodes: &mut [Walked]) -> Placed {
        let mut out = Placed {
            popups: HashSet::new(),
            inside: vec![None; nodes.len()],
            all: true,
        };
        layout::name_active(nodes, |w| is_silent(a, w));
        let window = |i: &usize| layout::is_window(nodes, *i);
        let lists = match a.chromium {
            true => layout::in_open_lists(nodes),
            false => vec![false; nodes.len()],
        };
        let mut open = Vec::new();
        let places = if a.gtk4 == Some(true) || self.in_window {
            let active = |i: &usize| window(i) && nodes[*i].info.states.has(state::ACTIVE);
            let front = (0..nodes.len()).find(active).map(|i| nodes[i].info.clone());
            let Some(seen) = self.seen(conn, a, front.as_ref()).await else {
                out.all = false;
                return out;
            };
            out.popups = layout::popups(conn, nodes, a.pid, &seen.windows).await;
            let places = layout::places(nodes, &out.popups, a.pid, &seen);
            open = seen.windows;
            places
        } else {
            // X11: on the screen, if the app counts in pixels.
            let shown = |i: &usize| window(i) && nodes[*i].info.states.on_screen();
            let mine = (0..nodes.len()).filter(shown).map(|i| &nodes[i].info);
            let frames: Vec<Rect> = mine.clone().filter_map(|w| w.extents).collect();
            if a.gtk4.is_none() || self.windows.is_none() || frames.is_empty() {
                return out;
            }
            let unit = self.unit(&frames).await;
            self.note_unit(&nodes[0].obj.bus, unit);
            if lists.contains(&true) {
                open = self.windows_with(a, mine).await.unwrap_or_default();
            } else if unit == Some(1.0) {
                return out;
            }
            let places = layout::places(nodes, &out.popups, a.pid, &Seen::default());
            let place = unit.map(Place::in_units_of);
            places.into_iter().map(|(h, _)| (h, place)).collect()
        };
        // What is in one of these is drawn elsewhere than its app says.
        let menus = match a.gtk3 && self.in_window {
            true => layout::in_open_menus(nodes),
            false => vec![None; nodes.len()],
        };
        let pages = match a.chromium {
            true => layout::pages(nodes),
            false => vec![None; nodes.len()],
        };
        for (i, (mut holder, mut place)) in places.into_iter().enumerate() {
            if menus[i].is_some() {
                (holder, place) = (menus[i], None);
            } else if let Some(page) = pages[i] {
                (holder, place) = (Some(page.node), self.place_of_page(place, page.finer));
            }
            let own = nodes[i].info.extents;
            if lists[i] {
                place = place.filter(|p| {
                    own.is_some_and(|own| layout::is_in_a_popup(&open, a.pid, p.put(own)))
                });
            }
            let up = nodes[i].parent.and_then(|p| out.inside[p as usize].clone());
            out.inside[i] = holder.map(|h| {
                let (me, up) = (&nodes[h as usize].obj, up.as_ref());
                match up.filter(|up| up.holder == *me && up.place == place) {
                    Some(same) => same.clone(),
                    None => Arc::new(Inside {
                        holder: me.clone(),
                        window: match up.filter(|_| !layout::is_window(nodes, h as usize)) {
                            Some(up) => up.window.clone(),
                            None => me.clone(),
                        },
                        place,
                    }),
                }
            });
            out.all &= place.is_some() || own.is_none();
            nodes[i].info.extents = own.and_then(|own| self.put(own, place));
        }
        out
    }

    /// The place of a page of Chromium that counts `finer` times finer than
    /// its window, which is at `window`.
    fn place_of_page(&self, window: Option<Place>, finer: Option<f64>) -> Option<Place> {
        match self.in_window {
            true => window.zip(finer).map(|(place, k)| place.finer(k)),
            // It counts in pixels, as X11 does.
            false => Some(Place::in_units_of(1.0)),
        }
    }

    /// `unit` is what the app on `bus` was found to count in, on X11.
    fn note_unit(&self, bus: &str, unit: Option<f64>) {
        let mut units = lock(&self.units);
        if units.len() > 256 {
            units.clear();
        }
        units.insert(bus.to_string(), unit);
    }

    /// The positions that the app on `bus` gives are none on the screen.
    fn counts_apart(&self, bus: &str, reads: Reads) -> bool {
        let in_pixels = || lock(&self.units).get(bus) == Some(&Some(1.0));
        reads.in_window || (self.windows.is_some() && !in_pixels())
    }

    /// `own`, a position in something at `place`, on the screen.
    fn put(&self, own: Rect, place: Option<Place>) -> Option<Rect> {
        match place {
            Some(p) => Some(p.put(own)),
            // A wrong place would be masked, or taken for the right one.
            None if self.windows.is_some() => None,
            None => Some(own),
        }
    }

    /// What `obj`, of the app `a`, is in, and where that is on the screen
    /// now, if anybody tells; and how much too far its app says it is.
    /// `item`: where that says `obj` is, in an open list of Chromium.
    async fn whereabouts(
        &self,
        conn: &Connection,
        a: &AppInfo,
        obj: &ObjRef,
        item: Option<Rect>,
    ) -> (Option<Inside>, Point) {
        let nobody = (None, Point::default());
        let Ok(reads) = self.reads(a) else {
            return nobody;
        };
        let told = match &self.shell {
            Some(shell) => shell.is_there(conn).await,
            None => self.windows.is_some(),
        };
        let known = |o: &ObjRef| lock(&self.handles).off(o);
        let inside = lock(&self.handles).inside(obj);
        // What it is in, the window last, and how far off they are. One not
        // seen in a walk: its window is above it.
        let (off, up) = match (inside, known(obj)) {
            (Some(i), Some(off)) => {
                let holder = (i.holder.clone(), known(&i.holder).unwrap_or_default());
                (off, vec![holder, (i.window.clone(), Point::default())])
            }
            _ => {
                let up = up_to_window(conn, obj).await;
                let offs = match reads.gtk4 {
                    true => layout::offs(conn, &up).await,
                    false => vec![Point::default(); up.len()],
                };
                let off = offs.first().copied().unwrap_or_default();
                (off, up.into_iter().zip(offs).collect())
            }
        };
        let Some(((window, _), within)) = up.split_last().filter(|_| told) else {
            return (None, off);
        };
        let up: Vec<&ObjRef> = within.iter().map(|(o, _)| o).collect();
        if a.gtk3 && reads.in_window {
            // (An item that opens a menu is one, too.)
            let first = up.iter().position(|o| *o != obj).unwrap_or(up.len());
            if layout::is_in_a_menu(conn, &up[first..], window).await {
                return (None, off);
            }
        }
        let Ok(mut info) = self.window_now(conn, a, window, reads).await else {
            return (None, off);
        };
        let page = match a.chromium {
            true => layout::page_in(conn, &up).await,
            false => None,
        };
        if !reads.in_window {
            let unit = self.unit(info.extents.as_slice()).await;
            self.note_unit(&obj.bus, unit);
            let mut place = unit.map(Place::in_units_of);
            if page.is_some() {
                place = self.place_of_page(place, None);
            }
            if let Some(own) = item {
                let open = self.windows_with(a, [&info]).await.unwrap_or_default();
                place = place.filter(|p| layout::is_in_a_popup(&open, a.pid, p.put(own)));
            }
            let inside = Inside {
                holder: page.unwrap_or(window).clone(),
                window: window.clone(),
                place,
            };
            return (Some(inside), off);
        }
        let seen = self.seen(conn, a, Some(&info)).await;
        let mut holder = window;
        let apart = reads.gtk4 || a.qt;
        for (at, off) in within.iter().filter(|(at, _)| apart && at != window) {
            if layout::is_popup(conn, at).await {
                let Ok(popup) = read_node(conn, at, reads).await else {
                    return (None, *off);
                };
                info = popup;
                info.extents = info.extents.map(|r| layout::nearer(r, *off));
                holder = at;
                break;
            }
        }
        let active = info.states.has(state::ACTIVE);
        let open = seen.map(|s| s.windows).unwrap_or_default();
        let mut place = info.extents.and_then(|own| {
            let popup = holder != window;
            Place::of(&open, a.pid, &info.name, own, active, popup)
        });
        if let Some(page) = page {
            let finer = layout::finer_now(conn, page, window, reads.coords()).await;
            (holder, place) = (page, self.place_of_page(place, finer));
        }
        if let Some(own) = item {
            place = place.filter(|p| layout::is_in_a_popup(&open, a.pid, p.put(own)));
        }
        let inside = Inside {
            holder: holder.clone(),
            window: window.clone(),
            place,
        };
        (Some(inside), off)
    }

    /// A window of the app `a` as it is now.
    async fn window_now(
        &self,
        conn: &Connection,
        a: &AppInfo,
        window: &ObjRef,
        reads: Reads,
    ) -> PlatformResult<NodeInfo> {
        let mut info = read_node(conn, window, reads).await?;
        if self.shell.is_some() && is_silent(a, &info) && has_the_focus(conn, window).await {
            info.states = info.states.with(state::ACTIVE);
        }
        Ok(info)
    }

    /// Whether a click on `obj`, of a GTK 4 app, would do no more than close
    /// what is open elsewhere in its window: a pop-over, or a menu.
    async fn only_closes(&self, conn: &Connection, a: &AppInfo, obj: &ObjRef) -> bool {
        let (Ok(reads), up) = (self.reads(a), up_to_window(conn, obj).await) else {
            return false;
        };
        let Some((window, within)) = up.split_last() else {
            return false;
        };
        let Ok(info) = self.window_now(conn, a, window, reads).await else {
            return false;
        };
        let seen = self.seen(conn, a, Some(&info)).await;
        let open =
            |w: &Window| w.popup && w.shown && w.pid == a.pid && w.frame.h > layout::TOOLTIP_HEIGHT;
        if !seen.is_some_and(|s| s.windows.iter().any(open)) {
            return false;
        }
        // One that is in what is open gets its click.
        for at in within {
            if layout::is_popup(conn, at).await {
                return false;
            }
        }
        true
    }

    /// The address of the page that `obj` is in, as it is now. An error, if
    /// the app does not say: that is no reason to take it for none, as in some
    /// pages Return sends a message.
    async fn page_of(&self, conn: &Connection, obj: &ObjRef) -> PlatformResult<Option<String>> {
        let known = lock(&self.pages).get(obj).cloned();
        if let Some(page) = known
            && let Some(url) = document_url(conn, &page).await?
        {
            return Ok(Some(url));
        }
        let around = pages_around(conn, obj).await?;
        let Some((page, url)) = shown_page(conn, &around).await? else {
            return Ok(None);
        };
        let mut pages = lock(&self.pages);
        if pages.len() > MAX_KNOWN {
            pages.clear();
        }
        pages.insert(obj.clone(), page);
        Ok(Some(url))
    }

    /// `obj` as it is now. It can be acted on by the handle it comes with,
    /// also if no snapshot has seen it.
    async fn live(&self, conn: &Connection, obj: &ObjRef) -> PlatformResult<LiveElement> {
        let a = self.app(conn, &obj.bus).await;
        let reads = self.reads(&a)?;
        if a.chromium {
            self.ask_pages(conn, &obj.bus, reads.coords(), places::LAST)
                .await;
        }
        let (info, parent_label) = tokio::join!(read_node(conn, obj, reads), async {
            let p = parent(conn, obj).await?;
            property::<String>(conn, &p.bus, &p.path, ACCESSIBLE, "Name")
                .await
                .ok()
                .filter(|n| !n.is_empty())
        });
        let mut info = info?;
        if goes_by_its_text(&info) {
            // The rule of a snapshot, so that the names agree. That only has
            // what is on the screen: of something that is out of sight by now,
            // so is the text.
            let shows = info.states.on_screen();
            let inside = walk(conn, obj.clone(), NAME_DEPTH, NAME_OBJECTS, shows, reads).await;
            if let Some(name) = inside.ok().as_deref().and_then(|w| text_inside(w, 0)) {
                info.name = name.to_string();
            }
        }
        if a.gecko && info.role == role::PANEL {
            // The same.
            let inside = walk(conn, obj.clone(), 1, 8, true, reads).await;
            let mut inside = inside.unwrap_or_default();
            mark_times(&mut inside);
            info.role = inside.first().map_or(info.role, |w| w.info.role);
        }
        let mut placed = info.extents.is_some();
        let (mut inside, mut off) = (None, Point::default());
        let item =
            a.chromium && info.role == role::MENU_ITEM && layout::box_of(conn, obj).await.is_some();
        let item = info.extents.filter(|_| item);
        let apart = self.counts_apart(&obj.bus, reads) || item.is_some() && self.windows.is_some();
        if let Some(own) = info.extents.filter(|_| apart) {
            (inside, off) = self.whereabouts(conn, &a, obj, item).await;
            let own = layout::nearer(own, off);
            let now = inside.as_ref().and_then(|i| i.place);
            placed = now.is_some();
            // Where it was, if that is not told any more: it is still the
            // same element, and has not moved as far as anybody knows.
            let then = lock(&self.handles).inside(obj).and_then(|i| i.place);
            info.extents = self.put(own, now.or(then));
        }
        let mut app = self.context(conn, &obj.bus, None).await;
        if a.browser() || obj.path.starts_with(WEBKIT) {
            app.url = self.told(&obj.bus, self.page_of(conn, obj).await)?;
        }
        lock(&self.handles).keep(obj, inside.map(Arc::new), off);
        let number = takes_a_number(&info, &a);
        Ok(LiveElement {
            input_type: number.then(|| "number".into()),
            ..live_element(obj, info, placed, app, parent_label)
        })
    }

    async fn snapshot(
        &self,
        scope: ObserveScope,
        pinned: Option<i32>,
    ) -> PlatformResult<Vec<RawSnapshot>> {
        let conn = self.conn().await?;
        // Chromium does not say that its window is the active one before
        // somebody wants to hear of such things.
        self.register(&conn).await;
        let pid = scope.pid.or(pinned);
        let mut front = None;
        let (root, active) = match pid {
            Some(pid) => {
                let pid = u32::try_from(pid)
                    .map_err(|_| PlatformError::NotFound(format!("pid {pid}")))?;
                (app_for_pid(&conn, pid).await?, None)
            }
            None => match self.active_window(&conn).await? {
                Some((w, info)) => {
                    let title = info.name.clone();
                    front = Some(info);
                    (w.app_root(), Some(title))
                }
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
        let (max, reads) = (self.max_elements, self.reads(&a)?);
        // The popups that are open, which GTK 4 lists in the window. `None`:
        // that is not told.
        let popups: Option<Vec<Rect>> = if reads.gtk4 {
            if front.is_none() && self.shell.is_some() {
                let mine = vec![root.clone()];
                let active = active_window(&conn, mine.clone(), None, reads).await;
                let active = match active.ok().flatten() {
                    None => self.active_dialog(&conn, &mine).await,
                    active => active,
                };
                front = active.map(|(_, info)| info);
            }
            let mine = |w: &Window| w.popup && w.shown && w.pid == a.pid;
            let open = |s: Seen| {
                let popups = s.windows.into_iter().filter(mine);
                popups.map(|w| w.frame).collect()
            };
            self.seen(&conn, &a, front.as_ref()).await.map(open)
        } else {
            Some(Vec::new())
        };
        let reach = Reach {
            visible_only: scope.visible_only,
            in_view: popups.as_deref().filter(|_| scope.visible_only),
            ..Reach::all(depth, max, reads)
        };
        let walked = self.walk_app(&conn, &a, &root, reach).await;
        let mut walked = self.told(&root.bus, walked)?.nodes;
        self.add_unlisted(&conn, &a, &mut walked).await;
        let placed = self.place(&conn, &a, &mut walked).await;
        let all_placed = placed.all || self.windows.is_some();
        self.all_placed.store(all_placed, Ordering::SeqCst);
        layout::unwrap_buttons(&mut walked);
        name_by_text(&mut walked);
        if a.gecko {
            mark_times(&mut walked);
        }
        let title = active.or_else(|| {
            walked
                .iter()
                .find(|w| roles::is_window(w.info.role) && w.info.states.has(state::ACTIVE))
                .map(|w| w.info.name.clone())
        });
        let mut app = self.context(&conn, &root.bus, title).await;
        let shown = shown_page(&conn, pages_in(&walked)).await;
        app.url = shown.ok().flatten().map(|(_, url)| url);
        self.watch_app(&root.bus);
        let mut handles = lock(&self.handles);
        let elements = walked
            .iter()
            .zip(placed.inside)
            .map(|(w, inside)| RawElement {
                handle: handles.insert(&w.obj, inside, w.off),
                identity: w.obj.identity(),
                role: roles::role_of(w.info.role, w.info.states),
                label: w.info.label(),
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
        let tracked = [lock(&self.field).clone(), lock(&self.focus).clone()];
        let (window, tracked) = tokio::join!(self.active_window(&conn), async {
            for obj in tracked.into_iter().flatten() {
                if let Ok(el) = self.live(&conn, &obj).await
                    && el.focused
                {
                    return Some((obj, el));
                }
            }
            None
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
        let walked = walk(&conn, window, 64, self.max_elements, true, Reads::default()).await?;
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
        let walked = walk(&conn, window, 64, self.max_elements, true, Reads::default()).await?;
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
        let front = self.active_window(&conn).await?;
        if let Some(shell) = &self.shell {
            return self.hit_test_drawn(&conn, shell, front, at).await;
        }
        let top = self.on_top(at).await?;
        if let OnTop::Another(w) = top {
            return Ok(Some(self.window_alone(w).await));
        }
        let Some((mut window, mut info)) = front else {
            return Ok(None);
        };
        let a = self.app(&conn, &window.bus).await;
        let mut popup = None;
        let mut beside = None;
        match top {
            OnTop::Popup(w) => popup = Some(w.frame),
            OnTop::Beside(w) => {
                let found = self.window_called(&conn, &a, window.app_root(), &w).await;
                (window, info) = found.ok_or(PlatformError::Blind)?;
                beside = Some(w);
            }
            OnTop::Front | OnTop::Another(_) => {}
        }
        if a.gtk4()? || self.in_window && popup.is_some() {
            let (nodes, placed) = self.walk_placed(&conn, &a, window).await?;
            let there = |i: &usize| nodes[*i].info.extents.is_some_and(|r| r.contains(at));
            // The app does not tell of all that pops up: not of a tooltip.
            if popup.is_some() && !placed.popups.iter().any(there) {
                return Err(PlatformError::Blind);
            }
            return self.hit_among(&conn, &nodes, &placed, at).await;
        }
        let place = if self.in_window {
            let there = match beside {
                Some(w) => Some(w),
                None => self.active().await,
            };
            let at = |own| {
                let w = there.as_ref()?;
                Place::between(own, w.frame).or_else(|| Place::between(own, w.outer))
            };
            info.extents.and_then(at)
        } else {
            let unit = match self.windows {
                Some(_) => self.unit(info.extents.as_slice()).await,
                None => Some(1.0),
            };
            self.note_unit(&window.bus, unit);
            unit.map(Place::in_units_of)
        };
        let place = place.ok_or(PlatformError::Blind)?;
        let own = info.extents.map(|r| place.put(r));
        if let Some(popup) =
            popup.filter(|p| !a.chromium && !own.is_some_and(|r| r.approx_eq(p, 2.0)))
        {
            // It is in the tree of the window, under what opened it. (Some
            // are windows of their own there, and then the one in front.)
            let reads = self.reads(&a)?;
            let mut nodes = walk(&conn, window, 64, self.max_elements, true, reads).await?;
            self.add_unlisted(&conn, &a, &mut nodes).await;
            let found = layout::in_an_open_menu(&nodes, place, popup, at);
            let obj = &nodes[found.ok_or(PlatformError::Blind)?].obj;
            return self.live(&conn, obj).await.map(Some);
        }
        if own.is_some_and(|r| !r.contains(at)) {
            return Ok(None);
        }
        let obj = self.object_in(&conn, &a, &window, place, at).await?;
        self.live(&conn, &obj).await.map(Some)
    }

    /// What a click at `at` goes to on X11, where the X server knows what
    /// lies over the window in front. [`PlatformError::Blind`]: a part of the
    /// desktop itself does (GNOME's shell shows a message there).
    async fn on_top(&self, at: Point) -> PlatformResult<OnTop> {
        let Some(server) = self.windows.clone() else {
            return Ok(OnTop::Front);
        };
        let there = tokio::task::spawn_blocking(move || server.at(at));
        let there = tokio::time::timeout(CALL_TIMEOUT, there).await;
        let there = there.ok().and_then(Result::ok).and_then(Result::ok);
        let there = there.ok_or(PlatformError::Blind)?;
        let open = self.windows().await.unwrap_or_default();
        let Some(front) = open.iter().find(|w| w.active) else {
            return Ok(OnTop::Front);
        };
        let known = |id: &u32| open.iter().find(|w| w.id == *id);
        let Some(top) = there.iter().find_map(known) else {
            // Beside the window in front, the desktop's own is where it
            // always is.
            return match front.frame.contains(at) {
                true => Err(PlatformError::Blind),
                false => Ok(OnTop::Front),
            };
        };
        let ours = Some(std::process::id());
        let its = top.pid == front.pid;
        Ok(if top.id == front.id || top.pid == ours {
            OnTop::Front
        } else if its && top.popup {
            OnTop::Popup(top.clone())
        } else if its {
            OnTop::Beside(top.clone())
        } else {
            OnTop::Another(top.clone())
        })
    }

    /// The window of the app `a`, at `root`, that the X server knows as `w`.
    async fn window_called(
        &self,
        conn: &Connection,
        a: &AppInfo,
        root: ObjRef,
        w: &Window,
    ) -> Option<(ObjRef, NodeInfo)> {
        let reads = self.reads(a).ok()?;
        let as_large = |own| fits(w.frame, own).is_some() || fits(w.outer, own).is_some();
        let mut found = None;
        for window in children(conn, &root).await.ok()? {
            let info = read_node(conn, &window, reads).await.ok()?;
            let shown = info.states.on_screen() && info.extents.is_some_and(as_large);
            if shown && info.name == w.title && found.replace((window, info)).is_some() {
                // Two that are alike: it may be either.
                return None;
            }
        }
        found
    }

    /// A window of another app than the one in front, by what the X server
    /// says of it: what is in it, is not asked.
    async fn window_alone(&self, w: Window) -> LiveElement {
        let frame = w.frame;
        let app = self.context_of(w).await;
        LiveElement {
            role: Role::Window,
            label: app.window_title.clone().unwrap_or_default(),
            value: None,
            frame,
            placed: true,
            enabled: true,
            focused: false,
            secure: false,
            parent_label: None,
            autocomplete: None,
            input_type: None,
            by_keys: false,
            identity: 0,
            handle: NativeHandle(0),
            app,
        }
    }

    /// The deepest object at `at`, a point on the screen, in `window` of the
    /// app `a`, which is at `place`.
    async fn object_in(
        &self,
        conn: &Connection,
        a: &AppInfo,
        window: &ObjRef,
        place: Place,
        at: Point,
    ) -> PlatformResult<ObjRef> {
        let reads = self.reads(a)?;
        if a.chromium {
            return self
                .object_in_chromium(conn, reads, window, place, at)
                .await;
        }
        let own = place.own(at);
        let from = match a.gtk3 {
            true => opened_at(conn, window, own, reads.coords()).await,
            false => window.clone(),
        };
        let obj = object_at(conn, from, own, reads.coords()).await;
        if self.counts_apart(&obj.bus, reads) {
            let inside = Inside {
                holder: window.clone(),
                window: window.clone(),
                place: Some(place),
            };
            lock(&self.handles).insert(&obj, Some(Arc::new(inside)), Point::default());
        }
        Ok(obj)
    }

    async fn object_in_chromium(
        &self,
        conn: &Connection,
        reads: Reads,
        window: &ObjRef,
        place: Place,
        at: Point,
    ) -> PlatformResult<ObjRef> {
        let (coords, max) = (reads.coords(), self.max_elements);
        let nothing = HashSet::new();
        // It is asked in pixels: those of the screen on X11.
        let mut asked = (!self.in_window).then_some(at);
        if asked.is_none() {
            let own = place.own(at);
            let mut in_a_page = false;
            for page in layout::pages_of(conn, window).await {
                if let Some((page, holder)) = layout::page_now(conn, &page, coords).await {
                    let finer = || layout::finer(page, holder).map(|k| place.finer(k));
                    asked = asked.or_else(|| finer().map(|p| p.own(at)));
                    in_a_page |= holder.contains(own);
                }
            }
            if asked.is_none() {
                // How many there are to a unit no page tells. What is in
                // none is found without that.
                if in_a_page {
                    return Err(PlatformError::Blind);
                }
                let nodes = walk_at(conn, window.clone(), own, max, reads).await?;
                let top = layout::topmost(&nodes, &nothing, own);
                return Ok(nodes[top.unwrap_or(0)].obj.clone());
            }
        }
        let at = asked.unwrap_or(at);
        let mut found = object_at(conn, window.clone(), at, coords).await;
        for _ in 0..3 {
            // In a page it answers at once, with what it found the last time
            // if that is at this point too, and looks only then. What holds
            // something else at the point may be such an answer.
            let info = read_node(conn, &found, reads).await?;
            if roles::role_of(info.role, info.states).is_interactive() {
                break;
            }
            let up = up_to_window(conn, &found).await;
            let up: Vec<&ObjRef> = up.iter().collect();
            if layout::page_in(conn, &up).await.is_none() {
                break;
            }
            let nodes = walk_at(conn, found.clone(), at, max, reads).await?;
            let Some(top) = layout::topmost(&nodes, &nothing, at).filter(|i| *i > 0) else {
                break;
            };
            let again = object_at(conn, window.clone(), at, coords).await;
            if again == found {
                return Ok(nodes[top].obj.clone());
            }
            found = again;
        }
        Ok(found)
    }

    /// The same on Wayland, where the shell tells what is drawn at a place.
    /// Of that, only the window in front can be asked. Whatever else is
    /// there cannot be told.
    async fn hit_test_drawn(
        &self,
        conn: &Connection,
        shell: &Shell,
        front: Option<(ObjRef, NodeInfo)>,
        at: Point,
    ) -> PlatformResult<Option<LiveElement>> {
        let drawn = shell.drawn(conn).await.ok_or(PlatformError::Blind)?;
        let Some(top) = drawn.iter().rposition(|r| r.contains(at)) else {
            // The wallpaper, or a part of the desktop itself.
            return Ok(None);
        };
        if shell.takes(conn, at).await != Some(false) {
            return Err(PlatformError::Blind);
        }
        let (window, info) = front.ok_or(PlatformError::Blind)?;
        let own = info.extents.ok_or(PlatformError::Blind)?;
        let found = shell.front(&drawn, own).await;
        let (index, frame) = found.ok_or(PlatformError::Blind)?;
        let a = self.app(conn, &window.bus).await;
        let gtk4 = a.gtk4()?;
        // In the window, and not in its shadow; or over it.
        if top < index || (top == index && !frame.contains(at)) || (top > index && !gtk4) {
            return Err(PlatformError::Blind);
        }
        if gtk4 {
            let (nodes, placed) = self.walk_placed(conn, &a, window).await?;
            let is_on_top = |i: &usize| {
                let at = nodes[*i].info.extents;
                at.is_some_and(|r| r.approx_eq(&drawn[top], 4.0))
            };
            if !placed.all || (top > index && !placed.popups.iter().any(is_on_top)) {
                return Err(PlatformError::Blind);
            }
            return self.hit_among(conn, &nodes, &placed, at).await;
        }
        let coords = self.reads(&a)?.coords();
        let own = match a.gtk3 || a.chromium {
            true => extents(conn, &window, coords).await?,
            false => Some(own),
        };
        let place = own.and_then(|own| Place::between(own, frame));
        let place = place.ok_or(PlatformError::Blind)?;
        let obj = self.object_in(conn, &a, &window, place, at).await?;
        self.live(conn, &obj).await.map(Some)
    }

    /// All that shows in `window` of the GTK 4 app `a`, on the screen. (Such
    /// an app does not tell what is at a point there.)
    async fn walk_placed(
        &self,
        conn: &Connection,
        a: &AppInfo,
        window: ObjRef,
    ) -> PlatformResult<(Vec<Walked>, Placed)> {
        let reads = self.reads(a)?;
        let mut nodes = walk(conn, window, 64, self.max_elements, true, reads).await?;
        self.add_unlisted(conn, a, &mut nodes).await;
        let placed = self.place(conn, a, &mut nodes).await;
        Ok((nodes, placed))
    }

    async fn hit_among(
        &self,
        conn: &Connection,
        nodes: &[Walked],
        placed: &Placed,
        at: Point,
    ) -> PlatformResult<Option<LiveElement>> {
        let Some(i) = layout::topmost(nodes, &placed.popups, at) else {
            return Ok(None);
        };
        let obj = nodes[i].obj.clone();
        lock(&self.handles).insert(&obj, placed.inside[i].clone(), nodes[i].off);
        self.live(conn, &obj).await.map(Some)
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
            self.note_field(conn, &s.obj).await;
        }
        if self.windows.is_some() && events::appears(&s.member, &s.detail, s.detail1) {
            self.note_menu(conn, &s.obj).await;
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

/// A web document's address (Firefox calls it `DocURL`, the others `URI`). An
/// error, if its app does not answer.
async fn document_url(conn: &Connection, doc: &ObjRef) -> PlatformResult<Option<String>> {
    for key in ["DocURL", "URI"] {
        let (b, p) = (doc.bus.as_str(), doc.path.as_str());
        match call::<_, String>(conn, b, p, DOCUMENT, "GetAttributeValue", &(key,)).await {
            Ok(url) if !url.is_empty() => return Ok(Some(url)),
            Err(e) if is_late(&e) => return Err(e),
            _ => {}
        }
    }
    Ok(None)
}

fn live_element(
    obj: &ObjRef,
    info: NodeInfo,
    placed: bool,
    app: AppContext,
    parent_label: Option<String>,
) -> LiveElement {
    LiveElement {
        role: roles::role_of(info.role, info.states),
        secure: info.secure(),
        label: info.label(),
        value: info.value,
        frame: info.extents.unwrap_or_default(),
        placed,
        enabled: info.states.enabled(),
        focused: info.states.focused(),
        parent_label,
        autocomplete: None,
        input_type: None,
        by_keys: false,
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
        let display = Session::current().display;
        let windows: Option<Arc<dyn Windows>> = match display {
            DisplayKind::X11 => X11Windows::new().ok().map(|w| Arc::new(w) as _),
            DisplayKind::Wayland => KwinWindows::new().ok().map(|w| Arc::new(w) as _),
            DisplayKind::None => None,
        };
        let told = windows.is_some();
        let shell = (display == DisplayKind::Wayland && !told).then(Shell::here);
        let bus = BusThread::start("deskmage-atspi")?;
        Ok(Self::with_bus(bus, None, windows, shell))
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
        shell: Option<Shell>,
    ) -> Self {
        LinuxAccessibility {
            bus,
            inner: Arc::new(Inner {
                conn: OnceCell::new_with(conn),
                registered: OnceCell::new(),
                in_window: shell.is_some() || windows.as_ref().is_some_and(|w| !w.apps_know()),
                windows,
                shell,
                all_placed: AtomicBool::new(false),
                units: Mutex::default(),
                handles: Mutex::new(Handles::default()),
                apps: Mutex::new(HashMap::new()),
                silent: Mutex::new(HashMap::new()),
                watched: Mutex::new(Vec::new()),
                focus: Mutex::new(None),
                field: Mutex::new(None),
                untold: Mutex::default(),
                shown: Mutex::default(),
                opened: Mutex::default(),
                menus: Mutex::default(),
                pages: Mutex::default(),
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
                        let reads = inner.reads(&a);
                        // One that has not said so may be made with GTK 4.
                        let hides = *reads.as_ref().unwrap_or(&Reads {
                            gtk4: true,
                            in_window: true,
                            ..Reads::default()
                        });
                        // What could not be seen must not pass for what is
                        // not there.
                        let whole = Reach {
                            visible_only: true,
                            probe_beyond: true,
                            ..Reach::all(depth, max, hides)
                        };
                        let mut walked = inner.walk_app(&conn, &a, &app, whole).await;
                        if let Ok(w) = &mut walked
                            && a.chromium
                            && (w.nodes.iter().all(|n| n.parent.unwrap_or_default() == 0)
                                || untold::untold(&w.nodes).is_some_and(|u| u.empty))
                        {
                            // It keeps to itself what is in its windows, or
                            // in a page.
                            w.miss(2);
                        }
                        if let Ok(w) = &mut walked
                            && screen_coords
                        {
                            let fields = w.nodes.iter_mut().map(|n| &mut n.info);
                            for f in fields.filter(|f| hides.gtk4 && f.secure()) {
                                f.extents = f.extents.map(|r| r.outset(layout::GTK4_OFF));
                            }
                            inner.place(&conn, &a, &mut w.nodes).await;
                        }
                        (bus, walked.and_then(|w| reads.map(|_| w)))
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
                    let a = inner.app(&conn, &obj.bus).await;
                    let press = op == ElementOp::Press;
                    let done = perform(&conn, &obj, op, &a).await;
                    if a.chromium && press && done.is_ok() {
                        close_list(&conn, &obj).await;
                    }
                    inner.told(&obj.bus, done)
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
                    let a = inner.app(&conn, &obj.bus).await;
                    // It has the call for it, and never does it.
                    if op == ElementOp::Focus && a.gtk4 == Some(true) {
                        return Ok(false);
                    }
                    if op == ElementOp::Press && inner.stays_open(&conn, &a, &obj).await {
                        return Ok(false);
                    }
                    inner.told(&obj.bus, offers(&conn, &obj, &op, &a).await)
                })
                .await
        })
    }

    fn draws_at_once(&self, handle: NativeHandle) -> PlatformFuture<'_, bool> {
        Box::pin(async move {
            let obj = self.object(handle)?;
            let inner = self.inner.clone();
            self.bus
                .run(async move {
                    let conn = inner.conn().await?;
                    Ok(is_a_browsers_own(&attributes(&conn, &obj).await?))
                })
                .await
        })
    }

    fn bring_into_view(&self, handle: NativeHandle, clear: bool) -> PlatformFuture<'_, bool> {
        Box::pin(async move {
            let obj = self.object(handle)?;
            let inner = self.inner.clone();
            self.bus
                .run(async move {
                    let conn = inner.conn().await?;
                    let a = inner.app(&conn, &obj.bus).await;
                    let coords = inner.reads(&a)?.coords();
                    let done = bring_into_view(&conn, &obj, clear, coords).await;
                    inner.told(&obj.bus, done)
                })
                .await
        })
    }

    fn out_of_sight(&self, handle: NativeHandle) -> PlatformFuture<'_, bool> {
        Box::pin(async move {
            let obj = self.object(handle)?;
            let inner = self.inner.clone();
            self.bus
                .run(async move {
                    let conn = inner.conn().await?;
                    let now = states(&conn, &obj).await.map(|s| !s.on_screen());
                    inner.told(&obj.bus, now)
                })
                .await
        })
    }

    fn wheel_goes(&self, handle: NativeHandle) -> PlatformFuture<'_, Option<f64>> {
        Box::pin(async move {
            let obj = self.object(handle)?;
            let inner = self.inner.clone();
            self.bus
                .run(async move {
                    let conn = inner.conn().await?;
                    let a = inner.app(&conn, &obj.bus).await;
                    Ok(match (a.chromium, a.gecko) {
                        (true, _) => Some(CHROMIUM_CLICK),
                        (_, true) => Some(FIREFOX_CLICK),
                        _ => None,
                    })
                })
                .await
        })
    }

    fn entries(&self, handle: NativeHandle) -> PlatformFuture<'_, Option<Vec<String>>> {
        Box::pin(async move {
            let obj = self.object(handle)?;
            let inner = self.inner.clone();
            self.bus
                .run(async move {
                    let conn = inner.conn().await?;
                    Ok(entries_of(&conn, &obj).await)
                })
                .await
        })
    }

    fn range(&self, handle: NativeHandle) -> PlatformFuture<'_, Option<SliderRange>> {
        Box::pin(async move {
            let obj = self.object(handle)?;
            let inner = self.inner.clone();
            self.bus
                .run(async move {
                    let conn = inner.conn().await?;
                    let (b, p) = (obj.bus.as_str(), obj.path.as_str());
                    let (range, at) = tokio::join!(
                        range_of(&conn, &obj),
                        property::<f64>(&conn, b, p, VALUE, "CurrentValue"),
                    );
                    Ok(range.map(|(from, to)| SliderRange {
                        from,
                        to,
                        at: at.ok().filter(|n| n.is_finite()),
                    }))
                })
                .await
        })
    }

    fn key_rests(&self) -> PlatformFuture<'_, Duration> {
        Box::pin(async move {
            let inner = self.inner.clone();
            self.bus
                .run(async move {
                    let is = |a: &AppInfo| a.identity.as_deref() == Some("kcalc");
                    if !lock(&inner.apps).values().any(is) {
                        return Ok(Duration::ZERO);
                    }
                    let conn = inner.conn().await?;
                    let Some((front, _)) = inner.active_window(&conn).await? else {
                        return Ok(Duration::ZERO);
                    };
                    Ok(match is(&inner.app(&conn, &front.bus).await) {
                        true => KCALC_KEY_RESTS,
                        false => Duration::ZERO,
                    })
                })
                .await
        })
    }

    /// Apps made with GTK and Qt may: both tell them when the focus moves.
    fn reads_on_leaving(&self, handle: NativeHandle) -> PlatformFuture<'_, bool> {
        Box::pin(async move {
            let obj = self.object(handle)?;
            let inner = self.inner.clone();
            self.bus
                .run(async move {
                    let conn = inner.conn().await?;
                    let a = inner.app(&conn, &obj.bus).await;
                    if a.gtk4 == Some(true) {
                        // Only a click moves the focus there.
                        return Ok(!inner.only_closes(&conn, &a, &obj).await);
                    }
                    Ok(a.gtk3 || a.qt)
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

    fn holders(&self, handle: NativeHandle) -> PlatformFuture<'_, Vec<Holder>> {
        Box::pin(async move {
            let obj = self.object(handle)?;
            let inner = self.inner.clone();
            self.bus
                .run(async move {
                    let conn = inner.conn().await?;
                    let gtk4 = inner.app(&conn, &obj.bus).await.gtk4 == Some(true);
                    let all = inner.told(&obj.bus, holders(&conn, &obj, gtk4).await)?;
                    let mut handles = lock(&inner.handles);
                    all.iter().for_each(|(obj, _)| handles.learn(obj));
                    Ok(all.into_iter().map(|(_, h)| h).collect())
                })
                .await
        })
    }

    fn sees_places(&self) -> PlatformFuture<'_, bool> {
        let all = self.inner.all_placed.load(Ordering::SeqCst);
        Box::pin(async move { Ok(all) })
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
        if let Some(pid) = self.scope {
            return Box::pin(async move {
                Err(PlatformError::PermissionDenied(format!(
                    "deskmage is scoped to process {pid} and opens no page"
                )))
            });
        }
        let (inner, url) = (self.inner.clone(), url.to_string());
        Box::pin(
            self.bus
                .run(async move { open::open_url(&inner, &url).await }),
        )
    }

    fn watch(&self, pid: i32, router: Arc<EventRouter>) -> PlatformResult<StreamHandle> {
        let pid = u32::try_from(pid).map_err(|_| PlatformError::NotFound(format!("pid {pid}")))?;
        let task = self
            .bus
            .spawn(self.inner.clone().follow(Some(router), Some(pid)));
        Ok(StreamHandle::new(move || task.abort()))
    }
}

//! Observations of the UI and the registry that binds element tokens to them.
//!
//! # Token invariants (checked by unit + property tests)
//!
//! 1. Generations are strictly monotonic: every installed snapshot gets
//!    `previous + 1` (checked arithmetic, never wraps).
//! 2. A token resolves **only** if `token.generation == current generation`,
//!    the index exists, and neither the whole snapshot nor that element has
//!    been invalidated by a UI-change notification since it was taken. A
//!    fresh look can take that back, if it shows that nothing one would act
//!    on changed ([`SnapshotRegistry::reaffirm`]).
//! 3. A token from an older generation is rejected as [`TokenError::Stale`];
//!    one from a generation that was never issued as
//!    [`TokenError::FromFuture`] (forged/corrupted).
//! 4. Secure-field values are stripped at install time regardless of what
//!    the platform backend reported (code-enforced redaction).
//!
//! Resolution alone is not enough to act: the runner additionally re-reads
//! the live element through its native handle and rejects the action when the
//! role or geometry no longer matches the snapshot ("shifted element").

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::events::AxNotification;
use crate::firewall::is_calculator;
use crate::firewall::normalize::label_key;
use crate::geometry::{Point, Rect};
use crate::menus::in_closed_menu;
use crate::offers::in_offers;
use crate::token::ElementToken;
use crate::under::{is_a_window, is_layer, takes_clicks};

/// The most of a value that a snapshot keeps, in characters.
pub const MAX_VALUE: usize = 20_000;
/// So much of a longer one is its end.
pub const VALUE_END: usize = 4_000;
/// The most that a model is shown of a text of several lines.
pub const SHOWN_TEXT: usize = 2_000;
/// The most that it is shown of another value.
const SHOWN_VALUE: usize = 80;

/// A value as a snapshot keeps it: a long one without its middle. The end
/// stays, because in a terminal that is the line which Return runs.
pub fn shorten_value(v: String) -> String {
    match middle(&v, MAX_VALUE, MAX_VALUE - VALUE_END) {
        Some(m) => format!("{}…{}", &v[..m.start], &v[m.end..]),
        None => v,
    }
}

/// Has this value lost its middle?
pub fn is_shortened(v: &str) -> bool {
    v.chars().nth(MAX_VALUE).is_some()
}

/// What a value has after the middle that it has lost.
pub fn after_the_gap(v: &str) -> Option<&str> {
    let (end, _) = v.char_indices().nth(MAX_VALUE - VALUE_END + 1)?;
    is_shortened(v).then(|| &v[end..])
}

/// What a part of the screen is called, by the name that its app gives it. A
/// tab goes by its page alone: Chrome and Edge add how much memory it takes
/// ("- Memory usage - 39.5 MB", in the language of the browser). Nobody asks
/// for a tab by that, and it is another number at every look, as if the screen
/// had changed.
pub fn shown_name(role: &Role, mut name: String) -> String {
    if *role == Role::Tab
        && let Some(page) = without_memory(&name).map(str::len)
    {
        name.truncate(page);
    }
    name
}

/// The name of a tab before "- Memory usage - 39.5 MB", if it ends like that.
fn without_memory(name: &str) -> Option<&str> {
    let dash = |c: char| matches!(c, '-' | '–' | '—');
    let size = name.trim_end_matches(char::is_alphabetic);
    let unit = &name[size.len()..];
    let is_unit =
        (2..=3).contains(&unit.chars().count()) && unit.ends_with(['B', 'b', 'o', 'Б', 'б']);
    let size = size.trim_end();
    let says = size.trim_end_matches(|c: char| c.is_ascii_digit() || matches!(c, '.' | ','));
    let words = says.trim_end_matches(|c: char| c.is_whitespace() || c == ':' || dash(c));
    if !is_unit || says.len() == size.len() || words.len() == says.len() {
        return None;
    }
    let (page, what) = words.rsplit_once(dash)?;
    let apart = page.ends_with(char::is_whitespace) && what.starts_with(char::is_whitespace);
    let page = page.trim_end();
    (apart && !page.is_empty() && !what.contains(|c: char| c.is_ascii_digit())).then_some(page)
}

/// Is this field for a text of several lines, or has it one? Windows calls
/// both kinds of fields the same.
pub fn holds_a_text(role: &Role, value: Option<&str>) -> bool {
    *role == Role::TextArea || value.is_some_and(|v| v.trim().contains('\n'))
}

/// The part of a text of several lines that a model is not shown: the middle
/// of a long one. (In a terminal the end says more than the beginning, and in
/// a letter it is the other way round.)
pub fn unshown(v: &str) -> Option<Range<usize>> {
    middle(v, SHOWN_TEXT, SHOWN_TEXT / 2)
}

/// What to leave out of `v` if it has more than `most` characters: all but
/// the first `start`, and the last of the others.
fn middle(v: &str, most: usize, start: usize) -> Option<Range<usize>> {
    let n = v.chars().count();
    let at = |i| v.char_indices().nth(i).map_or(v.len(), |(at, _)| at);
    (n > most).then(|| at(start)..at(n - (most - start)))
}

/// A value for a model, which is told what is left out of it.
fn shown(v: &str, role: &Role) -> String {
    let out = match holds_a_text(role, Some(v)) {
        true => unshown(v),
        false => middle(v, SHOWN_VALUE, SHOWN_VALUE),
    };
    let Some(m) = out else {
        return format!("{v:?}");
    };
    let n = v[m.clone()].chars().count();
    let start = format!("{:?} … {n} more characters", &v[..m.start]);
    match &v[m.end..] {
        "" => start,
        end => format!("{start} … {end:?}"),
    }
}

/// Which backend produced an element (and therefore must act on it).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElementSource {
    /// OS accessibility tree (AXUIElement / UIA / AT-SPI2).
    Ax,
    /// Chromium DevTools Protocol (DOM / accessibility tree of a page).
    Cdp,
    /// Deterministic simulator (tests and offline benchmarks).
    Sim,
}

/// Opaque backend handle (a Swift handle-table id, a CDP backend node id,
/// a simulator element id…). Only meaningful to the backend that issued it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NativeHandle(pub u64);

/// Normalized element role.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    Application,
    Window,
    Dialog,
    Button,
    CheckBox,
    RadioButton,
    TextField,
    SecureTextField,
    SearchField,
    TextArea,
    ComboBox,
    PopUpButton,
    MenuItem,
    MenuButton,
    Link,
    StaticText,
    Image,
    Group,
    List,
    Row,
    Cell,
    Table,
    Tab,
    TabGroup,
    Slider,
    ScrollArea,
    Toolbar,
    WebArea,
    Heading,
    Other(String),
}

impl Role {
    pub fn as_str(&self) -> &str {
        match self {
            Role::Application => "application",
            Role::Window => "window",
            Role::Dialog => "dialog",
            Role::Button => "button",
            Role::CheckBox => "check_box",
            Role::RadioButton => "radio_button",
            Role::TextField => "text_field",
            Role::SecureTextField => "secure_text_field",
            Role::SearchField => "search_field",
            Role::TextArea => "text_area",
            Role::ComboBox => "combo_box",
            Role::PopUpButton => "pop_up_button",
            Role::MenuItem => "menu_item",
            Role::MenuButton => "menu_button",
            Role::Link => "link",
            Role::StaticText => "static_text",
            Role::Image => "image",
            Role::Group => "group",
            Role::List => "list",
            Role::Row => "row",
            Role::Cell => "cell",
            Role::Table => "table",
            Role::Tab => "tab",
            Role::TabGroup => "tab_group",
            Role::Slider => "slider",
            Role::ScrollArea => "scroll_area",
            Role::Toolbar => "toolbar",
            Role::WebArea => "web_area",
            Role::Heading => "heading",
            Role::Other(s) => s.as_str(),
        }
    }

    /// Parse the canonical snake_case name (what [`Role::as_str`] produces).
    /// Unknown names become [`Role::Other`].
    pub fn from_name(s: &str) -> Role {
        match s {
            "application" => Role::Application,
            "window" => Role::Window,
            "dialog" => Role::Dialog,
            "button" => Role::Button,
            "check_box" | "checkbox" => Role::CheckBox,
            "radio_button" => Role::RadioButton,
            "text_field" => Role::TextField,
            "secure_text_field" => Role::SecureTextField,
            "search_field" => Role::SearchField,
            "text_area" => Role::TextArea,
            "combo_box" => Role::ComboBox,
            "pop_up_button" => Role::PopUpButton,
            "menu_item" => Role::MenuItem,
            "menu_button" => Role::MenuButton,
            "link" => Role::Link,
            "static_text" => Role::StaticText,
            "image" => Role::Image,
            "group" => Role::Group,
            "list" => Role::List,
            "row" => Role::Row,
            "cell" => Role::Cell,
            "table" => Role::Table,
            "tab" => Role::Tab,
            "tab_group" => Role::TabGroup,
            "slider" => Role::Slider,
            "scroll_area" => Role::ScrollArea,
            "toolbar" => Role::Toolbar,
            "web_area" => Role::WebArea,
            "heading" => Role::Heading,
            other => Role::Other(other.to_string()),
        }
    }

    /// Map an `AXRole` (+ optional `AXSubrole`) to a normalized role.
    pub fn from_ax(role: &str, subrole: Option<&str>) -> Role {
        match subrole {
            Some("AXSecureTextField") => return Role::SecureTextField,
            Some("AXSearchField") => return Role::SearchField,
            Some("AXDialog") | Some("AXSystemDialog") => return Role::Dialog,
            Some("AXTabButton") => return Role::Tab,
            _ => {}
        }
        match role {
            "AXApplication" => Role::Application,
            "AXWindow" => Role::Window,
            "AXSheet" => Role::Dialog,
            "AXButton" => Role::Button,
            "AXCheckBox" => Role::CheckBox,
            "AXRadioButton" => Role::RadioButton,
            "AXTextField" => Role::TextField,
            "AXSecureTextField" => Role::SecureTextField,
            "AXSearchField" => Role::SearchField,
            "AXTextArea" => Role::TextArea,
            "AXComboBox" => Role::ComboBox,
            "AXPopUpButton" => Role::PopUpButton,
            "AXMenuItem" | "AXMenuBarItem" => Role::MenuItem,
            "AXMenuButton" => Role::MenuButton,
            "AXLink" => Role::Link,
            "AXStaticText" => Role::StaticText,
            "AXImage" => Role::Image,
            "AXGroup" | "AXSplitGroup" | "AXLayoutArea" => Role::Group,
            "AXList" | "AXOutline" => Role::List,
            "AXRow" => Role::Row,
            "AXCell" => Role::Cell,
            "AXTable" => Role::Table,
            "AXTabGroup" => Role::TabGroup,
            "AXSlider" => Role::Slider,
            "AXScrollArea" => Role::ScrollArea,
            "AXToolbar" => Role::Toolbar,
            "AXWebArea" => Role::WebArea,
            "AXHeading" => Role::Heading,
            "AXMenuBar" => Role::Other("menu_bar".into()),
            other => Role::Other(other.trim_start_matches("AX").to_ascii_lowercase()),
        }
    }

    /// Map an ARIA / Chromium accessibility role.
    pub fn from_aria(role: &str) -> Role {
        match role {
            "button" => Role::Button,
            "checkbox" | "switch" => Role::CheckBox,
            "radio" => Role::RadioButton,
            "textbox" => Role::TextField,
            "searchbox" => Role::SearchField,
            "combobox" => Role::ComboBox,
            "menuitem" | "menuitemcheckbox" | "menuitemradio" => Role::MenuItem,
            "link" => Role::Link,
            "StaticText" | "text" | "paragraph" | "LabelText" => Role::StaticText,
            "img" | "image" => Role::Image,
            "group" | "generic" | "region" | "section" => Role::Group,
            "list" | "listbox" | "tree" => Role::List,
            "listitem" | "option" | "treeitem" | "row" => Role::Row,
            "cell" | "gridcell" => Role::Cell,
            "table" | "grid" => Role::Table,
            "tab" => Role::Tab,
            "tablist" => Role::TabGroup,
            "slider" => Role::Slider,
            "dialog" | "alertdialog" => Role::Dialog,
            "heading" => Role::Heading,
            "RootWebArea" | "WebArea" => Role::WebArea,
            "toolbar" => Role::Toolbar,
            other => Role::Other(other.to_ascii_lowercase()),
        }
    }

    pub fn is_text_input(&self) -> bool {
        matches!(
            self,
            Role::TextField
                | Role::SecureTextField
                | Role::SearchField
                | Role::TextArea
                | Role::ComboBox
        )
    }

    /// Is it a box for a number, or a part of a date, as a Mac has them? These
    /// are no text fields there.
    pub fn is_number_box(&self) -> bool {
        matches!(self, Role::Other(r) if r == "incrementor")
    }

    /// Roles a click "activates" (buttons, menu items, links…).
    pub fn is_activatable(&self) -> bool {
        matches!(
            self,
            Role::Button
                | Role::CheckBox
                | Role::RadioButton
                | Role::PopUpButton
                | Role::MenuItem
                | Role::MenuButton
                | Role::Link
                | Role::Tab
        )
    }

    /// Controls that words typed into them are lost on: they are pressed,
    /// by a space or a letter too. (A pop-up button and a menu find an item
    /// by its first letters.)
    pub fn takes_no_text(&self) -> bool {
        matches!(
            self,
            Role::Button
                | Role::CheckBox
                | Role::RadioButton
                | Role::MenuButton
                | Role::Link
                | Role::Tab
        )
    }

    /// The screen behind all windows. If it has the focus, no window does:
    /// on Windows, for a moment while one opens.
    pub fn is_desktop(&self) -> bool {
        matches!(self, Role::Other(name) if name == Self::DESKTOP)
    }

    /// The name of the role that [`Self::is_desktop`].
    pub const DESKTOP: &'static str = "desktop";

    /// Lists and what is in them: all there is, there, are things and no
    /// text.
    pub fn is_of_a_list(&self) -> bool {
        matches!(
            self,
            Role::List | Role::Table | Role::Row | Role::Cell | Role::Image
        )
    }

    /// Roles a person acts on (rather than reads): activatable controls,
    /// text inputs, sliders, and the rows and cells of lists and tables.
    pub fn is_interactive(&self) -> bool {
        self.is_activatable()
            || self.is_text_input()
            || matches!(self, Role::Slider | Role::Row | Role::Cell)
    }
}

/// Whether an element is of the kind that a step is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fit {
    /// The step can do nothing with it: write into a button, say.
    No,
    Maybe,
    Yes,
}

/// One element whose label matched a target label.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LabelCandidate {
    /// The whole label matched (not just some of its words).
    pub exact: bool,
    pub fit: Fit,
    pub interactive: bool,
    /// It is on the screen, not in a menu that is closed.
    pub shown: bool,
    pub enabled: bool,
}

/// Which of several label matches the caller means, or `None` if it is
/// still ambiguous. Exact matches beat word matches, but for those that the
/// step can do nothing with (the button with the magnifier in the field
/// "Search", for a text); then the only interactive one wins (a text field
/// over the caption it takes its label from); then the only one on the screen
/// (a button over the command of that name in a closed menu); then the only
/// enabled one. A preference that rules out every candidate is skipped.
pub fn pick_label_match(c: &[LabelCandidate]) -> Option<usize> {
    let pools: [fn(&LabelCandidate) -> bool; 4] = [
        |x| x.exact && x.fit != Fit::No,
        |x| x.fit == Fit::Yes,
        |x| x.exact,
        |_| true,
    ];
    let mut pool: Vec<usize> = pools
        .iter()
        .map(|of| (0..c.len()).filter(|&i| of(&c[i])).collect())
        .find(|pool: &Vec<usize>| !pool.is_empty())?;
    let prefs: [fn(&LabelCandidate) -> bool; 3] = [|x| x.interactive, |x| x.shown, |x| x.enabled];
    for pref in prefs {
        if pool.len() == 1 {
            break;
        }
        let narrowed: Vec<usize> = pool.iter().copied().filter(|&i| pref(&c[i])).collect();
        if !narrowed.is_empty() {
            pool = narrowed;
        }
    }
    (pool.len() == 1).then(|| pool[0])
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for Role {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Role {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = <std::borrow::Cow<'de, str>>::deserialize(d)?;
        Ok(Role::from_name(&s))
    }
}

/// The application (and, for browsers, page) an observation belongs to.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// One element as reported by a backend, before a token is assigned.
#[derive(Clone, Debug, PartialEq)]
pub struct RawElement {
    pub handle: NativeHandle,
    /// Backend-stable identity used for diffing and targeted invalidation
    /// (e.g. `CFHash` of the AXUIElement, a CDP backend node id).
    pub identity: u64,
    pub role: Role,
    pub label: String,
    pub value: Option<String>,
    pub frame: Rect,
    pub enabled: bool,
    pub focused: bool,
    /// The row, the item or the tab that is selected, among others.
    pub selected: bool,
    pub secure: bool,
    /// Index of the parent within the same [`RawSnapshot`].
    pub parent: Option<u32>,
}

/// A backend's observation of one app / page.
#[derive(Clone, Debug, PartialEq)]
pub struct RawSnapshot {
    pub source: ElementSource,
    pub app: AppContext,
    pub elements: Vec<RawElement>,
}

/// One element of an installed snapshot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Element {
    #[serde(rename = "ref")]
    pub token: ElementToken,
    pub source: ElementSource,
    pub role: Role,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    pub frame: Rect,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub focused: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub selected: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub secure: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<u32>,
    #[serde(skip)]
    pub identity: u64,
}

impl Element {
    pub fn is_secure(&self) -> bool {
        self.secure || self.role == Role::SecureTextField
    }
}

/// An installed, token-bearing observation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    #[serde(rename = "gen")]
    pub generation: u64,
    /// App context per source part, in install order.
    pub apps: Vec<(ElementSource, AppContext)>,
    pub elements: Vec<Element>,
}

impl Snapshot {
    pub fn get(&self, index: u32) -> Option<&Element> {
        self.elements.get(index as usize)
    }

    pub fn app_for(&self, source: ElementSource) -> Option<&AppContext> {
        self.apps.iter().find(|(s, _)| *s == source).map(|(_, a)| a)
    }

    /// Is `e` a key of a calculator? It is what it says, whatever is beside
    /// it, and however often it is pressed.
    pub fn is_key(&self, e: &Element) -> bool {
        e.role == Role::Button && self.app_for(e.source).is_some_and(is_calculator)
    }

    /// Compact, model-facing text rendering (one element per line).
    pub fn to_compact_text(&self) -> String {
        self.text(true)
    }

    /// The same without the commands of closed menus: only what is on the
    /// screen.
    pub fn to_shown_text(&self) -> String {
        self.text(false)
    }

    fn text(&self, menus: bool) -> String {
        let mut out = String::new();
        for (src, app) in &self.apps {
            out.push_str(&format!(
                "# {} app={:?} bundle={} title={:?}{}\n",
                match src {
                    ElementSource::Ax => "ax",
                    ElementSource::Cdp => "cdp",
                    ElementSource::Sim => "sim",
                },
                app.name,
                app.bundle_id.as_deref().unwrap_or("-"),
                app.window_title.as_deref().unwrap_or(""),
                app.url
                    .as_deref()
                    .map(|u| format!(" url={u}"))
                    .unwrap_or_default(),
            ));
        }
        for (i, e) in self.elements.iter().enumerate() {
            let closed = in_closed_menu(&self.elements, i);
            if closed && !menus {
                continue;
            }
            out.push_str(&format!("{} {} {:?}", e.token, e.role, e.label));
            // A command of a closed menu is nowhere.
            if !closed {
                let f = &e.frame;
                let place = format!(" [{:.0},{:.0} {:.0}x{:.0}]", f.x, f.y, f.w, f.h);
                out.push_str(&place);
            }
            // Never a secure field's value, however the snapshot was made
            // (it is public and deserializable, not only installed).
            if let Some(v) = e.value.as_ref().filter(|_| !e.is_secure()) {
                out.push_str(&format!(" ={}", shown(v, &e.role)));
            }
            if e.focused {
                out.push_str(" focused");
            }
            if e.selected {
                out.push_str(" selected");
            }
            if !e.enabled {
                out.push_str(" disabled");
            }
            if e.is_secure() {
                out.push_str(" secure");
            }
            out.push('\n');
        }
        out
    }
}

/// Why a snapshot (or part of it) stopped being trustworthy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InvalidationCause {
    Ax(AxNotification),
    /// Nodes of the page were added or removed.
    CdpDocumentUpdated,
    /// Another page, or a new document in its place.
    CdpNavigated,
    Manual,
}

impl InvalidationCause {
    /// Whether a fresh look can show that the change does not matter. Not
    /// for another page: its elements may look and be numbered the same.
    fn may_not_matter(&self) -> bool {
        matches!(self, Self::Ax(_) | Self::CdpDocumentUpdated)
    }
}

/// What a fresh look says of the changes since the snapshot
/// ([`SnapshotRegistry::reaffirm`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reaffirmed {
    /// They touched nothing one would act on: the tokens are good again.
    Same,
    /// The screen is not what it was: the voided tokens stay void.
    Changed,
    /// There was another change during the look, so it says nothing.
    TooEarly,
}

/// A fresh look at the screen of a snapshot, for
/// [`SnapshotRegistry::reaffirm`].
struct Look<'a> {
    snap: &'a Snapshot,
    seen: Vec<(ElementSource, &'a RawElement)>,
    /// What each of `seen` is in.
    parent: Vec<Option<usize>>,
    /// Which of `seen` each element of the snapshot is, if it is there.
    is: Vec<Option<usize>>,
}

impl<'a> Look<'a> {
    /// An element is still there if one, and only one, is the same object
    /// with the same role and name. The object alone would not do: in a row
    /// of Contacts on a Mac, the field, its label and its button go by one
    /// identity. With `typed`, a text or its field may be another object, if
    /// it is the only one of its name that is not accounted for.
    fn of(snap: &'a Snapshot, parts: &'a [RawSnapshot], typed: bool) -> Self {
        let mut seen: Vec<(ElementSource, &RawElement)> = Vec::new();
        let mut parent = Vec::new();
        for p in parts {
            let first = seen.len();
            seen.extend(p.elements.iter().map(|e| (p.source, e)));
            parent.extend(p.elements.iter().map(|e| Some(first + e.parent? as usize)));
        }
        let only = |its: Vec<usize>| its.first().copied().filter(|_| its.len() == 1);
        let mut at: HashMap<(ElementSource, u64), Vec<usize>> = HashMap::new();
        for (n, (source, e)) in seen.iter().enumerate() {
            at.entry((*source, e.identity)).or_default().push(n);
        }
        let object = |e: &Element| {
            let title = matches!(e.role, Role::Window | Role::Application);
            let name = label_key(&e.label);
            // Firefox says what a page is called only after what is in it.
            let title = title || e.role == Role::WebArea && name.is_empty();
            let mut its = at.get(&(e.source, e.identity))?.clone();
            its.retain(|n| {
                let now = seen[*n].1;
                now.role == e.role && (title || label_key(&now.label) == name)
            });
            only(its)
        };
        let mut is: Vec<Option<usize>> = snap.elements.iter().map(object).collect();
        if typed {
            let is_text = |role: &Role| role.is_text_input() || *role == Role::StaticText;
            let known: HashSet<usize> = is.iter().flatten().copied().collect();
            let mut anew: HashMap<(ElementSource, &Role, String), Vec<usize>> = HashMap::new();
            for (n, (source, e)) in seen.iter().enumerate() {
                if is_text(&e.role) && !known.contains(&n) {
                    let name = (*source, &e.role, label_key(&e.label));
                    anew.entry(name).or_default().push(n);
                }
            }
            for (e, is) in snap.elements.iter().zip(&mut is) {
                if is.is_none() && is_text(&e.role) && !e.label.trim().is_empty() {
                    let its = anew.get(&(e.source, &e.role, label_key(&e.label)));
                    *is = its.cloned().and_then(only);
                }
            }
        }
        Self {
            snap,
            seen,
            parent,
            is,
        }
    }

    /// Is the element at `i` what it was, where it was, in the same things,
    /// with the same names beside it? Then it is this one of `seen`. What is
    /// beside a calculator's key does not matter: on macOS 15, "All Clear"
    /// is "Delete" while there is a digit to take back.
    fn untouched(&self, i: usize) -> Option<usize> {
        let all = &self.snap.elements;
        let in_place = |k: usize| {
            let n = self.is[k]?;
            let now = self.seen[n].1.frame;
            now.approx_eq(&all[k].frame, SAME_PLACE).then_some(n)
        };
        let n = in_place(i)?;
        let was = Around::of(
            i,
            all.len(),
            |k| Some(all[k].parent? as usize),
            |k| !all[k].label.trim().is_empty(),
        )?;
        let now = Around::of(
            n,
            self.seen.len(),
            |k| self.parent[k],
            |k| !self.seen[k].1.label.trim().is_empty(),
        )?;
        let still = |of: &[usize]| of.iter().map(|k| self.is[*k]).collect::<Option<Vec<_>>>();
        if still(&was.within)? != now.within {
            return None;
        }
        if self.snap.is_key(&all[i]) {
            return Some(n);
        }
        let mut beside: Vec<usize> = was
            .beside
            .iter()
            .map(|k| in_place(*k))
            .collect::<Option<_>>()?;
        beside.sort_unstable();
        (beside == now.beside).then_some(n)
    }

    /// Did text that grew push the element at `i`, which is gone, out of
    /// sight? Then what came before it went down, and it would be below all
    /// that did.
    fn pushed_out(&self, i: usize) -> bool {
        let all = &self.snap.elements;
        let gone = &all[i];
        let down = |k: usize| Some(self.seen[self.is[k]?].1.frame.y - all[k].frame.y);
        let mut before = (0..i).rev().filter(|k| all[*k].source == gone.source);
        let Some(by) = before.find_map(down).filter(|by| *by > SAME_PLACE) else {
            return false;
        };
        let middle = gone.frame.center().y + by;
        let around: Vec<usize> =
            std::iter::successors(Some(i), |k| all[*k].parent.map(|p| p as usize))
                .take(all.len())
                .collect();
        all.iter().enumerate().all(|(k, e)| {
            let Some(n) = self.is[k] else { return true };
            let went = down(k).is_some_and(|by| by > SAME_PLACE);
            !went
                || e.source != gone.source
                || e.label.trim().is_empty()
                || around.contains(&k)
                || k < i && self.seen[n].1.frame.max_y() <= middle
        })
    }
}

/// What is around an element.
struct Around {
    /// What it is in: the innermost first, and the window last.
    within: Vec<usize>,
    /// All that has a name in the innermost of these that has anything with
    /// a name but the element and what is in it.
    beside: Vec<usize>,
}

impl Around {
    /// Of the element at `i`, one of `len`. `None` if nothing beside it has a
    /// name. Whatever an element is in comes before it.
    fn of(
        i: usize,
        len: usize,
        parent: impl Fn(usize) -> Option<usize>,
        named: impl Fn(usize) -> bool,
    ) -> Option<Self> {
        let up = |k: usize| parent(k).filter(|p| *p < k);
        let within: Vec<usize> = std::iter::successors(up(i), |k| up(*k)).collect();
        // The innermost of these, or the element, that each one is in.
        let mut joins: Vec<Option<usize>> = Vec::with_capacity(len);
        for k in 0..len {
            let on_the_way = k == i || within.contains(&k);
            joins.push(if on_the_way {
                Some(k)
            } else {
                up(k).and_then(|p| joins[p])
            });
        }
        let others = || (0..len).filter(|k| joins[*k] != Some(*k) && named(*k));
        let near = others()
            .filter_map(|k| joins[k])
            .filter(|j| *j != i)
            .max()?;
        let beside = others().filter(|k| joins[*k] >= Some(near)).collect();
        Some(Self { within, beside })
    }
}

/// What a snapshot and a fresh look both have of an element.
struct Item<'a> {
    role: &'a Role,
    label: &'a str,
    frame: Rect,
    identity: u64,
    parent: Option<usize>,
}

impl<'a> From<&'a Element> for Item<'a> {
    fn from(e: &'a Element) -> Self {
        Self {
            role: &e.role,
            label: &e.label,
            frame: e.frame,
            identity: e.identity,
            parent: e.parent.map(|p| p as usize),
        }
    }
}

impl<'a> From<&'a RawElement> for Item<'a> {
    fn from(e: &'a RawElement) -> Self {
        Self {
            role: &e.role,
            label: &e.label,
            frame: e.frame,
            identity: e.identity,
            parent: e.parent.map(|p| p as usize),
        }
    }
}

/// Where something is in its page, or else in its window, by the names of what
/// is around it there.
struct Spot {
    /// That page or window.
    top: Option<u64>,
    /// What it is in there, if that has a name: the innermost first.
    within: Vec<(Role, String)>,
    /// The last heading before it.
    under: Option<String>,
    /// The next controls with a name before it and after it.
    beside: [Option<(Role, String)>; 2],
    at: Point,
}

impl Spot {
    fn of(all: &[Item<'_>], i: usize) -> Self {
        let up = |k: usize| all[k].parent.filter(|p| *p < k);
        let around = |k: usize| std::iter::successors(up(k), |k| up(*k));
        let top_of = |k: usize| {
            let first = |is: fn(&Role) -> bool| around(k).find(|k| is(all[*k].role));
            first(|r| *r == Role::WebArea).or_else(|| first(is_a_window))
        };
        let top = top_of(i);
        let named = |k: usize| {
            let name = label_key(all[k].label);
            (!name.is_empty()).then(|| (all[k].role.clone(), name))
        };
        let control = |k: &usize| takes_clicks(all[*k].role) && top_of(*k) == top;
        let in_it = |k: &usize| around(*k).any(|k| k == i);
        let heads = |k: &usize| *all[*k].role == Role::Heading && top_of(*k) == top;
        let after = (i + 1..all.len()).filter(|k| control(k) && !in_it(k));
        Self {
            top: top.map(|k| all[k].identity),
            within: around(i)
                .take_while(|k| Some(*k) != top)
                .filter_map(named)
                .collect(),
            under: (0..i).rev().filter(heads).find_map(named).map(|(_, n)| n),
            beside: [
                (0..i).rev().filter(control).find_map(named),
                after.into_iter().find_map(named),
            ],
            at: all[i].frame.center(),
        }
    }

    /// May what was here be what is at `now`, if its page moved it? It is in the
    /// same parts of that, and under the same heading, as far as that is in sight.
    /// If it is another object (`anew`), there may be another one of its name
    /// further down: then it is also between the same two controls, and near.
    fn goes_on_at(&self, now: &Self, anew: bool) -> bool {
        let under = match (&self.under, &now.under) {
            (Some(was), Some(is)) => was == is,
            (None, None) => true,
            _ => !anew,
        };
        let near = || self.at.distance(now.at) <= NEAR && self.beside == now.beside;
        self.top == now.top && self.within == now.within && under && (!anew || near())
    }
}

/// What a UI change invalidates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InvalidationScope {
    /// Everything in the current snapshot.
    All,
    /// Every element from one source.
    Source(ElementSource),
    /// Elements with this identity; with `subtree`, their descendants too.
    Identity {
        source: ElementSource,
        identity: u64,
        subtree: bool,
    },
}

#[derive(Debug, Error, Clone, PartialEq)]
pub enum TokenError {
    #[error("no snapshot has been taken yet")]
    NoSnapshot,
    #[error("token {token} is stale (current generation is {current})")]
    Stale { token: ElementToken, current: u64 },
    #[error("token {token} is from a generation that was never issued (current {current})")]
    FromFuture { token: ElementToken, current: u64 },
    #[error("token {token} has no element (snapshot has {len})")]
    UnknownIndex { token: ElementToken, len: usize },
    #[error("token {token} was invalidated by a UI change ({cause:?})")]
    Invalidated {
        token: ElementToken,
        cause: InvalidationCause,
    },
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum RegistryError {
    #[error("snapshot generation counter exhausted")]
    GenerationExhausted,
    #[error("snapshot has {0} elements; the limit is {1}")]
    TooManyElements(usize, usize),
    #[error("element {child} names parent {parent}, which is not an earlier element")]
    BadParent { child: usize, parent: u32 },
}

/// A token that resolved against the current snapshot.
#[derive(Clone, Debug, PartialEq)]
pub struct Resolved {
    pub element: Element,
    pub handle: NativeHandle,
    pub app: AppContext,
}

/// How far (in points) an element may be from where it was and count as in
/// the same place.
const SAME_PLACE: f64 = 2.0;

/// What a page makes anew while it is filled in is not further from where it was:
/// a line or two come or go above it.
const NEAR: f64 = 150.0;

/// Hard cap on elements per snapshot (keeps observation and diffing bounded).
pub const MAX_ELEMENTS: usize = 20_000;

/// Owns the current generation and its element table.
#[derive(Debug, Default)]
pub struct SnapshotRegistry {
    generation: u64,
    current: Option<Arc<Snapshot>>,
    previous: Option<Arc<Snapshot>>,
    handles: Vec<NativeHandle>,
    children: Vec<Vec<u32>>,
    by_identity: HashMap<(ElementSource, u64), Vec<u32>>,
    invalid_all: Option<InvalidationCause>,
    invalid: HashMap<u32, InvalidationCause>,
    /// How often something was voided.
    changes: u64,
}

impl SnapshotRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Current generation (0 = nothing installed yet).
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn current(&self) -> Option<Arc<Snapshot>> {
        self.current.clone()
    }

    /// True if no snapshot exists or the current one was invalidated wholesale.
    pub fn needs_refresh(&self) -> bool {
        self.current.is_none() || self.invalid_all.is_some()
    }

    /// Install a new observation (one or more source parts) as the next
    /// generation. All earlier tokens become stale.
    pub fn install(&mut self, parts: Vec<RawSnapshot>) -> Result<Arc<Snapshot>, RegistryError> {
        let total: usize = parts.iter().map(|p| p.elements.len()).sum();
        if total > MAX_ELEMENTS {
            return Err(RegistryError::TooManyElements(total, MAX_ELEMENTS));
        }
        let generation = self
            .generation
            .checked_add(1)
            .ok_or(RegistryError::GenerationExhausted)?;

        let mut elements = Vec::with_capacity(total);
        let mut handles = Vec::with_capacity(total);
        let mut apps = Vec::with_capacity(parts.len());
        for part in parts {
            let base = elements.len() as u32;
            apps.push((part.source, part.app));
            for (i, raw) in part.elements.into_iter().enumerate() {
                let parent = match raw.parent {
                    Some(p) if (p as usize) < i => Some(base + p),
                    Some(p) => {
                        return Err(RegistryError::BadParent {
                            child: i,
                            parent: p,
                        });
                    }
                    None => None,
                };
                let secure = raw.secure || raw.role == Role::SecureTextField;
                let index = base + i as u32;
                elements.push(Element {
                    token: ElementToken::new(generation, index),
                    source: part.source,
                    role: raw.role,
                    label: raw.label,
                    // Code-enforced redaction: never keep secure values.
                    value: if secure { None } else { raw.value },
                    frame: raw.frame,
                    enabled: raw.enabled,
                    focused: raw.focused,
                    selected: raw.selected,
                    secure,
                    parent,
                    identity: raw.identity,
                });
                handles.push(raw.handle);
            }
        }

        let mut children = vec![Vec::new(); elements.len()];
        let mut by_identity: HashMap<(ElementSource, u64), Vec<u32>> = HashMap::new();
        for e in &elements {
            if let Some(p) = e.parent {
                children[p as usize].push(e.token.index);
            }
            by_identity
                .entry((e.source, e.identity))
                .or_default()
                .push(e.token.index);
        }

        let snap = Arc::new(Snapshot {
            generation,
            apps,
            elements,
        });
        self.generation = generation;
        self.previous = self.current.replace(snap.clone());
        self.handles = handles;
        self.children = children;
        self.by_identity = by_identity;
        self.invalid_all = None;
        self.invalid.clear();
        Ok(snap)
    }

    /// Resolve a token against the current generation.
    pub fn resolve(&self, token: ElementToken) -> Result<Resolved, TokenError> {
        let snap = self.current.as_ref().ok_or(TokenError::NoSnapshot)?;
        if token.generation < self.generation {
            return Err(TokenError::Stale {
                token,
                current: self.generation,
            });
        }
        if token.generation > self.generation {
            return Err(TokenError::FromFuture {
                token,
                current: self.generation,
            });
        }
        let element = snap.get(token.index).ok_or(TokenError::UnknownIndex {
            token,
            len: snap.elements.len(),
        })?;
        if let Some(cause) = &self.invalid_all {
            return Err(TokenError::Invalidated {
                token,
                cause: cause.clone(),
            });
        }
        if let Some(cause) = self.invalid.get(&token.index) {
            return Err(TokenError::Invalidated {
                token,
                cause: cause.clone(),
            });
        }
        let app = snap.app_for(element.source).cloned().unwrap_or_default();
        Ok(Resolved {
            element: element.clone(),
            handle: self.handles[token.index as usize],
            app,
        })
    }

    /// The handle of an element of the current snapshot, whether or not its
    /// ref still holds.
    pub fn handle_of(&self, e: &Element) -> Option<NativeHandle> {
        self.handles.get(e.token.index as usize).copied()
    }

    /// Mark (part of) the current snapshot untrustworthy. Returns how many
    /// elements became invalid.
    pub fn invalidate(&mut self, scope: InvalidationScope, cause: InvalidationCause) -> usize {
        let Some(snap) = self.current.clone() else {
            return 0;
        };
        self.changes += 1;
        match scope {
            InvalidationScope::All => {
                let n = snap.elements.len() - self.invalid.len();
                if self.invalid_all.is_none() {
                    self.invalid_all = Some(cause);
                }
                n
            }
            InvalidationScope::Source(source) => {
                let of = |e: &&Element| e.source == source;
                let hit: Vec<u32> = snap
                    .elements
                    .iter()
                    .filter(of)
                    .map(|e| e.token.index)
                    .collect();
                hit.into_iter().filter(|i| self.void(*i, &cause)).count()
            }
            InvalidationScope::Identity {
                source,
                identity,
                subtree,
            } => {
                let Some(roots) = self.by_identity.get(&(source, identity)).cloned() else {
                    return 0;
                };
                let mut n = 0;
                let mut queue: VecDeque<u32> = roots.into();
                let mut seen = HashSet::new();
                while let Some(i) = queue.pop_front() {
                    if !seen.insert(i) {
                        continue;
                    }
                    if self.void(i, &cause) {
                        n += 1;
                    }
                    if subtree {
                        queue.extend(self.children[i as usize].iter().copied());
                    }
                }
                n
            }
        }
    }

    /// Mark one element invalid; whether it was valid. A cause that no
    /// look can take back is not replaced by one that can.
    fn void(&mut self, index: u32, cause: &InvalidationCause) -> bool {
        match self.invalid.entry(index) {
            Entry::Vacant(e) => {
                e.insert(cause.clone());
                true
            }
            Entry::Occupied(mut e) => {
                if e.get().may_not_matter() {
                    e.insert(cause.clone());
                }
                false
            }
        }
    }

    /// Is there a window, a dialog or a menu that was not there? What a field
    /// offers while somebody types in it ([`in_offers`]) is none of these.
    fn came_up(&self, snap: &Snapshot, parts: &[RawSnapshot]) -> bool {
        let comes_up = |e: &RawElement| e.role == Role::MenuItem || is_layer(&e.role);
        let new = |p: &RawSnapshot, e: &RawElement| {
            let was = self.by_identity.get(&(p.source, e.identity));
            let is_it = |i: &u32| snap.elements[*i as usize].role == e.role;
            !was.is_some_and(|its| its.iter().any(is_it))
        };
        let has_the_keys = |e: &RawElement| e.focused && e.role.is_text_input();
        parts.iter().any(|p| {
            let offered = match p.elements.iter().any(has_the_keys) {
                true => in_offers(&p.elements),
                false => vec![false; p.elements.len()],
            };
            let up = |(i, e): (usize, &RawElement)| {
                comes_up(e) && new(p, e) && !offered[i] && !in_closed_menu(&p.elements, i)
            };
            p.elements.iter().enumerate().any(up)
        })
    }

    /// One element, with its handle, on a screen that [`Self::reaffirm`]
    /// says is not what it was, by the same look (`parts`): if it is the same
    /// object with the same role and name in the same place, and so is all
    /// that has a name beside it, in the same things, and no window, dialog
    /// or menu came up. That is good for one step. Its token stays void.
    pub fn untouched(
        &self,
        token: ElementToken,
        parts: &[RawSnapshot],
    ) -> Option<(Element, NativeHandle)> {
        let (e, _) = self.voided(token)?;
        let snap = self.current.as_deref()?;
        if self.came_up(snap, parts) {
            return None;
        }
        let look = Look::of(snap, parts, false);
        let n = look.untouched(token.index as usize)?;
        Some((e, look.seen[n].1.handle))
    }

    /// Was the element of `token`, which is not where it was, only pushed there
    /// with the rest of its web page? That goes on loading while nobody touches
    /// it, or shows a banner. By a fresh look (`parts`), all that has a name in
    /// the page is the same object with the same role and name then, in the same
    /// order, and no window, dialog or menu came up. What the look does not have
    /// may be out of sight by now, or gone: that is returned, and is still to be
    /// found out.
    pub fn pushed_along(
        &self,
        token: ElementToken,
        parts: &[RawSnapshot],
    ) -> Option<Vec<(Element, NativeHandle)>> {
        self.known(token)?;
        let snap = self.current.as_deref()?;
        let all = &snap.elements;
        let page_of = |i: usize| {
            let up = |k: usize| all[k].parent.map(|p| p as usize).filter(|p| *p < k);
            std::iter::successors(up(i), |k| up(*k)).find(|k| all[*k].role == Role::WebArea)
        };
        let page = Some(page_of(token.index as usize)?);
        if self.came_up(snap, parts) {
            return None;
        }
        let look = Look::of(snap, parts, false);
        let offered = in_offers(all);
        let (mut last, mut unseen) = (None, Vec::new());
        for (i, e) in all.iter().enumerate() {
            let named = !e.label.trim().is_empty() && !offered[i] && !is_placeholder(all, i);
            if !named || page_of(i) != page {
                continue;
            }
            match look.is[i] {
                Some(n) if last.is_some_and(|before| before >= n) => return None,
                Some(n) => last = Some(n),
                None => unseen.push((e.clone(), self.handle_of(e)?)),
            }
        }
        Some(unseen)
    }

    /// The element of `token`, and what a fresh look (`parts`) has for it, once a
    /// step has filled in something else: a page may have moved it then, or made
    /// it anew. It is the only one of its role and name in both, in the same page
    /// or window, at the same address and in the same place there
    /// ([`Spot::goes_on_at`]), and no window, dialog or menu came up. If it is
    /// another object, the one that was meant may still be there, and out of
    /// sight: that is to be found out.
    pub fn moved_or_anew<'a>(
        &self,
        token: ElementToken,
        parts: &'a [RawSnapshot],
    ) -> Option<(Element, &'a RawElement)> {
        let (e, _) = self.known(token)?;
        let snap = self.current.as_deref()?;
        let name = label_key(&e.label);
        if name.is_empty() || self.came_up(snap, parts) {
            return None;
        }
        let is_it = |source: ElementSource, role: &Role, label: &str| {
            source == e.source && *role == e.role && label_key(label) == name
        };
        let was = snap.elements.iter();
        let was = was.filter(|x| is_it(x.source, &x.role, &x.label));
        let mut is = parts.iter().flat_map(|p| {
            let all = p.elements.iter().enumerate();
            all.filter(|(_, x)| is_it(p.source, &x.role, &x.label))
                .map(move |(i, _)| (p, i))
        });
        let (p, i) = is.next()?;
        if was.count() != 1 || is.next().is_some() {
            return None;
        }
        let here = |(source, a): &(ElementSource, AppContext)| {
            *source == p.source && a.pid == p.app.pid && a.url == p.app.url
        };
        let was: Vec<Item<'_>> = snap.elements.iter().map(Item::from).collect();
        let is: Vec<Item<'_>> = p.elements.iter().map(Item::from).collect();
        let now = &p.elements[i];
        let anew = now.identity == 0 || now.identity != e.identity;
        let was = Spot::of(&was, token.index as usize);
        let goes_on = was.goes_on_at(&Spot::of(&is, i), anew);
        (snap.apps.iter().any(here) && goes_on).then_some((e, now))
    }

    /// An element as the current snapshot has it, if its token is void by
    /// now, and the error that says so. Not one of another page.
    pub fn voided(&self, token: ElementToken) -> Option<(Element, TokenError)> {
        let void = self.resolve(token).err()?;
        let TokenError::Invalidated { cause, .. } = &void else {
            return None;
        };
        if self.invalid_all.is_some() || !cause.may_not_matter() {
            return None;
        }
        let e = self.current.as_deref()?.get(token.index)?.clone();
        Some((e, void))
    }

    /// An element as the current snapshot has it, with its handle, whether its
    /// ref holds or not. Not one of another page.
    pub fn known(&self, token: ElementToken) -> Option<(Element, NativeHandle)> {
        let e = match self.resolve(token) {
            Ok(r) => r.element,
            Err(_) => self.voided(token)?.0,
        };
        let handle = self.handle_of(&e)?;
        Some((e, handle))
    }

    /// How often something was voided so far, for [`Self::reaffirm`].
    pub fn changes(&self) -> u64 {
        self.changes
    }

    /// Make voided tokens good again if a fresh look (`parts`) shows that
    /// nothing changed that one would act on. That is so if every element
    /// with a name is still there (the same object, with the same role and
    /// name, in the same place) and no window, dialog or menu came up. A
    /// tooltip or a field's “clear” button that is new, what a field holds,
    /// and a window's title do not matter. Nor does what a field offers, if it
    /// comes, goes or moves, nor do the commands of closed menus, which `parts`
    /// need not have: they are read again when one is pressed. `changes` is
    /// [`Self::changes`] from before the look.
    ///
    /// `typed`: deskmage has put text in a field since the snapshot, and a
    /// field that grows pushes aside what is next to it. Then places may be
    /// other ones too, if all that has a name is still in the same order,
    /// and what was at the bottom may be out of sight. A text or its field
    /// may also be another object: some apps make them anew when the cursor
    /// comes or goes. The snapshot takes on what is new.
    pub fn reaffirm(&mut self, parts: &[RawSnapshot], changes: u64, typed: bool) -> Reaffirmed {
        if self.changes != changes {
            return Reaffirmed::TooEarly;
        }
        let Some(snap) = self.current.clone().filter(|_| self.invalid_all.is_none()) else {
            return Reaffirmed::Changed;
        };
        if self.came_up(&snap, parts) {
            return Reaffirmed::Changed;
        }
        let look = Look::of(&snap, parts, typed);
        let mut good = Vec::new();
        let mut moved = Vec::new();
        let mut fresh = Vec::new();
        let mut last: HashMap<ElementSource, usize> = HashMap::new();
        let offered = in_offers(&snap.elements);
        for (i, e) in snap.elements.iter().enumerate() {
            if in_closed_menu(&snap.elements, i) {
                good.push(e.token.index);
                continue;
            }
            let named = !e.label.trim().is_empty() && !offered[i];
            let Some(n) = look.is[i] else {
                let hint = is_placeholder(&snap.elements, i);
                if named && !hint && !(typed && look.pushed_out(i)) {
                    return Reaffirmed::Changed;
                }
                continue;
            };
            let now = look.seen[n].1;
            if !now.frame.approx_eq(&e.frame, SAME_PLACE) {
                if typed {
                    moved.push((i, now.frame));
                } else if named {
                    return Reaffirmed::Changed;
                } else {
                    continue;
                }
            }
            if typed && last.insert(e.source, n).is_some_and(|before| before >= n) {
                return Reaffirmed::Changed;
            }
            good.push(e.token.index);
            fresh.push((i, now));
        }
        // A look may end the handles of those before it.
        for (i, n) in &fresh {
            self.handles[*i] = n.handle;
        }
        fresh.retain(|(i, n)| snap.elements[*i].identity != n.identity);
        if !(moved.is_empty() && fresh.is_empty())
            && let Some(current) = &mut self.current
        {
            let current = Arc::make_mut(current);
            for (i, frame) in moved {
                current.elements[i].frame = frame;
            }
            for (i, n) in fresh {
                let e = &mut current.elements[i];
                let was = std::mem::replace(&mut e.identity, n.identity);
                if let Some(its) = self.by_identity.get_mut(&(e.source, was)) {
                    its.retain(|at| *at != i as u32);
                }
                let its = self.by_identity.entry((e.source, n.identity)).or_default();
                its.push(i as u32);
            }
        }
        for i in good {
            if self
                .invalid
                .get(&i)
                .is_some_and(InvalidationCause::may_not_matter)
            {
                self.invalid.remove(&i);
            }
        }
        Reaffirmed::Same
    }

    /// Valid elements of the current snapshot whose normalized label matches
    /// `label` (exactly, or as a whole-word substring when `exact` is false),
    /// optionally restricted to `role`.
    pub fn find_by_label(
        &self,
        label: &str,
        role: Option<&Role>,
        exact: bool,
    ) -> Vec<ElementToken> {
        let Some(snap) = &self.current else {
            return Vec::new();
        };
        if self.invalid_all.is_some() {
            return Vec::new();
        }
        let want = label_key(label);
        if want.is_empty() {
            return Vec::new();
        }
        snap.elements
            .iter()
            .filter(|e| !self.invalid.contains_key(&e.token.index))
            .filter(|e| role.is_none_or(|r| *r == e.role))
            .filter(|e| label_matches(&label_key(&e.label), &want, exact))
            .map(|e| e.token)
            .collect()
    }
}

/// Is this what an empty field shows of what it is for? That is gone once
/// there is something in it.
fn is_placeholder(all: &[Element], i: usize) -> bool {
    let within = std::iter::successors(all[i].parent, |p| all[*p as usize].parent);
    let mut within = within.map(|p| &all[p as usize]);
    let empty = |e: &Element| e.value.as_deref().is_none_or(|v| v.trim().is_empty());
    all[i].role == Role::StaticText && within.any(|e| e.role.is_text_input() && empty(e))
}

/// Whole-word label match on normalized strings.
pub fn label_matches(have: &str, want: &str, exact: bool) -> bool {
    if exact || have.len() == want.len() {
        return have == want;
    }
    if want.len() > have.len() {
        return false;
    }
    // Whole-word containment: `want` must start and end on word boundaries.
    let hw: Vec<&str> = have.split(' ').collect();
    let ww: Vec<&str> = want.split(' ').collect();
    hw.windows(ww.len()).any(|w| w == ww.as_slice())
}

/// Bit flags describing what changed about an element between snapshots.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedFields(pub u8);

impl ChangedFields {
    pub const ROLE: u8 = 1;
    pub const LABEL: u8 = 2;
    pub const VALUE: u8 = 4;
    pub const FRAME: u8 = 8;
    pub const ENABLED: u8 = 16;
    pub const FOCUSED: u8 = 32;
    pub const SELECTED: u8 = 64;

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ElementChange {
    pub index: u32,
    pub previous_index: u32,
    pub fields: ChangedFields,
}

/// Incremental difference between two snapshots: what a planner needs to see
/// instead of the whole tree.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SnapshotDelta {
    pub from_gen: u64,
    pub to_gen: u64,
    /// Indices (in `to`) of elements that did not exist before.
    pub added: Vec<u32>,
    /// Indices (in `from`) of elements that disappeared.
    pub removed: Vec<u32>,
    pub changed: Vec<ElementChange>,
}

impl SnapshotDelta {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && self.changed.is_empty()
    }
}

/// Diff two snapshots by `(source, identity)`. Duplicate identities are
/// matched in order of appearance.
pub fn diff(from: &Snapshot, to: &Snapshot) -> SnapshotDelta {
    let mut pool: HashMap<(ElementSource, u64), VecDeque<u32>> = HashMap::new();
    for e in &from.elements {
        pool.entry((e.source, e.identity))
            .or_default()
            .push_back(e.token.index);
    }
    let mut delta = SnapshotDelta {
        from_gen: from.generation,
        to_gen: to.generation,
        ..Default::default()
    };
    let mut matched = HashSet::new();
    for e in &to.elements {
        match pool
            .get_mut(&(e.source, e.identity))
            .and_then(VecDeque::pop_front)
        {
            Some(pi) => {
                matched.insert(pi);
                let p = &from.elements[pi as usize];
                let mut f = 0u8;
                if p.role != e.role {
                    f |= ChangedFields::ROLE;
                }
                if p.label != e.label {
                    f |= ChangedFields::LABEL;
                }
                if p.value != e.value {
                    f |= ChangedFields::VALUE;
                }
                if !p.frame.approx_eq(&e.frame, 0.5) {
                    f |= ChangedFields::FRAME;
                }
                if p.enabled != e.enabled {
                    f |= ChangedFields::ENABLED;
                }
                if p.focused != e.focused {
                    f |= ChangedFields::FOCUSED;
                }
                if p.selected != e.selected {
                    f |= ChangedFields::SELECTED;
                }
                if f != 0 {
                    delta.changed.push(ElementChange {
                        index: e.token.index,
                        previous_index: pi,
                        fields: ChangedFields(f),
                    });
                }
            }
            None => delta.added.push(e.token.index),
        }
    }
    delta.removed = (0..from.elements.len() as u32)
        .filter(|i| !matched.contains(i))
        .collect();
    delta
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn raw(id: u64, role: Role, label: &str, parent: Option<u32>) -> RawElement {
        RawElement {
            handle: NativeHandle(id),
            identity: id,
            role,
            label: label.into(),
            value: None,
            frame: Rect::new(id as f64 * 10.0, 0.0, 10.0, 10.0),
            enabled: true,
            focused: false,
            selected: false,
            secure: false,
            parent,
        }
    }

    fn part(elements: Vec<RawElement>) -> RawSnapshot {
        RawSnapshot {
            source: ElementSource::Sim,
            app: AppContext::default(),
            elements,
        }
    }

    #[test]
    fn resolve_requires_current_generation() {
        let mut reg = SnapshotRegistry::new();
        assert_eq!(
            reg.resolve(ElementToken::new(1, 0)),
            Err(TokenError::NoSnapshot)
        );
        let s1 = reg
            .install(vec![part(vec![raw(1, Role::Button, "OK", None)])])
            .unwrap();
        assert_eq!(s1.generation, 1);
        assert!(reg.resolve(ElementToken::new(1, 0)).is_ok());
        assert!(matches!(
            reg.resolve(ElementToken::new(1, 5)),
            Err(TokenError::UnknownIndex { .. })
        ));
        assert!(matches!(
            reg.resolve(ElementToken::new(9, 0)),
            Err(TokenError::FromFuture { .. })
        ));
        reg.install(vec![part(vec![raw(1, Role::Button, "OK", None)])])
            .unwrap();
        assert!(matches!(
            reg.resolve(ElementToken::new(1, 0)),
            Err(TokenError::Stale { .. })
        ));
        assert!(reg.resolve(ElementToken::new(2, 0)).is_ok());
    }

    #[test]
    fn a_button_that_shows_a_symbol_is_found_by_it() {
        let mut reg = SnapshotRegistry::new();
        reg.install(vec![part(vec![
            raw(1, Role::Button, "", None),
            raw(2, Role::Button, "+", None),
            raw(3, Role::Button, "\u{2212}", None),
            raw(4, Role::Button, "2 + 3", None),
        ])])
        .unwrap();
        let at = |i| vec![ElementToken::new(1, i)];
        assert_eq!(reg.find_by_label("+", None, false), at(1));
        assert_eq!(reg.find_by_label("-", None, false), at(2));
        assert_eq!(reg.find_by_label("=", None, false), []);
        assert_eq!(reg.find_by_label(" ", None, false), []);
    }

    #[test]
    fn subtree_invalidation_spares_siblings() {
        let mut reg = SnapshotRegistry::new();
        reg.install(vec![part(vec![
            raw(10, Role::Window, "w", None),
            raw(11, Role::Group, "toolbar", Some(0)),
            raw(12, Role::Button, "Back", Some(1)),
            raw(13, Role::Button, "Send", Some(0)),
        ])])
        .unwrap();
        let n = reg.invalidate(
            InvalidationScope::Identity {
                source: ElementSource::Sim,
                identity: 11,
                subtree: true,
            },
            InvalidationCause::Ax(AxNotification::Moved),
        );
        assert_eq!(n, 2);
        assert!(matches!(
            reg.resolve(ElementToken::new(1, 2)),
            Err(TokenError::Invalidated { .. })
        ));
        assert!(reg.resolve(ElementToken::new(1, 3)).is_ok());
        reg.invalidate(InvalidationScope::All, InvalidationCause::Manual);
        assert!(reg.needs_refresh());
        assert!(matches!(
            reg.resolve(ElementToken::new(1, 3)),
            Err(TokenError::Invalidated { .. })
        ));
    }

    /// A form with one field, two buttons and a nameless picture.
    fn form() -> Vec<RawElement> {
        vec![
            raw(10, Role::Window, "New note", None),
            raw(11, Role::TextField, "Title", Some(0)),
            raw(12, Role::Button, "Save", Some(0)),
            raw(13, Role::Button, "Cancel", Some(0)),
            raw(14, Role::Image, "", Some(0)),
        ]
    }

    /// A registry with [`form`], voided by `cause`.
    fn voided(cause: InvalidationCause) -> SnapshotRegistry {
        let mut reg = SnapshotRegistry::new();
        reg.install(vec![part(form())]).unwrap();
        let all = InvalidationScope::Source(ElementSource::Sim);
        assert_eq!(reg.invalidate(all, cause), 5);
        reg
    }

    const CREATED: InvalidationCause = InvalidationCause::Ax(AxNotification::Created);

    /// What a browser offers below the field that has the focus.
    fn offer(now: &mut Vec<RawElement>) {
        let at = now.len() as u32;
        now.push(raw(30, Role::Window, "", None));
        now.push(raw(31, Role::List, "Autofill", Some(at)));
        now.push(raw(32, Role::Group, "", Some(at + 1)));
        now.push(raw(33, Role::Row, "Groceries", Some(at + 2)));
    }

    #[test]
    fn what_a_field_offers_changes_nothing() {
        let save = ElementToken::new(1, 2);
        // It comes, and the field has the focus. Else it may be anything.
        for typing in [true, false] {
            for typed in [true, false] {
                let mut now = form();
                now[1].focused = typing;
                offer(&mut now);
                let look = [part(now)];
                let mut reg = voided(CREATED);
                let n = reg.changes();
                let same = reg.reaffirm(&look, n, typed) == Reaffirmed::Same;
                assert_eq!(same, typing);
                assert_eq!(reg.resolve(save).is_ok(), typing);
                assert_eq!(reg.came_up(&reg.current().unwrap(), &look), !typing);
            }
        }
        // It goes, and its entries with it.
        for typed in [true, false] {
            let mut was = form();
            offer(&mut was);
            let mut reg = SnapshotRegistry::new();
            reg.install(vec![part(was)]).unwrap();
            let all = InvalidationScope::Source(ElementSource::Sim);
            assert_eq!(reg.invalidate(all, CREATED), 9);
            let n = reg.changes();
            assert_eq!(reg.reaffirm(&[part(form())], n, typed), Reaffirmed::Same);
            assert!(reg.resolve(save).is_ok());
            assert!(reg.resolve(ElementToken::new(1, 8)).is_err());
        }
    }

    #[test]
    fn refs_are_good_again_if_nothing_one_would_act_on_changed() {
        let mut now = form();
        now[0].label = "New note — edited".into();
        now[1].value = Some("Groceries".into());
        now[1].focused = true;
        now[2].enabled = false;
        now.push(raw(20, Role::StaticText, "Saves the note", Some(0)));
        now.push(raw(21, Role::Button, "Clear", Some(1)));
        let mut reg = voided(CREATED);
        let at = |i| ElementToken::new(1, i);
        assert!(reg.resolve(at(2)).is_err());
        let changes = reg.changes();
        assert_eq!(reg.reaffirm(&[part(now)], changes, false), Reaffirmed::Same);
        for i in 0..5 {
            assert_eq!(
                reg.resolve(at(i)).unwrap().element.identity,
                10 + u64::from(i)
            );
        }
        // What was added has no ref: it was not in the snapshot.
        assert!(matches!(
            reg.resolve(at(5)),
            Err(TokenError::UnknownIndex { .. })
        ));
    }

    #[test]
    fn refs_stay_void_if_the_screen_is_not_what_it_was() {
        type Change = fn(&mut Vec<RawElement>);
        let changes: [(&str, Change); 9] = [
            ("another name", |v| v[2].label = "Delete".into()),
            ("another role", |v| v[2].role = Role::Link),
            ("another place", |v| v[2].frame.y += 40.0),
            ("another object", |v| v[2].identity = 99),
            ("gone", |v| drop(v.remove(3))),
            ("something else is gone", |v| drop(v.remove(1))),
            ("a dialog", |v| v.push(raw(20, Role::Dialog, "", Some(0)))),
            ("a menu", |v| {
                v.push(raw(20, Role::MenuItem, "Cut", Some(0)))
            }),
            ("two of one identity", |v| {
                v.push(raw(12, Role::Button, "Save", Some(0)))
            }),
        ];
        for (what, change) in changes {
            let mut now = form();
            change(&mut now);
            let mut reg = voided(CREATED);
            let n = reg.changes();
            assert_eq!(
                reg.reaffirm(&[part(now)], n, false),
                Reaffirmed::Changed,
                "{what}"
            );
            assert!(reg.resolve(ElementToken::new(1, 2)).is_err(), "{what}");
        }
    }

    #[test]
    fn what_was_typed_may_push_aside_what_is_next_to_it() {
        // The title grows as it is filled in, and pushes the rest down.
        let mut now = form();
        now[1].value = Some("Groceries for the week".into());
        now[1].frame.h += 18.0;
        now[2..].iter_mut().for_each(|e| e.frame.y += 18.0);
        let all = 0..5;
        let mut reg = voided(CREATED);
        let n = reg.changes();
        assert_eq!(
            reg.reaffirm(&[part(now.clone())], n, false),
            Reaffirmed::Changed,
            "nothing was typed"
        );
        assert_eq!(
            reg.reaffirm(&[part(now.clone())], n, true),
            Reaffirmed::Same
        );
        for i in all {
            let e = reg.resolve(ElementToken::new(1, i)).unwrap().element;
            assert_eq!(e.frame, now[i as usize].frame, "{i}");
        }
        // Places are all that typing changes.
        type Change = fn(&mut Vec<RawElement>);
        let changes: [(&str, Change); 5] = [
            ("another name", |v| v[2].label = "Delete".into()),
            ("another role", |v| v[2].role = Role::Link),
            ("gone", |v| drop(v.remove(3))),
            ("another order", |v| v.swap(2, 3)),
            ("a dialog", |v| v.push(raw(20, Role::Dialog, "", Some(0)))),
        ];
        for (what, change) in changes {
            let mut now = now.clone();
            change(&mut now);
            let mut reg = voided(CREATED);
            let n = reg.changes();
            let is = reg.reaffirm(&[part(now)], n, true);
            assert_eq!(is, Reaffirmed::Changed, "{what}");
            assert!(reg.resolve(ElementToken::new(1, 2)).is_err(), "{what}");
        }
    }

    /// Contacts on a Mac does that: "First" is another object once the cursor
    /// is in it, and yet another when it leaves.
    #[test]
    fn a_field_that_is_made_anew_when_the_cursor_comes_or_goes_is_still_the_same() {
        let mut now = form();
        now[1] = RawElement {
            handle: NativeHandle(70),
            identity: 71,
            value: Some("Groceries".into()),
            ..now[1].clone()
        };
        let mut reg = voided(CREATED);
        let n = reg.changes();
        let look = |now: &[RawElement]| vec![part(now.to_vec())];
        assert_eq!(
            reg.reaffirm(&look(&now), n, false),
            Reaffirmed::Changed,
            "nothing was typed"
        );
        assert_eq!(reg.reaffirm(&look(&now), n, true), Reaffirmed::Same);
        let field = ElementToken::new(1, 1);
        let is = reg.resolve(field).unwrap();
        assert_eq!((is.handle, is.element.identity), (NativeHandle(70), 71));
        // What happens to the new one is known, and it may be made anew again.
        let its = |identity| InvalidationScope::Identity {
            source: ElementSource::Sim,
            identity,
            subtree: false,
        };
        assert_eq!(reg.invalidate(its(11), CREATED), 0);
        assert_eq!(reg.invalidate(its(71), CREATED), 1);
        now[1].identity = 72;
        let n = reg.changes();
        assert_eq!(reg.reaffirm(&look(&now), n, true), Reaffirmed::Same);
        assert_eq!(reg.resolve(field).unwrap().element.identity, 72);
        // Not where two go by its name, another one does, or it is a button.
        type Change = fn(&mut Vec<RawElement>);
        let changes: [(&str, Change); 4] = [
            ("two", |v| {
                v.push(raw(80, v[1].role.clone(), &v[1].label.clone(), Some(0)))
            }),
            ("another name", |v| v[1].label = "Search".into()),
            ("another role", |v| v[1].role = Role::StaticText),
            ("a button", |v| v[2].identity = 81),
        ];
        for (what, change) in changes {
            let mut now = now.clone();
            now[1].identity = 73;
            change(&mut now);
            let mut reg = voided(CREATED);
            let n = reg.changes();
            assert_eq!(
                reg.reaffirm(&look(&now), n, true),
                Reaffirmed::Changed,
                "{what}"
            );
        }
    }

    /// The end of a card in Contacts on a Mac: a name, a number, and a line
    /// that just fits in the window. What is in one cell goes by one identity.
    fn card() -> Vec<RawElement> {
        let at = |id, role, label: &str, parent, y: f64| RawElement {
            frame: Rect::new(20.0, y, 100.0, 20.0),
            ..raw(id, role, label, parent)
        };
        let row = || Role::Other("row".into());
        vec![
            raw(10, Role::Window, "Contacts", None),
            at(11, Role::TextField, "First", Some(0), 0.0),
            at(12, Role::Other("table".into()), "", Some(0), 20.0),
            at(13, row(), "mobile", Some(2), 20.0),
            at(14, Role::StaticText, "mobile", Some(3), 20.0),
            at(14, Role::TextField, "mobile", Some(3), 20.0),
            at(15, row(), "home", Some(2), 40.0),
            at(16, Role::TextField, "ZIP", Some(6), 40.0),
            at(17, Role::TextField, "Country", Some(6), 60.0),
            raw(18, Role::Button, "", Some(0)),
            raw(19, Role::Button, "Done", Some(0)),
        ]
    }

    /// [`card`] after its number was filled in: that brings a button into
    /// the row and a row for the next number, and the last line is out of
    /// sight.
    fn card_with_a_number() -> Vec<RawElement> {
        let mut now = card();
        now.remove(8);
        now[2].frame.h += 20.0;
        now[5].value = Some("555 0142".into());
        now[6..8].iter_mut().for_each(|e| e.frame.y += 20.0);
        now[7].parent = Some(9);
        now[8].frame.h += 5.0;
        now.insert(4, raw(14, Role::Button, "Remove Phone", Some(3)));
        let next = |role, parent, id| raw(id, role, "iPhone", Some(parent));
        now.insert(7, next(Role::Other("row".into()), 2, 20));
        now.insert(8, next(Role::TextField, 7, 21));
        now
    }

    #[test]
    fn a_number_filled_in_on_a_card_leaves_the_rest_of_it_good() {
        let voided = || {
            let mut reg = SnapshotRegistry::new();
            reg.install(vec![part(card())]).unwrap();
            reg.invalidate(InvalidationScope::Source(ElementSource::Sim), CREATED);
            let n = reg.changes();
            (reg, n)
        };
        let at = |i| ElementToken::new(1, i);
        // The same where each of a cell's children has an identity, and the
        // button takes the label's, which takes the field's.
        let mut one_each = (card(), card_with_a_number());
        one_each.0[5].identity = 140;
        one_each.1[5].identity = 140;
        one_each.1[6].identity = 141;
        for (then, now) in [(card(), card_with_a_number()), one_each] {
            let mut reg = SnapshotRegistry::new();
            reg.install(vec![part(then)]).unwrap();
            reg.invalidate(InvalidationScope::Source(ElementSource::Sim), CREATED);
            let n = reg.changes();
            let look = [part(now.clone())];
            assert_eq!(reg.reaffirm(&look, n, false), Reaffirmed::Changed);
            assert_eq!(reg.reaffirm(&look, n, true), Reaffirmed::Same);
            for (i, new) in [(1, 1), (4, 5), (5, 6), (7, 10), (10, 12)] {
                let is = reg.resolve(at(i)).unwrap().element;
                let now = &now[new];
                assert_eq!(
                    (&is.role, &is.label, is.frame, is.identity),
                    (&now.role, &now.label, now.frame, now.identity)
                );
            }
            // Nobody sees the last line now, so its ref is not good.
            assert!(reg.resolve(at(8)).is_err());
        }
        // Not if it could be gone for another reason, or more has changed.
        type Change = fn(&mut Vec<RawElement>);
        let changes: [(&str, Change); 6] = [
            ("a line in the middle is gone", |v| drop(v.remove(6))),
            ("nothing went down", |v| {
                v[9..11].iter_mut().for_each(|e| e.frame.y -= 20.0);
            }),
            ("another went further down", |v| v[1].frame.y += 200.0),
            ("what came after it went down too", |v| {
                v[12].frame.y += 20.0;
            }),
            ("another button", |v| v[12].label = "Delete".into()),
            ("a dialog of an identity there was", |v| {
                v.push(raw(14, Role::Dialog, "", Some(0)));
            }),
        ];
        for (what, change) in changes {
            let mut now = card_with_a_number();
            change(&mut now);
            let (mut reg, n) = voided();
            let is = reg.reaffirm(&[part(now)], n, true);
            assert_eq!(is, Reaffirmed::Changed, "{what}");
            assert!(reg.resolve(at(1)).is_err(), "{what}");
        }
    }

    /// GNOME's Text Editor: with "Search" filled in, what that field was for
    /// is no longer told in it, and other things are. "Replace" is still there.
    #[test]
    fn a_field_that_no_longer_says_what_it_is_for_leaves_the_rest_good() {
        let bar = |holds: &str, says: &str| {
            let mut v = vec![
                raw(10, Role::Window, "Trip.txt", None),
                raw(11, Role::TextField, "Search", Some(0)),
                raw(12, Role::StaticText, says, Some(1)),
                raw(13, Role::TextField, "Replace", Some(0)),
                raw(14, Role::Button, "Replace All", Some(0)),
            ];
            v[1].value = Some(holds.into());
            v
        };
        let filled = || {
            let mut now = bar("Oslo", "1 of 2");
            now[2].identity = 20;
            now.insert(3, raw(21, Role::Image, "Clear Entry", Some(1)));
            now
        };
        let after = |then: Vec<RawElement>, typed: bool| {
            let mut reg = SnapshotRegistry::new();
            reg.install(vec![part(then)]).unwrap();
            reg.invalidate(InvalidationScope::Source(ElementSource::Sim), CREATED);
            let n = reg.changes();
            let is = reg.reaffirm(&[part(filled())], n, typed);
            (is, reg.resolve(ElementToken::new(1, 3)).is_ok())
        };
        assert_eq!(after(bar("", "Search"), true), (Reaffirmed::Same, true));
        assert_eq!(after(bar("", "Search"), false), (Reaffirmed::Same, true));
        // It was a text that somebody wrote.
        let written = bar("Rome", "Rome");
        assert_eq!(after(written, true), (Reaffirmed::Changed, false));
    }

    /// A calendar: the events of the day on one side, and on the other a bar
    /// with buttons and a list of guests, each with a button.
    fn calendar() -> Vec<RawElement> {
        let group = || Role::Other("group".into());
        let row = || Role::Other("row".into());
        vec![
            raw(10, Role::Window, "Calendar", None),
            raw(11, group(), "", Some(0)),
            raw(12, Role::StaticText, "Today", Some(1)),
            raw(13, group(), "Week", Some(0)),
            raw(14, group(), "", Some(3)),
            raw(15, Role::Button, "Search", Some(4)),
            raw(16, group(), "", Some(4)),
            raw(17, Role::Button, "Add Event", Some(6)),
            raw(18, row(), "", Some(3)),
            raw(19, Role::StaticText, "Anna", Some(8)),
            raw(20, Role::Button, "Edit", Some(8)),
        ]
    }

    #[test]
    fn a_button_is_untouched_where_only_something_else_changed() {
        let voided = |cause: InvalidationCause| {
            let mut reg = SnapshotRegistry::new();
            reg.install(vec![part(calendar())]).unwrap();
            reg.invalidate(InvalidationScope::Source(ElementSource::Sim), cause);
            reg
        };
        let (add, edit) = (ElementToken::new(1, 7), ElementToken::new(1, 10));
        // Another day is shown: other events, and one more of them.
        let another_day = || {
            let mut now = calendar();
            now[2] = raw(30, Role::StaticText, "Tomorrow", Some(1));
            now.push(raw(31, Role::StaticText, "Team meeting", Some(1)));
            now.iter_mut().for_each(|e| e.handle.0 += 100);
            now
        };
        let mut reg = voided(CREATED);
        let look = [part(another_day())];
        let n = reg.changes();
        assert_eq!(reg.reaffirm(&look, n, false), Reaffirmed::Changed);
        for (token, label, handle) in [(add, "Add Event", 117), (edit, "Edit", 120)] {
            let (is, at) = reg.untouched(token, &look).unwrap();
            assert_eq!(
                (is.token, is.label.as_str(), at),
                (token, label, NativeHandle(handle))
            );
            assert!(reg.resolve(token).is_err(), "good for one step alone");
        }
        // What changed is not, nor is the window, or what was never seen.
        for i in [0, 2, 99] {
            let token = ElementToken::new(1, i);
            assert_eq!(reg.untouched(token, &look), None, "{i}");
        }
        assert_eq!(reg.untouched(ElementToken::new(2, 7), &look), None);
        // Another page may look the same.
        let left = voided(InvalidationCause::CdpNavigated);
        assert_eq!(left.untouched(add, &look), None);

        type Change = fn(&mut Vec<RawElement>);
        let changes: [(&str, bool, Change); 12] = [
            ("it has another name", true, |v| v[7].label = "Add".into()),
            ("it has another role", true, |v| v[7].role = Role::Link),
            ("it is another object", true, |v| v[7].identity = 40),
            ("it moved", true, |v| v[7].frame.x += 9.0),
            ("there are two of it", true, |v| {
                v.push(raw(17, Role::Button, "Add Event", Some(6)));
            }),
            ("it is in something else", true, |v| v[7].parent = Some(4)),
            ("what it is in has another name", false, |v| {
                v[3].label = "Month".into();
            }),
            ("the button beside it has another name", true, |v| {
                v[5].label = "Cancel".into();
            }),
            ("the button beside it moved", true, |v| {
                v[5].frame.x += 9.0;
            }),
            ("the button beside it is gone", true, |v| {
                v[5].label.clear();
            }),
            ("there is one more beside it", true, |v| {
                v.push(raw(41, Role::Button, "Delete", Some(4)));
            }),
            ("a dialog came up", false, |v| {
                v.push(raw(42, Role::Dialog, "", Some(0)));
            }),
        ];
        for (what, may_edit, change) in changes {
            let mut now = another_day();
            change(&mut now);
            let look = [part(now)];
            assert_eq!(reg.untouched(add, &look), None, "{what}");
            // What is beside one button is not beside the other.
            assert_eq!(reg.untouched(edit, &look).is_some(), may_edit, "{what}");
        }
        // The same button, in a row that is about another guest now.
        let mut now = another_day();
        now[9].label = "Ben".into();
        let look = [part(now)];
        assert_eq!(reg.untouched(edit, &look), None);
        assert!(reg.untouched(add, &look).is_some());
    }

    /// A page that asks for two addresses, and shows the first.
    fn order() -> Vec<RawElement> {
        let mut all = vec![
            raw(10, Role::Window, "Shop", None),
            raw(11, Role::WebArea, "Your order", Some(0)),
            raw(12, Role::Heading, "Billing address", Some(1)),
            raw(13, Role::Group, "Person", Some(1)),
            raw(14, Role::TextField, "Name", Some(3)),
            raw(15, Role::StaticText, "Please tell us your name", Some(3)),
            raw(16, Role::TextField, "Street", Some(3)),
            raw(17, Role::Button, "Clear", Some(6)),
            raw(18, Role::TextField, "City", Some(3)),
        ];
        for (e, y) in all.iter_mut().zip([0.0, 0.0, 20.0, 50.0]) {
            e.frame = Rect::new(0.0, y, 400.0, 20.0);
        }
        for (e, k) in all.iter_mut().skip(4).zip(1..) {
            e.frame = Rect::new(0.0, 50.0 + f64::from(k) * 30.0, 400.0, 20.0);
        }
        all
    }

    /// What a page has moved, or made anew, is found again, and nothing else of
    /// that name.
    #[test]
    fn a_field_is_found_again_only_in_its_place() {
        type Change = fn(&mut Vec<RawElement>);
        let no_hint: Change = |v| {
            v.remove(5);
            v[6].parent = Some(5);
            for e in &mut v[5..] {
                e.frame.y -= 30.0;
            }
        };
        let street = ElementToken::new(1, 6);
        let found = |reg: &SnapshotRegistry, look: &[RawSnapshot]| {
            let (was, is) = reg.moved_or_anew(street, look)?;
            assert_eq!((was.token, was.identity), (street, 16));
            Some(is.identity)
        };
        // Whether the same object is found, and another one of that name there.
        let changes: [(&str, bool, bool, Change); 15] = [
            ("nothing else", true, true, |_| {}),
            ("the heading is out of sight", true, false, |v| {
                v[2].label.clear();
            }),
            ("there is another heading", false, false, |v| {
                v[2].label = "Shipping address".into();
            }),
            ("a heading came before it", false, false, |v| {
                v[4].role = Role::Heading;
            }),
            ("it is in another group", false, false, |v| {
                v[3].label = "Company".into();
            }),
            ("it is another page", false, false, |v| v[1].identity = 50),
            ("the page is called something else", true, true, |v| {
                v[1].label = "(1) Your order".into();
            }),
            ("another control comes before it", true, false, |v| {
                v[4].label = "Number".into();
            }),
            ("another control comes after it", true, false, |v| {
                v.last_mut().unwrap().label = "Country".into();
            }),
            ("another text comes before it", true, true, |v| {
                v.push(raw(40, Role::StaticText, "Thank you, Ann", Some(3)));
            }),
            ("it is far from there", true, false, |v| {
                for e in &mut v[2..] {
                    e.frame.y += 400.0;
                }
            }),
            ("there are two", false, false, |v| {
                v.push(raw(41, Role::TextField, "Street", Some(3)));
            }),
            ("it has another name", false, false, |v| {
                v.iter_mut()
                    .filter(|e| e.label == "Street")
                    .for_each(|e| e.label = "Road".into());
            }),
            ("it is something else", false, false, |v| {
                v.iter_mut()
                    .filter(|e| e.label == "Street")
                    .for_each(|e| e.role = Role::CheckBox);
            }),
            ("a dialog came up", false, false, |v| {
                v.push(raw(42, Role::Dialog, "Leave this page?", Some(1)));
            }),
        ];
        let mut reg = SnapshotRegistry::new();
        reg.install(vec![part(order())]).unwrap();
        for (what, same, another, change) in changes {
            for (anew, goes) in [(false, same), (true, another)] {
                let mut now = order();
                no_hint(&mut now);
                change(&mut now);
                if anew {
                    let it = now.iter_mut().find(|e| e.identity == 16).unwrap();
                    (it.identity, it.handle) = (60, NativeHandle(60));
                }
                let is = if anew { 60 } else { 16 };
                let look = [part(now)];
                let found = found(&reg, &look);
                assert_eq!(found, goes.then_some(is), "{what}, {anew}");
            }
        }
        // At another address all may look the same.
        let mut look = [part(order())];
        assert_eq!(found(&reg, &look), Some(16));
        look[0].app.url = Some("https://shop.example.com/2".into());
        assert_eq!(found(&reg, &look), None);
        let all = InvalidationScope::Source(ElementSource::Sim);
        reg.invalidate(all, InvalidationCause::CdpNavigated);
        assert_eq!(found(&reg, &[part(order())]), None);
    }

    #[test]
    fn a_ref_takes_on_the_handle_of_the_look_that_reaffirms_it() {
        let mut now = form();
        now.iter_mut().for_each(|e| e.handle.0 += 100);
        let mut reg = voided(CREATED);
        let n = reg.changes();
        assert_eq!(reg.reaffirm(&[part(now)], n, false), Reaffirmed::Same);
        for i in 0..5 {
            let is = reg.resolve(ElementToken::new(1, i)).unwrap();
            assert_eq!(is.handle, NativeHandle(110 + u64::from(i)));
        }
    }

    #[test]
    fn commands_of_closed_menus_are_not_looked_at_again() {
        let mut then = form();
        then.push(raw(30, Role::Other("menu_bar".into()), "", None));
        then.push(raw(31, Role::Other("menu".into()), "File", Some(5)));
        then.push(raw(32, Role::MenuItem, "Export", Some(6)));
        let mut reg = SnapshotRegistry::new();
        // With the page of an app before them, their parents are renumbered.
        reg.install(vec![part(vec![raw(1, Role::Window, "", None)]), part(then)])
            .unwrap();
        let all = InvalidationScope::Source(ElementSource::Sim);
        reg.invalidate(all.clone(), CREATED);
        let command = ElementToken::new(1, 8);
        assert!(reg.resolve(command).is_err());
        let mut now = form();
        now.insert(0, raw(1, Role::Window, "", None));
        now[1..].iter_mut().for_each(|e| {
            e.parent = e.parent.map(|p| p + 1);
        });
        let n = reg.changes();
        assert_eq!(
            reg.reaffirm(&[part(now.clone())], n, false),
            Reaffirmed::Same
        );
        assert_eq!(reg.resolve(command).unwrap().element.label, "Export");
        let snap = reg.current().unwrap();
        let (all_text, shown) = (snap.to_compact_text(), snap.to_shown_text());
        assert!(all_text.ends_with("\ns1:7 menu \"File\"\ns1:8 menu_item \"Export\"\n"));
        assert_eq!(shown, all_text[..all_text.find("s1:6").unwrap()]);
        assert!(reg.resolve(ElementToken::new(1, 3)).is_ok());
        // One in a window counts.
        now.push(raw(40, Role::MenuItem, "Cut", Some(1)));
        reg.invalidate(all, CREATED);
        let n = reg.changes();
        assert_eq!(reg.reaffirm(&[part(now)], n, false), Reaffirmed::Changed);
        assert!(reg.resolve(command).is_err());
    }

    #[test]
    fn a_nameless_element_that_changed_stays_void_alone() {
        let mut now = form();
        now[4].frame.x += 30.0;
        let mut reg = voided(CREATED);
        let n = reg.changes();
        assert_eq!(reg.reaffirm(&[part(now)], n, false), Reaffirmed::Same);
        assert!(reg.resolve(ElementToken::new(1, 3)).is_ok());
        assert!(reg.resolve(ElementToken::new(1, 4)).is_err());
    }

    #[test]
    fn another_page_is_never_the_same_and_an_old_look_says_nothing() {
        let all = InvalidationScope::Source(ElementSource::Sim);
        let mut reg = voided(InvalidationCause::CdpNavigated);
        // A later change does not make up for it.
        reg.invalidate(all.clone(), CREATED);
        let n = reg.changes();
        reg.reaffirm(&[part(form())], n, false);
        assert!(reg.resolve(ElementToken::new(1, 2)).is_err());

        let mut reg = voided(CREATED);
        let n = reg.changes();
        reg.invalidate(all, CREATED);
        assert_eq!(
            reg.reaffirm(&[part(form())], n, false),
            Reaffirmed::TooEarly
        );
        assert!(reg.resolve(ElementToken::new(1, 2)).is_err());
    }

    #[test]
    fn secure_values_are_stripped_at_install() {
        let mut reg = SnapshotRegistry::new();
        let mut pw = raw(1, Role::SecureTextField, "Password", None);
        pw.value = Some("hunter2".into());
        let mut flagged = raw(2, Role::TextField, "PIN", None);
        flagged.secure = true;
        flagged.value = Some("1234".into());
        let snap = reg.install(vec![part(vec![pw, flagged])]).unwrap();
        assert!(
            snap.elements
                .iter()
                .all(|e| e.value.is_none() && e.is_secure())
        );
        assert!(!snap.to_compact_text().contains("hunter2"));
    }

    #[test]
    fn a_tab_goes_by_its_page_and_not_by_its_memory() {
        let tab = |name: &str| shown_name(&Role::Tab, name.into());
        for (told, page) in [
            ("Booking - Memory usage - 26 MB", "Booking"),
            (
                "Inbox (3) - Mail - Memory usage - 39.5 MB",
                "Inbox (3) - Mail",
            ),
            ("Inbox - High memory usage - 1.2 GB", "Inbox"),
            (
                "Posteingang – Arbeitsspeichernutzung: 1,2 GB",
                "Posteingang",
            ),
            (
                "Boîte de réception - Utilisation de la mémoire - 118\u{a0}Mo",
                "Boîte de réception",
            ),
            ("Почта — Использование памяти: 96,1 МБ", "Почта"),
        ] {
            assert_eq!(tab(told), page);
        }
        // What is for sale has a size, too.
        for page in [
            "Booking",
            "128 GB",
            "Phone 16 - 128 GB",
            "Shop - Phone 16 - 128 GB",
            "Shop - Memory",
            "Trip to Rome - Day 3",
            "- Memory usage - 26 MB",
            "",
        ] {
            assert_eq!(tab(page), page);
        }
        let text = "Booking - Memory usage - 26 MB";
        assert_eq!(shown_name(&Role::StaticText, text.into()), text);
    }

    #[test]
    fn a_long_value_loses_its_middle_and_says_so() {
        let line = |i: usize| format!("Línea {i}\n");
        let text: String = (0..5_000).map(line).collect();
        let short = shorten_value(text.clone());
        assert_eq!(short.chars().count(), MAX_VALUE + 1);
        assert!(short.starts_with("Línea 0\n") && short.ends_with("Línea 4999\n"));
        assert!(is_shortened(&short) && !is_shortened(&text[..5_000]));
        assert_eq!(shorten_value(short.clone()), short);
        let fits = "ü".repeat(MAX_VALUE);
        assert_eq!(shorten_value(fits.clone()), fits);
        assert!(!is_shortened(&fits));
    }

    #[test]
    fn nobody_takes_a_part_of_a_value_for_the_whole() {
        let outline = |role: Role, value: &str| {
            let mut field = raw(1, role, "", None);
            field.value = Some(value.into());
            let snap = SnapshotRegistry::new().install(vec![part(vec![field])]);
            let text = snap.unwrap().to_compact_text();
            text.trim_end().rsplit_once("] =").unwrap().1.to_string()
        };
        let (a, b) = ("a".repeat(1_000), "b\n".repeat(500));
        assert_eq!(outline(Role::TextField, "a\tb"), "\"a\\tb\"");
        let cut = format!("{:?} … 920 more characters", &a[..80]);
        assert_eq!(outline(Role::TextField, &a), cut);
        assert_eq!(outline(Role::TextArea, &a), format!("{a:?}"));
        let cut = format!("{a:?} … 70 more characters … {b:?}");
        let letter = format!("{a}{}{b}", "-".repeat(70));
        assert_eq!(outline(Role::TextArea, &letter), cut);
        // One of several lines, also where the field does not say so.
        assert_eq!(outline(Role::TextField, &b), format!("{b:?}"));
        assert!(!holds_a_text(&Role::TextField, Some("milk\n")));
        assert!(holds_a_text(&Role::TextArea, None));
    }

    #[test]
    fn rejects_forward_parent_references() {
        let mut reg = SnapshotRegistry::new();
        let err = reg
            .install(vec![part(vec![raw(1, Role::Group, "g", Some(0))])])
            .unwrap_err();
        assert!(matches!(err, RegistryError::BadParent { .. }));
        // A failed install must not burn a generation.
        assert_eq!(reg.generation(), 0);
    }

    #[test]
    fn label_search_is_whole_word_and_normalized() {
        let mut reg = SnapshotRegistry::new();
        reg.install(vec![part(vec![
            raw(1, Role::Button, "Send Message", None),
            raw(2, Role::Button, "Sender", None),
            raw(3, Role::TextField, "Search", None),
        ])])
        .unwrap();
        assert_eq!(
            reg.find_by_label("send", None, false),
            vec![ElementToken::new(1, 0)]
        );
        assert_eq!(
            reg.find_by_label("SEND  message", Some(&Role::Button), true),
            vec![ElementToken::new(1, 0)]
        );
        assert!(
            reg.find_by_label("send", Some(&Role::TextField), false)
                .is_empty()
        );
    }

    #[test]
    fn label_ties_prefer_exact_then_interactive_then_enabled() {
        let c = |exact, interactive, enabled| LabelCandidate {
            exact,
            fit: Fit::Yes,
            interactive,
            shown: true,
            enabled,
        };
        // "Name:" caption and the "Name" field it labels: the field.
        assert_eq!(
            pick_label_match(&[c(true, false, true), c(true, true, true)]),
            Some(1)
        );
        // An exact match beats a word match even if that one is interactive.
        assert_eq!(
            pick_label_match(&[c(false, true, true), c(true, false, true)]),
            Some(1)
        );
        // Two buttons, one disabled: the enabled one.
        assert_eq!(
            pick_label_match(&[c(true, true, false), c(true, true, true)]),
            Some(1)
        );
        // A caption and a disabled button: still the button (pressing it
        // reports "disabled" rather than silently pressing the caption).
        assert_eq!(
            pick_label_match(&[c(true, false, true), c(true, true, false)]),
            Some(1)
        );
        // Two enabled fields: genuinely ambiguous.
        assert_eq!(
            pick_label_match(&[
                c(true, true, true),
                c(true, true, true),
                c(true, false, true)
            ]),
            None
        );
        // No preference applies: ambiguous, not "first wins".
        assert_eq!(
            pick_label_match(&[c(true, false, true), c(true, false, true)]),
            None
        );
        assert_eq!(pick_label_match(&[c(false, false, false)]), Some(0));
        assert_eq!(pick_label_match(&[]), None);
        // The button in the window, and the command in the closed menu.
        let command = LabelCandidate {
            shown: false,
            ..c(true, true, true)
        };
        assert_eq!(pick_label_match(&[command, c(true, true, true)]), Some(1));
        // For a text: the field, and not the button in it, though only the
        // button has just that name.
        let fits = |fit, exact, interactive| LabelCandidate {
            fit,
            ..c(exact, interactive, true)
        };
        let (field, button) = (fits(Fit::Yes, true, true), fits(Fit::No, true, true));
        assert_eq!(pick_label_match(&[button, field]), Some(1));
        let longer = fits(Fit::Yes, false, true);
        assert_eq!(pick_label_match(&[button, longer]), Some(1));
        // What may take a text beats another field with a longer name.
        let area = fits(Fit::Maybe, true, false);
        assert_eq!(pick_label_match(&[button, longer, area]), Some(2));
        let caption = fits(Fit::Maybe, false, false);
        assert_eq!(pick_label_match(&[button, caption]), Some(0));
        assert_eq!(pick_label_match(&[field, field, button]), None);
        assert_eq!(pick_label_match(&[command, c(true, true, false)]), Some(1));
        assert_eq!(pick_label_match(&[command, c(true, false, true)]), Some(0));
        assert_eq!(pick_label_match(&[command, c(false, true, true)]), Some(0));
    }

    #[test]
    fn interactive_roles() {
        for r in [
            Role::Button,
            Role::TextField,
            Role::SecureTextField,
            Role::Row,
            Role::Cell,
            Role::Link,
            Role::Slider,
        ] {
            assert!(r.is_interactive(), "{r}");
        }
        for r in [
            Role::StaticText,
            Role::Image,
            Role::Group,
            Role::Window,
            Role::Heading,
        ] {
            assert!(!r.is_interactive(), "{r}");
        }
    }

    #[test]
    fn diff_tracks_added_removed_changed() {
        let mut reg = SnapshotRegistry::new();
        let a = reg
            .install(vec![part(vec![
                raw(1, Role::Button, "A", None),
                raw(2, Role::Button, "B", None),
            ])])
            .unwrap();
        let mut b2 = raw(2, Role::Button, "B2", None);
        b2.frame.x += 40.0;
        let b = reg
            .install(vec![part(vec![b2, raw(3, Role::Button, "C", None)])])
            .unwrap();
        let d = diff(&a, &b);
        assert_eq!(d.removed, vec![0]);
        assert_eq!(d.added, vec![1]);
        assert_eq!(d.changed.len(), 1);
        assert_eq!(
            d.changed[0].fields.0,
            ChangedFields::LABEL | ChangedFields::FRAME
        );
    }

    /// Selecting a file changes nothing else on the screen.
    #[test]
    fn what_is_selected_is_told_and_counts_as_a_change() {
        let mut reg = SnapshotRegistry::new();
        let file = raw(1, Role::Row, "Trip.txt", None);
        let selected = RawElement {
            selected: true,
            ..file.clone()
        };
        let a = reg.install(vec![part(vec![file])]).unwrap();
        let b = reg.install(vec![part(vec![selected])]).unwrap();
        let d = diff(&a, &b);
        assert_eq!(d.changed.len(), 1);
        assert_eq!(d.changed[0].fields.0, ChangedFields::SELECTED);
        assert!(!a.to_compact_text().contains("selected"));
        assert!(b.to_compact_text().trim_end().ends_with(" selected"));
        let json = |s: &Snapshot| serde_json::to_value(&s.elements[0]).unwrap();
        assert_eq!(json(&a).get("selected"), None);
        assert_eq!(json(&b)["selected"], true);
    }

    /// Text for a model: a secure field shows as one, never its value,
    /// even in a snapshot built by hand rather than installed.
    #[test]
    fn compact_text_never_shows_a_secure_value() {
        let el = |index: u32, role: Role, label: &str, value: &str, secure: bool| Element {
            token: ElementToken::new(1, index),
            source: ElementSource::Ax,
            role,
            label: label.into(),
            value: Some(value.into()),
            frame: Rect::new(0.0, 0.0, 10.0, 10.0),
            enabled: true,
            focused: false,
            selected: false,
            secure,
            parent: None,
            identity: u64::from(index),
        };
        let snap = Snapshot {
            generation: 1,
            apps: Vec::new(),
            elements: vec![
                el(0, Role::TextField, "Name", "Ada", false),
                el(1, Role::SecureTextField, "Password", "hunter2", false),
                el(2, Role::TextField, "PIN", "4242", true),
            ],
        };
        let text = snap.to_compact_text();
        assert!(text.contains(r#""Name" [0,0 10x10] ="Ada""#), "{text}");
        assert!(
            !text.contains("hunter2") && !text.contains("4242"),
            "{text}"
        );
        let marked = text.lines().filter(|l| l.ends_with(" secure")).count();
        assert_eq!(marked, 2, "{text}");
    }
}

//! UI Automation, as numbers: control types, properties, patterns and
//! events (`UIAutomationClient.h`) mapped to deskmage's roles and
//! notifications, and the arithmetic the backend does with them.
//!
//! A password field's text is never asked for. A snapshot caches
//! [`WALKED`], which has no value in it; values come from a second query
//! whose condition ([`value_query`]) leaves password fields out, so their
//! text is never requested from the app.

use std::time::{Duration, Instant};

use deskmage_core::events::AxNotification;
use deskmage_core::geometry::Rect;
use deskmage_core::platform::{PlatformError, Taken};
use deskmage_core::snapshot::{Role, shorten_value};

/// Control type ids (`UIA_*ControlTypeId`).
pub mod control {
    pub const BUTTON: i32 = 50000;
    pub const CALENDAR: i32 = 50001;
    pub const CHECK_BOX: i32 = 50002;
    pub const COMBO_BOX: i32 = 50003;
    pub const EDIT: i32 = 50004;
    pub const HYPERLINK: i32 = 50005;
    pub const IMAGE: i32 = 50006;
    pub const LIST_ITEM: i32 = 50007;
    pub const LIST: i32 = 50008;
    pub const MENU: i32 = 50009;
    pub const MENU_BAR: i32 = 50010;
    pub const MENU_ITEM: i32 = 50011;
    pub const PROGRESS_BAR: i32 = 50012;
    pub const RADIO_BUTTON: i32 = 50013;
    pub const SCROLL_BAR: i32 = 50014;
    pub const SLIDER: i32 = 50015;
    pub const SPINNER: i32 = 50016;
    pub const STATUS_BAR: i32 = 50017;
    pub const TAB: i32 = 50018;
    pub const TAB_ITEM: i32 = 50019;
    pub const TEXT: i32 = 50020;
    pub const TOOL_BAR: i32 = 50021;
    pub const TOOL_TIP: i32 = 50022;
    pub const TREE: i32 = 50023;
    pub const TREE_ITEM: i32 = 50024;
    pub const CUSTOM: i32 = 50025;
    pub const GROUP: i32 = 50026;
    pub const THUMB: i32 = 50027;
    pub const DATA_GRID: i32 = 50028;
    pub const DATA_ITEM: i32 = 50029;
    pub const DOCUMENT: i32 = 50030;
    pub const SPLIT_BUTTON: i32 = 50031;
    pub const WINDOW: i32 = 50032;
    pub const PANE: i32 = 50033;
    pub const HEADER: i32 = 50034;
    pub const HEADER_ITEM: i32 = 50035;
    pub const TABLE: i32 = 50036;
    pub const TITLE_BAR: i32 = 50037;
    pub const SEPARATOR: i32 = 50038;
    pub const SEMANTIC_ZOOM: i32 = 50039;
    pub const APP_BAR: i32 = 50040;
}

/// Property ids (`UIA_*PropertyId`) the backend reads.
pub mod property {
    pub const RUNTIME_ID: i32 = 30000;
    pub const BOUNDING_RECTANGLE: i32 = 30001;
    pub const PROCESS_ID: i32 = 30002;
    pub const CONTROL_TYPE: i32 = 30003;
    pub const NAME: i32 = 30005;
    pub const HAS_KEYBOARD_FOCUS: i32 = 30008;
    pub const IS_ENABLED: i32 = 30010;
    pub const CLASS_NAME: i32 = 30012;
    pub const IS_PASSWORD: i32 = 30019;
    pub const IS_VALUE_PATTERN_AVAILABLE: i32 = 30043;
    pub const NATIVE_WINDOW_HANDLE: i32 = 30020;
    pub const IS_OFFSCREEN: i32 = 30022;
    pub const FRAMEWORK_ID: i32 = 30024;
    pub const VALUE_VALUE: i32 = 30045;
    pub const VALUE_IS_READ_ONLY: i32 = 30046;
    pub const EXPAND_COLLAPSE_STATE: i32 = 30070;
    pub const SELECTION_ITEM_IS_SELECTED: i32 = 30079;
    pub const TOGGLE_STATE: i32 = 30086;
    pub const HEADING_LEVEL: i32 = 30173;
    pub const IS_DIALOG: i32 = 30174;
}

/// Pattern ids (`UIA_*PatternId`).
pub mod pattern {
    pub const INVOKE: i32 = 10000;
    pub const VALUE: i32 = 10002;
    pub const RANGE_VALUE: i32 = 10003;
    pub const SCROLL: i32 = 10004;
    pub const EXPAND_COLLAPSE: i32 = 10005;
    pub const WINDOW: i32 = 10009;
    pub const SELECTION_ITEM: i32 = 10010;
    pub const TEXT: i32 = 10014;
    pub const TOGGLE: i32 = 10015;
    pub const SCROLL_ITEM: i32 = 10017;
    pub const LEGACY_IACCESSIBLE: i32 = 10018;
}

/// Event ids (`UIA_*EventId`) the backend listens for.
pub mod event {
    pub const MENU_OPENED: i32 = 20003;
    pub const ASYNC_CONTENT_LOADED: i32 = 20006;
    pub const MENU_CLOSED: i32 = 20007;
    pub const LAYOUT_INVALIDATED: i32 = 20008;
    pub const INVOKED: i32 = 20009;
    pub const ELEMENT_SELECTED: i32 = 20012;
    pub const SELECTION_INVALIDATED: i32 = 20013;
    pub const TEXT_SELECTION_CHANGED: i32 = 20014;
    pub const TEXT_CHANGED: i32 = 20015;
    pub const WINDOW_OPENED: i32 = 20016;
    pub const WINDOW_CLOSED: i32 = 20017;
    pub const LIVE_REGION_CHANGED: i32 = 20024;

    /// The events registered on each watched app's windows.
    pub const WATCHED: [i32; 11] = [
        MENU_OPENED,
        ASYNC_CONTENT_LOADED,
        MENU_CLOSED,
        LAYOUT_INVALIDATED,
        INVOKED,
        ELEMENT_SELECTED,
        SELECTION_INVALIDATED,
        TEXT_SELECTION_CHANGED,
        TEXT_CHANGED,
        WINDOW_OPENED,
        WINDOW_CLOSED,
    ];
}

/// `HeadingLevel_None`: not a heading.
pub const HEADING_LEVEL_NONE: i32 = 80050;

/// `ScrollPattern`'s "cannot scroll this way".
pub const NO_SCROLL: f64 = -1.0;

/// The properties a snapshot caches for every element, in one round trip.
/// No value among them: see the module's header.
pub const WALKED: [i32; 18] = [
    property::RUNTIME_ID,
    property::BOUNDING_RECTANGLE,
    property::PROCESS_ID,
    property::CONTROL_TYPE,
    property::NAME,
    property::HAS_KEYBOARD_FOCUS,
    property::SELECTION_ITEM_IS_SELECTED,
    property::TOGGLE_STATE,
    property::IS_ENABLED,
    property::IS_PASSWORD,
    property::IS_OFFSCREEN,
    property::FRAMEWORK_ID,
    property::CLASS_NAME,
    property::NATIVE_WINDOW_HANDLE,
    property::IS_VALUE_PATTERN_AVAILABLE,
    property::VALUE_IS_READ_ONLY,
    property::HEADING_LEVEL,
    property::IS_DIALOG,
];

/// The value of a document, if that is the address of a page on the web.
pub fn web_address(value: &str) -> Option<String> {
    /// A longer one tells no more to anybody.
    const LONGEST: usize = 2000;
    let scheme = value.split_once("://")?.0;
    let web = ["http", "https"]
        .iter()
        .any(|s| s.eq_ignore_ascii_case(scheme));
    web.then(|| value.chars().take(LONGEST).collect())
}

/// The values query's condition: elements with a value pattern that are
/// not password fields, and not documents (whose value is the whole
/// document: of one that is written in, a part is read). As (property,
/// value) pairs, all of which must hold.
pub fn value_query() -> [(i32, Matches); 3] {
    [
        (property::IS_VALUE_PATTERN_AVAILABLE, Matches::Is(true)),
        (property::IS_PASSWORD, Matches::Is(false)),
        (property::CONTROL_TYPE, Matches::Not(control::DOCUMENT)),
    ]
}

/// One clause of a property condition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Matches {
    Is(bool),
    Not(i32),
}

/// A value as a snapshot keeps it, with line ends as they are elsewhere: an
/// edit window has two characters there, and Notepad a CR.
pub fn kept_value(v: &str) -> String {
    let lines = match v.contains('\r') {
        true => v.replace("\r\n", "\n").replace('\r', "\n"),
        false => v.to_string(),
    };
    shorten_value(lines)
}

/// A slider's number as a person writes it: no `.0` on whole numbers.
pub fn number(n: f64) -> String {
    match n.fract() == 0.0 && n.abs() < 1e15 {
        true => (n as i64).to_string(),
        false => n.to_string(),
    }
}

/// What a text field in a page has in it, by the control types of the first
/// few things there. Most have nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Holds {
    Nothing,
    /// The parts of a date, which has no value of its own.
    Parts,
    /// The text of an editor. In Chromium its page does not hear of one that
    /// is put in. In Firefox it does, but some editors make one line of several,
    /// and break.
    Text,
}

/// How many of them tell which it is. A week begins with the word for it.
pub const TELLING: usize = 3;

/// `lines`: several are to be put in.
pub fn holds(
    kind: i32,
    framework: &str,
    lines: bool,
    mut inside: impl Iterator<Item = i32>,
) -> Holds {
    match framework {
        "Chrome" if kind == control::EDIT => {}
        "Gecko" if kind == control::EDIT && lines && inside.next().is_some() => {
            return Holds::Text;
        }
        _ => return Holds::Nothing,
    }
    inside
        .take(TELLING)
        .fold(Holds::Nothing, |so_far, kind| match (so_far, kind) {
            (Holds::Parts, _) | (_, control::SPINNER) => Holds::Parts,
            _ => Holds::Text,
        })
}

/// What may have come of a text that a field took while it was empty. Only
/// editors in Chromium leave their page without it. `aria`: how the browser
/// describes the field.
pub fn taken(kind: i32, framework: &str, aria: &str) -> Taken {
    let mut facts = aria.split(';');
    match kind == control::EDIT && framework == "Chrome" {
        false => Taken::Heard,
        true if facts.any(|f| f == "multiline=true") => Taken::MayBeUndone,
        true => Taken::MayBeUnheard,
    }
}

/// Is a field with `text` in it a text box of the browser's own, which shows at
/// once what a key does to it? An editor that a page made has its text in
/// elements that it draws by itself.
pub fn draws_at_once(
    kind: i32,
    framework: &str,
    text: &str,
    mut inside: impl Iterator<Item = i32>,
) -> bool {
    let in_a_browser = kind == control::EDIT && matches!(framework, "Chrome" | "Gecko");
    in_a_browser && !text.trim().is_empty() && inside.next().is_none()
}

/// So much of its text an edit window tells as its value, in UTF-16. Of a
/// longer one that is the beginning, and nothing says so.
const TOLD: usize = 4096;

/// May `value` be only the beginning of what is in the field?
pub fn may_go_on(value: &str) -> bool {
    value.encode_utf16().count() >= TOLD
}

/// UI Automation's errors as deskmage's (`UIAutomationCoreApi.h`, and the
/// COM errors of an app that went away).
pub fn platform_error(hresult: i32, what: &str, message: &str) -> PlatformError {
    match hresult as u32 {
        // UIA_E_ELEMENTNOTAVAILABLE; RPC_E_DISCONNECTED; CO_E_OBJNOTCONNECTED;
        // RPC_S_SERVER_UNAVAILABLE (the app quit); ERROR_INVALID_WINDOW_HANDLE.
        0x8004_0201 | 0x8001_0108 | 0x8004_01FD | 0x8007_06BA | 0x8007_0578 => {
            PlatformError::ElementGone
        }
        // UIA_E_TIMEOUT; ERROR_TIMEOUT.
        0x8013_1505 | 0x8007_05B4 => {
            PlatformError::Timeout(format!("{what}: the app did not answer"))
        }
        // UIA_E_NOTSUPPORTED; UIA_E_INVALIDOPERATION; UIA_E_ELEMENTNOTENABLED.
        0x8004_0204 | 0x8013_1509 | 0x8004_0200 => {
            PlatformError::Unsupported(format!("{what}: {message}"))
        }
        // E_ACCESSDENIED: an app running as administrator.
        0x8007_0005 => PlatformError::PermissionDenied(format!(
            "{what}: the app runs as administrator and deskmage does not"
        )),
        _ => PlatformError::Backend(format!("{what}: {message}")),
    }
}

/// What the backend knows of an element when it names its role.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts<'a> {
    pub control_type: i32,
    pub is_password: bool,
    pub is_dialog: bool,
    pub heading_level: i32,
    /// `FrameworkId`: "Win32", "WPF", "XAML", "Chrome", "Gecko"…
    pub framework: &'a str,
    /// `ClassName`: a Win32 dialog's is "#32770".
    pub class: &'a str,
    /// The element has an editable value (a value pattern, not read-only).
    pub editable: bool,
}

/// deskmage's role for an element.
pub fn role_of(f: &Facts<'_>) -> Role {
    use control::*;
    if f.is_password {
        return Role::SecureTextField;
    }
    if f.heading_level != 0 && f.heading_level != HEADING_LEVEL_NONE {
        return Role::Heading;
    }
    match f.control_type {
        BUTTON => Role::Button,
        SPLIT_BUTTON => Role::MenuButton,
        CHECK_BOX => Role::CheckBox,
        RADIO_BUTTON => Role::RadioButton,
        EDIT | SPINNER => Role::TextField,
        // An editable combo box takes text; the rest are pop-up buttons.
        COMBO_BOX if f.editable => Role::ComboBox,
        COMBO_BOX => Role::PopUpButton,
        HYPERLINK => Role::Link,
        IMAGE => Role::Image,
        LIST | TREE => Role::List,
        LIST_ITEM | TREE_ITEM | DATA_ITEM => Role::Row,
        HEADER_ITEM => Role::Cell,
        DATA_GRID | TABLE => Role::Table,
        MENU_ITEM => Role::MenuItem,
        TAB => Role::TabGroup,
        TAB_ITEM => Role::Tab,
        TEXT => Role::StaticText,
        TOOL_BAR | APP_BAR => Role::Toolbar,
        SLIDER => Role::Slider,
        // "Desktop 1", which UI Automation says while no window has the focus.
        PANE if f.class == "#32769" => Role::Other(Role::DESKTOP.into()),
        GROUP | PANE | CUSTOM | SEMANTIC_ZOOM => Role::Group,
        WINDOW if f.is_dialog || f.class == "#32770" => Role::Dialog,
        WINDOW => Role::Window,
        // A browser's page; any other document is text to edit or read.
        DOCUMENT if matches!(f.framework, "Chrome" | "Gecko" | "MSHTML") => Role::WebArea,
        DOCUMENT if f.editable => Role::TextArea,
        DOCUMENT => Role::Other("document".into()),
        MENU => Role::Other("menu".into()),
        MENU_BAR => Role::Other("menu_bar".into()),
        SCROLL_BAR => Role::Other("scroll_bar".into()),
        PROGRESS_BAR => Role::Other("progress_bar".into()),
        STATUS_BAR => Role::Other("status_bar".into()),
        TOOL_TIP => Role::Other("tooltip".into()),
        SEPARATOR => Role::Other("separator".into()),
        TITLE_BAR => Role::Other("title_bar".into()),
        HEADER => Role::Other("header".into()),
        CALENDAR => Role::Other("calendar".into()),
        THUMB => Role::Other("thumb".into()),
        other => Role::Other(format!("uia_control_{other}")),
    }
}

/// Whether a box is ticked, or a button stays down, as the value that it has
/// on the other systems. `toggle` is its toggle state: UI Automation says
/// "mixed" for whatever has none, too.
pub fn ticked(control_type: i32, toggle: Option<i32>, selected: bool) -> Option<&'static str> {
    use control::{BUTTON, CHECK_BOX, MENU_ITEM, RADIO_BUTTON};
    match (control_type, toggle) {
        (RADIO_BUTTON, _) => Some(if selected { "1" } else { "0" }),
        (CHECK_BOX | BUTTON | MENU_ITEM, Some(0)) => Some("0"),
        (CHECK_BOX | BUTTON | MENU_ITEM, Some(1)) => Some("1"),
        _ => None,
    }
}

/// An element's identity: its runtime id hashed (FNV-1a). Stable for the
/// element's life, and what its handle is, so a snapshot's handles stay
/// valid in the next one. Never 0 (no identity), and never has the
/// [`UNNAMED`] bit.
pub fn identity(runtime_id: &[i32]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for v in runtime_id {
        for b in v.to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    match h & !UNNAMED {
        0 => 1,
        h => h,
    }
}

/// Whether a search of a window for password fields can be trusted to
/// find them, given its app's integrity level and deskmage's: not for an
/// app above deskmage's (User Interface Privilege Isolation lets UI
/// Automation answer for it with no elements rather than an error), nor
/// for one whose level, or deskmage's, cannot be read. Such a window is
/// masked whole.
pub fn password_search_sees(theirs: Option<u32>, ours: Option<u32>) -> bool {
    matches!((theirs, ours), (Some(t), Some(o)) if t <= o)
}

/// How many elements a SAFEARRAY's (inclusive) bounds hold, none when
/// they are inverted, counted without overflow.
pub fn bounds_len(lo: i32, hi: i32) -> usize {
    usize::try_from(i64::from(hi) - i64::from(lo) + 1).unwrap_or(0)
}

/// The bit of the handles of elements with no runtime id, which no
/// identity has: neither is ever taken for the other.
pub const UNNAMED: u64 = 1 << 63;

/// Handles for the elements a snapshot shows. An element's identity is its
/// handle; one with no identity (0: some MSAA-bridged and custom controls
/// have no runtime id) gets one of its own, new each time it is seen, so
/// it can still be read and acted on while it is kept.
#[derive(Debug, Default)]
pub struct Handles {
    unnamed: u64,
}

impl Handles {
    pub fn handle(&mut self, identity: u64) -> u64 {
        if identity != 0 {
            return identity;
        }
        self.unnamed = self.unnamed.wrapping_add(1) & !UNNAMED;
        UNNAMED | self.unnamed
    }
}

/// The scroll percentage after scrolling `delta` pixels in a view
/// `viewport` pixels long that shows `view_size` percent of its content
/// and is at `percent`. `None`: it cannot scroll that way.
pub fn scrolled_percent(percent: f64, view_size: f64, viewport: f64, delta: f64) -> Option<f64> {
    if percent == NO_SCROLL || view_size >= 100.0 || view_size <= 0.0 || viewport <= 0.0 {
        return None;
    }
    // The content is viewport / (view_size / 100) long; its scrollable
    // part is the content less one viewport, which 100 percent spans.
    let content = viewport * 100.0 / view_size;
    let scrollable = content - viewport;
    Some((percent + delta * 100.0 / scrollable).clamp(0.0, 100.0))
}

/// The notification for a structure change (`StructureChangeType`).
pub fn structure_notification(change: i32) -> AxNotification {
    match change {
        // ChildAdded, ChildrenBulkAdded.
        0 | 3 => AxNotification::Created,
        // ChildRemoved, ChildrenBulkRemoved.
        1 | 4 => AxNotification::ElementDestroyed,
        // ChildrenInvalidated, ChildrenReordered.
        _ => AxNotification::LayoutChanged,
    }
}

/// Is it a file, or another item of a classic list? A click only selects
/// those, while "invoke" opens them, as a double-click does.
pub fn a_click_selects(control_type: i32, framework: &str) -> bool {
    matches!(control_type, control::LIST_ITEM | control::DATA_ITEM)
        && matches!(framework, "DirectUI" | "Win32")
}

/// Does a default action do anything there? It is of the older
/// accessibility interface (MSAA). Newer toolkits have it answer "done" and
/// do nothing.
pub fn has_default_action(framework: &str) -> bool {
    !matches!(framework, "XAML" | "DirectUI")
}

/// What a snapshot of what is on the screen tells of an element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tell {
    /// It and what is in it.
    All,
    /// What is in it: it has no place of its own.
    Inside,
    Nothing,
}

/// Where a walk comes by an element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Where {
    /// In a window, and in no page.
    Window,
    Page,
    /// In a list of a page to choose from. What does not show there is closed.
    List,
    /// In something of a page that does not show. A dialog, a notice about
    /// cookies or a button to chat floats over its page, and does all the same.
    Hidden,
}

impl Where {
    /// Is what does not show here looked through for what does?
    pub fn is_looked_through(self) -> bool {
        matches!(self, Self::Page | Self::Hidden)
    }

    /// Where that is which is in an element of this kind that is told of.
    pub fn inside(self, control_type: i32, in_a_page: bool) -> Self {
        match self {
            Self::Window if control_type == control::DOCUMENT && in_a_page => Self::Page,
            Self::Page | Self::Hidden if control_type == control::COMBO_BOX => Self::List,
            Self::Hidden => Self::Page,
            _ => self,
        }
    }
}

/// Newer toolkits say that a menu's pop-up is off the screen, and give it no
/// frame, while its commands are there to be clicked. What is scrolled away
/// or covered has a frame, or its parts say the same. And an empty part of a page
/// is no use to anybody where the page is not on the screen.
pub fn tells(place: Where, offscreen: bool, frame: &Rect) -> Tell {
    let no_size = frame.w <= 0.0 || frame.h <= 0.0;
    match (offscreen, no_size) {
        (false, true) if place == Where::Hidden => Tell::Inside,
        (false, _) => Tell::All,
        (true, true) => Tell::Inside,
        (true, false) if place.is_looked_through() => Tell::Inside,
        (true, false) => Tell::Nothing,
    }
}

/// The window that holds a pop-up of a newer toolkit. "PopupHost", which it
/// calls itself, is no name for anybody.
pub fn holds_a_popup(class: &str) -> bool {
    class == "Microsoft.UI.Content.PopupWindowSiteBridge"
}

/// The class of the pop-up in there.
pub const POPUP: &str = "Popup";

/// Is a pop-up one of the letters that show, beside the commands of a menu
/// opened without a mouse, which key presses them? `inside` is what is in it:
/// each part's control type and name.
pub fn is_a_key_tip(inside: &[(i32, &str)]) -> bool {
    matches!(inside, [(control::TEXT, key)] if (1..=3).contains(&key.chars().count()))
}

/// Is this the class of the folder tree beside a list of files, in File
/// Explorer and in Open and Save dialogs, or of what holds it? "Select" only
/// marks a folder there; it opens on a click.
pub fn is_a_folder_tree(class: &str) -> bool {
    matches!(class, "NamespaceTreeControl" | "ProperTreeHost")
}

/// Windows of the desktop itself: none of them is an app that was opened.
pub fn is_the_shells(class: &str) -> bool {
    matches!(
        class,
        "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "Progman"
            | "WorkerW"
            | "ForegroundStaging"
            | "XamlExplorerHostIslandWindow"
    )
}

/// Whether to look at the desktop's own windows, among those of a program:
/// the class of each, and whether it is in front. The taskbar, with its
/// clock, and the desktop are of one program with File Explorer. While a
/// folder is in front they are no more of what is worked in than behind any
/// other app, and a new minute there would be a change of the screen.
pub fn looks_at_the_shells(windows: &[(String, bool)]) -> bool {
    let in_front = |(class, front): &(String, bool)| *front && is_the_shells(class);
    windows.iter().any(in_front) || windows.iter().all(|(class, _)| is_the_shells(class))
}

/// How long a browser may take to tell of its page. (One of three thousand
/// rows took a second, and others three on a busy computer.)
const PAGE_COMES_WITHIN: Duration = Duration::from_secs(4);
/// From when on it is asked what is in the page. Of one that has not come all
/// the way (a picture in it is still to come) Chromium tells no sooner than
/// something in it changes, and that may be never. Asked what is at a point in
/// it, it looks there, and tells of the page along with that.
pub const PAGE_ASKED: Duration = Duration::from_secs(1);

/// The window whose page is to come. A browser tells of its pages only once
/// somebody asks, so whoever asks first sees its buttons and no page.
#[derive(Debug, Default)]
pub struct PageToCome {
    missed: Option<(isize, Instant)>,
}

impl PageToCome {
    /// For how long `window`, which is in front, has shown no page, if it is
    /// worth looking at once more: one of a browser. Some have none (the
    /// browser's own task manager), so it is waited for once, until there is
    /// one.
    pub fn missed_for(
        &mut self,
        window: isize,
        class: &str,
        page: bool,
        now: Instant,
    ) -> Option<Duration> {
        let known = self.missed.filter(|(w, _)| *w == window);
        if page || !is_a_browsers(class) {
            if known.is_some() {
                self.missed = None;
            }
            return None;
        }
        let since = known.map_or(now, |(_, since)| since);
        self.missed = Some((window, since));
        Some(now.duration_since(since)).filter(|t| *t < PAGE_COMES_WITHIN)
    }
}

/// The class of a window that shows pages: of Chrome, Edge and the apps made
/// with them, and of Firefox.
fn is_a_browsers(class: &str) -> bool {
    matches!(class, "Chrome_WidgetWin_1" | "MozillaWindowClass")
}

/// The notification for an automation event.
pub fn event_notification(id: i32) -> AxNotification {
    use event::*;
    match id {
        MENU_OPENED => AxNotification::MenuOpened,
        MENU_CLOSED => AxNotification::MenuClosed,
        WINDOW_OPENED => AxNotification::WindowCreated,
        WINDOW_CLOSED => AxNotification::ElementDestroyed,
        TEXT_CHANGED | LIVE_REGION_CHANGED => AxNotification::ValueChanged,
        TEXT_SELECTION_CHANGED => AxNotification::SelectedTextChanged,
        ELEMENT_SELECTED | SELECTION_INVALIDATED => AxNotification::SelectedChildrenChanged,
        LAYOUT_INVALIDATED | ASYNC_CONTENT_LOADED => AxNotification::LayoutChanged,
        INVOKED => AxNotification::Pressed,
        other => AxNotification::Other(format!("uia_event_{other}")),
    }
}

/// The properties whose changes are watched, and their notifications.
pub const WATCHED_PROPERTIES: [i32; 6] = [
    property::NAME,
    property::VALUE_VALUE,
    property::TOGGLE_STATE,
    property::IS_ENABLED,
    property::EXPAND_COLLAPSE_STATE,
    property::BOUNDING_RECTANGLE,
];

pub fn property_notification(id: i32) -> AxNotification {
    match id {
        property::NAME => AxNotification::TitleChanged,
        property::VALUE_VALUE
        | property::TOGGLE_STATE
        | property::IS_ENABLED
        | property::EXPAND_COLLAPSE_STATE
        | property::SELECTION_ITEM_IS_SELECTED => AxNotification::ValueChanged,
        property::BOUNDING_RECTANGLE => AxNotification::Moved,
        other => AxNotification::Other(format!("uia_property_{other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn role(control_type: i32) -> Role {
        role_of(&Facts {
            control_type,
            ..Facts::default()
        })
    }

    #[test]
    fn control_types_become_roles() {
        assert_eq!(role(control::BUTTON), Role::Button);
        assert_eq!(role(control::EDIT), Role::TextField);
        assert_eq!(role(control::HYPERLINK), Role::Link);
        assert_eq!(role(control::TAB_ITEM), Role::Tab);
        assert_eq!(role(control::TAB), Role::TabGroup);
        assert_eq!(role(control::LIST_ITEM), Role::Row);
        assert_eq!(role(control::DATA_GRID), Role::Table);
        assert_eq!(role(control::TEXT), Role::StaticText);
        assert_eq!(role(control::PANE), Role::Group);
        assert_eq!(role(control::WINDOW), Role::Window);
        assert_eq!(role(control::MENU_BAR), Role::Other("menu_bar".into()));
        assert_eq!(role(59999), Role::Other("uia_control_59999".into()));
    }

    #[test]
    fn a_page_on_the_web_has_an_address() {
        for (value, is) in [
            ("https://chat.example/dana?day=today", true),
            ("HTTP://chat.example", true),
            ("about:home", false),
            ("chrome://newtab/", false),
            ("file:///C:/letter.html", false),
            ("", false),
            // Of what a person writes, a document has it for the value, too.
            ("See https://chat.example", false),
        ] {
            assert_eq!(web_address(value).as_deref(), is.then_some(value));
        }
        let long = format!("https://chat.example/{}", "a".repeat(5000));
        assert_eq!(web_address(&long).unwrap().len(), 2000);
    }

    /// As they are in Chrome and Edge.
    #[test]
    fn an_editor_has_its_text_inside() {
        let edit = |inside: &[i32]| holds(control::EDIT, "Chrome", false, inside.iter().copied());
        assert_eq!(edit(&[]), Holds::Nothing);
        assert_eq!(edit(&[control::TEXT]), Holds::Text);
        assert_eq!(edit(&[control::LIST, control::GROUP]), Holds::Text);
        let [day, slash, open] = [control::SPINNER, control::TEXT, control::BUTTON];
        assert_eq!(edit(&[day, slash, day, slash, day, open]), Holds::Parts);
        // "Week 03, 2027"
        assert_eq!(edit(&[slash, day, slash, day, open]), Holds::Parts);
        let text = || [control::TEXT].into_iter();
        for (kind, framework) in [(control::EDIT, "Gecko"), (control::LIST, "Chrome")] {
            assert_eq!(holds(kind, framework, false, text()), Holds::Nothing);
        }
    }

    /// Draft.js makes one of them, and is broken from then on.
    #[test]
    fn several_lines_are_not_put_into_an_editor_in_firefox() {
        let gecko =
            |kind, lines, inside: &[i32]| holds(kind, "Gecko", lines, inside.iter().copied());
        assert_eq!(gecko(control::EDIT, true, &[control::GROUP]), Holds::Text);
        for (kind, framework, aria, what) in [
            (control::EDIT, "Chrome", "", Taken::MayBeUnheard),
            (
                control::EDIT,
                "Chrome",
                "readonly=false;multiline=true",
                Taken::MayBeUndone,
            ),
            (
                control::EDIT,
                "Chrome",
                "multiline=false",
                Taken::MayBeUnheard,
            ),
            (control::EDIT, "Gecko", "multiline=true", Taken::Heard),
            (control::EDIT, "WPF", "", Taken::Heard),
            (control::COMBO_BOX, "Chrome", "", Taken::Heard),
        ] {
            assert_eq!(taken(kind, framework, aria), what, "{framework} {aria}");
        }
        for (kind, framework, text, inside, own) in [
            (control::EDIT, "Chrome", "One.", &[][..], true),
            (control::EDIT, "Gecko", "One.", &[], true),
            (control::EDIT, "Chrome", "One.", &[control::TEXT], false),
            (control::EDIT, "Gecko", "One.", &[control::GROUP], false),
            // Nobody can tell.
            (control::EDIT, "Chrome", "\n", &[], false),
            (control::EDIT, "WPF", "One.", &[], false),
            (control::GROUP, "Chrome", "One.", &[], false),
        ] {
            let inside = inside.iter().copied();
            assert_eq!(draws_at_once(kind, framework, text, inside), own);
        }
        assert_eq!(
            gecko(control::EDIT, false, &[control::GROUP]),
            Holds::Nothing
        );
        // A plain field has nothing inside.
        assert_eq!(gecko(control::EDIT, true, &[]), Holds::Nothing);
        assert_eq!(gecko(control::LIST, true, &[control::TEXT]), Holds::Nothing);
    }

    #[test]
    fn a_number_is_written_as_people_do() {
        let all = [80.0, 0.5, -2.0, 0.0].map(number);
        assert_eq!(all, ["80", "0.5", "-2", "0"]);
    }

    #[test]
    fn a_box_says_whether_it_is_ticked() {
        const MIXED: i32 = 2;
        let told = |kind, toggle| ticked(kind, Some(toggle), false);
        assert_eq!(told(control::CHECK_BOX, 0), Some("0"));
        assert_eq!(told(control::CHECK_BOX, 1), Some("1"));
        assert_eq!(told(control::CHECK_BOX, MIXED), None);
        // The one that is chosen, of several.
        assert_eq!(told(control::RADIO_BUTTON, MIXED), Some("0"));
        assert_eq!(ticked(control::RADIO_BUTTON, None, true), Some("1"));
        // A button that stays down, and all the others.
        assert_eq!(told(control::BUTTON, 1), Some("1"));
        assert_eq!(told(control::BUTTON, MIXED), None);
        assert_eq!(told(control::EDIT, 0), None);
        assert_eq!(ticked(control::LIST_ITEM, None, true), None);
        assert!(WALKED.contains(&property::TOGGLE_STATE));
    }

    #[test]
    fn a_password_field_is_secure_whatever_its_control_type() {
        for control_type in [control::EDIT, control::CUSTOM, control::DOCUMENT] {
            let f = Facts {
                control_type,
                is_password: true,
                ..Facts::default()
            };
            assert_eq!(role_of(&f), Role::SecureTextField);
        }
    }

    #[test]
    fn dialogs_headings_combo_boxes_and_documents_are_told_apart() {
        let dialog = Facts {
            control_type: control::WINDOW,
            is_dialog: true,
            ..Facts::default()
        };
        assert_eq!(role_of(&dialog), Role::Dialog);
        let heading = Facts {
            control_type: control::TEXT,
            heading_level: 80051,
            ..Facts::default()
        };
        assert_eq!(role_of(&heading), Role::Heading);
        let plain = Facts {
            heading_level: HEADING_LEVEL_NONE,
            ..heading.clone()
        };
        assert_eq!(role_of(&plain), Role::StaticText);
        let editable = Facts {
            control_type: control::COMBO_BOX,
            editable: true,
            ..Facts::default()
        };
        assert_eq!(role_of(&editable), Role::ComboBox);
        assert_eq!(role(control::COMBO_BOX), Role::PopUpButton);
        let page = Facts {
            control_type: control::DOCUMENT,
            framework: "Chrome",
            ..Facts::default()
        };
        assert_eq!(role_of(&page), Role::WebArea);
        let notes = Facts {
            control_type: control::DOCUMENT,
            framework: "Win32",
            editable: true,
            ..Facts::default()
        };
        assert_eq!(role_of(&notes), Role::TextArea);
    }

    #[test]
    fn a_win32_dialog_and_the_desktop_are_known_by_their_class() {
        let of = |control_type, class| {
            role_of(&Facts {
                control_type,
                class,
                ..Facts::default()
            })
        };
        assert_eq!(of(control::WINDOW, "#32770"), Role::Dialog);
        assert!(of(control::PANE, "#32769").is_desktop());
        assert_eq!(of(control::PANE, "Progman"), Role::Group);
    }

    #[test]
    fn values_are_never_walked_and_never_asked_of_password_fields() {
        assert!(!WALKED.contains(&property::VALUE_VALUE));
        assert!(WALKED.contains(&property::IS_PASSWORD));
        let q = value_query();
        assert!(q.contains(&(property::IS_PASSWORD, Matches::Is(false))));
        assert!(q.contains(&(property::IS_VALUE_PATTERN_AVAILABLE, Matches::Is(true))));
    }

    #[test]
    fn a_value_is_kept_with_the_line_ends_of_other_systems() {
        assert_eq!(kept_value("héllo"), "héllo");
        assert_eq!(kept_value("milk\r\neggs\r\n"), "milk\neggs\n");
        assert_eq!(kept_value("milk\reggs\r"), "milk\neggs\n");
        let long = kept_value(&"milk\r\n".repeat(20_000));
        assert!(long.chars().count() < 20_100 && long.ends_with("milk\n"));
    }

    /// Notepad on Windows 10 gave 4096 characters of a longer text, and that
    /// was taken for all of it.
    #[test]
    fn a_value_may_be_only_the_beginning() {
        assert!(!may_go_on(""));
        assert!(!may_go_on(&"a".repeat(4095)));
        assert!(may_go_on(&"a".repeat(4096)));
        // Two units each.
        assert!(may_go_on(&"😀".repeat(2048)));
    }

    #[test]
    fn uia_errors_become_platform_errors() {
        let e = |h: u32| platform_error(h as i32, "press", "msg");
        assert_eq!(e(0x8004_0201), PlatformError::ElementGone);
        assert_eq!(e(0x8001_0108), PlatformError::ElementGone);
        assert_eq!(e(0x8007_0578), PlatformError::ElementGone);
        assert!(matches!(e(0x8013_1505), PlatformError::Timeout(_)));
        assert!(matches!(e(0x8007_05B4), PlatformError::Timeout(_)));
        assert!(matches!(e(0x8004_0204), PlatformError::Unsupported(_)));
        assert!(matches!(e(0x8007_0005), PlatformError::PermissionDenied(_)));
        assert!(matches!(e(0x8000_4005), PlatformError::Backend(_)));
    }

    #[test]
    fn identities_are_stable_and_distinct() {
        let a = [42, 0x1234, 7];
        assert_eq!(identity(&a), identity(&[42, 0x1234, 7]));
        assert_ne!(identity(&a), identity(&[42, 0x1234, 8]));
        assert_ne!(identity(&[1, 2]), identity(&[2, 1]));
        assert_ne!(identity(&[]), identity(&[0]));
    }

    #[test]
    fn a_window_above_deskmages_integrity_is_masked_whole() {
        const MEDIUM: u32 = 0x2000;
        const HIGH: u32 = 0x3000;
        const SYSTEM: u32 = 0x4000;
        assert!(password_search_sees(Some(MEDIUM), Some(MEDIUM)));
        assert!(password_search_sees(Some(0x1000), Some(MEDIUM)));
        assert!(password_search_sees(Some(HIGH), Some(HIGH)));
        // An elevated app's, a system process's, or one that cannot be
        // read: not searched.
        assert!(!password_search_sees(Some(HIGH), Some(MEDIUM)));
        assert!(!password_search_sees(Some(SYSTEM), Some(HIGH)));
        assert!(!password_search_sees(None, Some(MEDIUM)));
        assert!(!password_search_sees(Some(MEDIUM), None));
    }

    #[test]
    fn array_bounds_count_their_elements_without_overflow() {
        assert_eq!(bounds_len(0, 2), 3);
        assert_eq!(bounds_len(1, 1), 1);
        assert_eq!(bounds_len(5, 4), 0);
        assert_eq!(bounds_len(i32::MAX, i32::MIN), 0);
        assert_eq!(bounds_len(i32::MIN, i32::MAX), 1 << 32);
    }

    #[test]
    fn an_element_with_no_runtime_id_gets_a_handle_of_its_own() {
        let mut h = Handles::default();
        let (a, b) = (h.handle(0), h.handle(0));
        assert!(a != 0 && b != 0 && a != b, "{a:#x} {b:#x}");
        // An identity is its own handle, and never one of those.
        for rid in [vec![42, 0x1234, 7], vec![], vec![0], vec![-1; 8]] {
            let id = identity(&rid);
            assert_ne!(id, 0);
            assert_eq!(id & UNNAMED, 0);
            assert_eq!(h.handle(id), id);
        }
        assert_eq!(a & UNNAMED, UNNAMED);
    }

    #[test]
    fn scrolling_by_pixels_moves_the_percentage_by_the_content_it_spans() {
        // A 400 px view showing a quarter of 1600 px of content: 1200 px
        // scroll across 100 percent, so 120 px is 10 percent.
        assert_eq!(scrolled_percent(0.0, 25.0, 400.0, 120.0), Some(10.0));
        assert_eq!(scrolled_percent(50.0, 25.0, 400.0, -120.0), Some(40.0));
        // Clamped at the ends.
        assert_eq!(scrolled_percent(95.0, 25.0, 400.0, 600.0), Some(100.0));
        assert_eq!(scrolled_percent(5.0, 25.0, 400.0, -600.0), Some(0.0));
        // Not scrollable: everything shows, or the pattern says so.
        assert_eq!(scrolled_percent(0.0, 100.0, 400.0, 10.0), None);
        assert_eq!(scrolled_percent(NO_SCROLL, 25.0, 400.0, 10.0), None);
        assert_eq!(scrolled_percent(0.0, 25.0, 0.0, 10.0), None);
    }

    #[test]
    fn events_and_property_changes_become_notifications() {
        assert_eq!(structure_notification(0), AxNotification::Created);
        assert_eq!(structure_notification(4), AxNotification::ElementDestroyed);
        assert_eq!(structure_notification(2), AxNotification::LayoutChanged);
        assert_eq!(
            event_notification(event::WINDOW_OPENED),
            AxNotification::WindowCreated
        );
        assert_eq!(
            event_notification(event::MENU_CLOSED),
            AxNotification::MenuClosed
        );
        assert_eq!(
            event_notification(event::TEXT_CHANGED),
            AxNotification::ValueChanged
        );
        assert_eq!(event_notification(event::INVOKED), AxNotification::Pressed);
        for e in event::WATCHED {
            assert!(
                !matches!(event_notification(e), AxNotification::Other(ref s) if s.starts_with("uia_event")),
                "{e} is watched but unnamed"
            );
        }
        assert_eq!(
            property_notification(property::NAME),
            AxNotification::TitleChanged
        );
        assert_eq!(
            property_notification(property::TOGGLE_STATE),
            AxNotification::ValueChanged
        );
        for p in WATCHED_PROPERTIES {
            assert!(
                !matches!(property_notification(p), AxNotification::Other(_)),
                "{p}"
            );
        }
    }

    /// A button to chat in the end of a page, which is below the window.
    #[test]
    fn what_floats_over_a_page_is_told_wherever_it_is_in_that() {
        let place = Rect::new(900.0, 700.0, 120.0, 40.0);
        let none = Rect::default();
        let page = Where::Window.inside(control::DOCUMENT, true);
        assert_eq!(page, Where::Page);
        assert_eq!(tells(page, true, &place), Tell::Inside, "the end of it");
        let end = Where::Hidden;
        assert!(page.is_looked_through() && end.is_looked_through());
        assert_eq!(tells(end, true, &place), Tell::Inside);
        assert_eq!(tells(end, false, &none), Tell::Inside, "an empty line");
        assert_eq!(tells(end, false, &place), Tell::All, "the button");
        assert_eq!(end.inside(control::GROUP, true), Where::Page);

        // What a closed list offers does not show.
        let list = page.inside(control::COMBO_BOX, true);
        assert_eq!(tells(list, true, &place), Tell::Nothing);
        assert_eq!(list.inside(control::LIST, true), list);
        // Nor does what was scrolled away in a window.
        assert_eq!(Where::Window.inside(control::LIST, false), Where::Window);
        assert!(!list.is_looked_through() && !Where::Window.is_looked_through());
    }

    /// The menu of a file in File Explorer (Windows 11, Server 2025).
    #[test]
    fn the_commands_of_a_menu_are_told_and_its_key_tips_are_not() {
        let place = Rect::new(350.0, 368.0, 316.0, 32.0);
        let none = Rect::default();
        let tells = |offscreen, frame| tells(Where::Window, offscreen, frame);
        assert_eq!(tells(true, &none), Tell::Inside, "the pop-up");
        assert_eq!(tells(false, &place), Tell::All, "a command");
        assert_eq!(tells(false, &none), Tell::All);
        assert_eq!(tells(true, &place), Tell::Nothing, "scrolled away");

        use control::{MENU_ITEM, TEXT};
        for (inside, is) in [
            (&[(TEXT, "W")][..], true),
            (&[(TEXT, "R1")], true),
            (&[(TEXT, "Saved to Documents")], false),
            (&[(TEXT, "")], false),
            (&[(MENU_ITEM, "Cut")], false),
            (&[(TEXT, "A"), (TEXT, "B")], false),
            (&[], false),
        ] {
            assert_eq!(is_a_key_tip(inside), is, "{inside:?}");
        }
        assert!(holds_a_popup("Microsoft.UI.Content.PopupWindowSiteBridge"));
        assert!(!holds_a_popup("CabinetWClass"));
    }

    #[test]
    fn a_press_does_to_a_file_what_a_click_does() {
        // File Explorer's files, and the icons on the desktop.
        assert!(a_click_selects(control::LIST_ITEM, "DirectUI"));
        assert!(a_click_selects(control::LIST_ITEM, "Win32"));
        // A button there is pressed, and other toolkits' items know what a
        // click does to them.
        assert!(!a_click_selects(control::BUTTON, "DirectUI"));
        assert!(!a_click_selects(control::LIST_ITEM, "XAML"));
        // The tiles on File Explorer's start page name a default action, and
        // it does nothing.
        assert!(!has_default_action("XAML"));
        assert!(has_default_action("Win32") && has_default_action(""));
        assert!(is_the_shells("Shell_TrayWnd") && !is_the_shells("CabinetWClass"));
        let looks = |windows: &[(&str, bool)]| {
            let windows: Vec<_> = windows.iter().map(|(c, f)| (c.to_string(), *f)).collect();
            looks_at_the_shells(&windows)
        };
        let (bar, desktop, folder) = ("Shell_TrayWnd", "Progman", "CabinetWClass");
        assert!(!looks(&[(bar, false), (folder, true), (desktop, false)]));
        // Another app is in front.
        assert!(!looks(&[(bar, false), (folder, false), (desktop, false)]));
        assert!(looks(&[(bar, false), (folder, false), (desktop, true)]));
        assert!(looks(&[(bar, true), (folder, false)]));
        assert!(looks(&[(bar, false), (desktop, false)]));
        // The folders at the side, in Explorer and in the dialogs that open
        // and save files; not the tree of any other app.
        for (class, is) in [
            ("ProperTreeHost", true),
            ("NamespaceTreeControl", true),
            ("SysTreeView32", false),
            ("CabinetWClass", false),
        ] {
            assert_eq!(is_a_folder_tree(class), is, "{class}");
        }
    }

    /// The first look at a browser finds no page, and a later one does. A
    /// window that never has one is waited for once, and not by every look.
    #[test]
    fn a_browsers_page_is_waited_for_once() {
        let (chrome, start) = ("Chrome_WidgetWin_1", Instant::now());
        let at = |ms| start + Duration::from_millis(ms);
        let mut p = PageToCome::default();
        for (ms, window, class, page, missed) in [
            (0, 7, "Notepad", false, None),
            (0, 7, chrome, true, None),
            // A new browser, whose page comes.
            (100, 8, chrome, false, Some(0)),
            (400, 8, chrome, false, Some(300)),
            (500, 8, chrome, true, None),
            // It goes to another page.
            (60_000, 8, chrome, false, Some(0)),
            (60_300, 8, chrome, true, None),
            // One without a page.
            (70_000, 9, chrome, false, Some(0)),
            (73_900, 9, chrome, false, Some(3_900)),
            (74_000, 9, chrome, false, None),
            (99_000, 9, chrome, false, None),
            // Another window with a page changes nothing for that one.
            (99_100, 8, chrome, true, None),
            (99_200, 9, chrome, false, None),
            (99_300, 10, "MozillaWindowClass", false, Some(0)),
        ] {
            let told = p.missed_for(window, class, page, at(ms));
            let missed = missed.map(Duration::from_millis);
            assert_eq!(told, missed, "{ms} ms, window {window}");
        }
    }
}

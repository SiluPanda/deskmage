//! [`PlatformAccessibility`] over UI Automation.
//!
//! * The automation object and every element live on one thread of their
//!   own (`deskmage-uia`, in the multithreaded apartment). Calls reach it
//!   as jobs and answer through a channel, so a slow app delays deskmage's
//!   accessibility only, and never longer than the transaction timeout.
//! * A snapshot is two cross-process calls per window: the control view's
//!   subtree with [`uia::WALKED`] cached, then the values of the elements
//!   that have one and are not password fields ([`uia::value_query`]). A
//!   password field's text is never asked for.
//! * A handle is the element's runtime id hashed: stable for the element's
//!   life, so it is its identity too. An element with no runtime id gets a
//!   handle of its own each time it is seen ([`uia::Handles`]). Elements
//!   are kept by handle for two snapshots after they were last seen.
//! * Events: focus everywhere, new top-level windows, and the followed
//!   apps' windows (structure, property and automation events), delivered
//!   to the router. A property change's new value is never read.

#![allow(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use deskmage_core::events::{AxNotification, EventRouter};
use deskmage_core::geometry::{Point, Rect};
use deskmage_core::places::{self, Pages, Shown, Told};
use deskmage_core::platform::{
    ElementOp, Holder, LiveElement, ObserveScope, PlatformAccessibility, PlatformError,
    PlatformFuture, PlatformResult, SliderRange, StreamHandle, Taken,
};
use deskmage_core::privacy::is_password_manager;
use deskmage_core::runner::are_a_date;
use deskmage_core::snapshot::{
    AppContext, ElementSource, MAX_VALUE, NativeHandle, RawElement, RawSnapshot, Role, VALUE_END,
    shown_name,
};
use tokio::sync::oneshot;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, SetLastError, WIN32_ERROR, WPARAM};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, SAFEARRAY};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    AutomationElementMode_Full, CUIAutomation, ExpandCollapseState_Collapsed,
    ExpandCollapseState_Expanded, IUIAutomation, IUIAutomation2, IUIAutomationCacheRequest,
    IUIAutomationCondition, IUIAutomationElement, IUIAutomationElement3, IUIAutomationEventHandler,
    IUIAutomationEventHandler_Impl, IUIAutomationExpandCollapsePattern,
    IUIAutomationFocusChangedEventHandler, IUIAutomationFocusChangedEventHandler_Impl,
    IUIAutomationInvokePattern, IUIAutomationLegacyIAccessiblePattern,
    IUIAutomationPropertyChangedEventHandler, IUIAutomationRangeValuePattern,
    IUIAutomationScrollItemPattern, IUIAutomationScrollPattern, IUIAutomationSelectionItemPattern,
    IUIAutomationStructureChangedEventHandler, IUIAutomationStructureChangedEventHandler_Impl,
    IUIAutomationTextPattern, IUIAutomationTogglePattern, IUIAutomationTreeWalker,
    IUIAutomationValuePattern, StructureChangeType, TextPatternRangeEndpoint_End,
    TextPatternRangeEndpoint_Start, TextUnit_Character, TreeScope, TreeScope_Children,
    TreeScope_Descendants, TreeScope_Element, TreeScope_Subtree, UIA_EVENT_ID, UIA_PATTERN_ID,
    UIA_PROPERTY_ID,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DC_HASDEFID, DM_GETDEFID, ES_READONLY, GA_ROOT, GWL_STYLE, GetAncestor, GetClassNameW,
    GetDlgItem, GetForegroundWindow, GetWindowLongW, SMTO_ABORTIFHUNG, SendMessageTimeoutW,
    WM_GETTEXT, WM_GETTEXTLENGTH,
};
use windows::core::{BSTR, Interface};
use windows_core::{ComObject, HRESULT, IUnknown, Ref};

use super::com::{Com, i32_array, text, variant_i32s};
use super::system;
use crate::keys;
use crate::uia::{self, Facts, Matches, control, event, pattern, property};

/// How deep a snapshot walks, and how many elements it keeps, by default.
const MAX_DEPTH: u32 = 64;
const MAX_ELEMENTS: usize = 5000;
/// Of so many pages, each in a frame of the next, the address is asked.
const MAX_FRAMES: usize = 16;
/// Elements kept by handle before old generations are let go.
const MAX_HANDLES: usize = 20_000;
/// Apps whose windows send events at once (most recently focused).
const MAX_WATCHED: usize = 8;
/// How long an app may take to answer (connection and each call), ms.
const TIMEOUT_MS: u32 = 5000;

type Job = Box<dyn FnOnce(&mut Uia) + Send>;

fn err(what: &'static str) -> impl Fn(windows_core::Error) -> PlatformError {
    move |e| uia::platform_error(e.code().0, what, &e.message())
}

/// Why a message has no answer, if there was no other error before it. Of an
/// app that hangs Windows says nothing.
fn unanswered(what: &'static str) -> PlatformError {
    let why = windows_core::Error::from_thread();
    match why.code().is_ok() {
        true => PlatformError::Timeout(format!("{what}: the app did not answer")),
        false => err(what)(why),
    }
}

fn gone() -> PlatformError {
    PlatformError::Backend("the UI Automation thread ended".into())
}

fn rect_of(r: RECT) -> Rect {
    crate::screen::rect_from_edges(r.left, r.top, r.right, r.bottom)
}

/// What one element's cache says.
struct Node {
    identity: u64,
    control_type: i32,
    role: Role,
    name: String,
    frame: Rect,
    enabled: bool,
    focused: bool,
    selected: bool,
    /// [`uia::ticked`].
    ticked: Option<&'static str>,
    secure: bool,
    offscreen: bool,
    pid: i32,
    class: String,
    in_a_page: bool,
    /// The same, of Firefox.
    in_firefox: bool,
}

/// The identity, process and window of an element whose cache has them.
fn ids(el: &IUIAutomationElement) -> (Option<u64>, Option<i32>, isize) {
    // SAFETY: getters of properties cached on a live element; the VARIANT
    // owns its array and frees it on drop. GetRuntimeId's array, used when
    // the id was not cached, is the caller's to destroy, and is.
    unsafe {
        let mut rid = el
            .GetCachedPropertyValue(UIA_PROPERTY_ID(property::RUNTIME_ID))
            .map(|v| variant_i32s(&v))
            .unwrap_or_default();
        if rid.is_empty()
            && let Ok(sa) = el.GetRuntimeId()
        {
            rid = i32_array(sa);
            super::com::destroy_array(sa);
        }
        let pid = el.CachedProcessId().ok().filter(|p| *p != 0);
        let hwnd = el.CachedNativeWindowHandle().map_or(0, |h| h.0 as isize);
        ((!rid.is_empty()).then(|| uia::identity(&rid)), pid, hwnd)
    }
}

/// The window with a handle as UI Automation tells it.
fn window(handle: isize) -> HWND {
    HWND(handle as *mut c_void)
}

fn read_cached(el: &IUIAutomationElement) -> Node {
    let (identity, pid, _) = ids(el);
    // SAFETY: as in `ids`: cached getters, whose BSTRs and VARIANTs own
    // their memory.
    unsafe {
        let flag = |r: windows_core::Result<windows_core::BOOL>| r.is_ok_and(|b| b.as_bool());
        let prop = |p: i32| el.GetCachedPropertyValue(UIA_PROPERTY_ID(p)).ok();
        let prop_bool = |p: i32| prop(p).and_then(|v| bool::try_from(&v).ok());
        let control_type = el.CachedControlType().map_or(0, |c| c.0);
        let secure = flag(el.CachedIsPassword());
        let framework = el.CachedFrameworkId().map(|b| text(&b)).unwrap_or_default();
        let class = el.CachedClassName().map(|b| text(&b)).unwrap_or_default();
        let toggle = prop(property::TOGGLE_STATE).and_then(|v| i32::try_from(&v).ok());
        let selected = prop_bool(property::SELECTION_ITEM_IS_SELECTED).unwrap_or(false);
        let ticked = uia::ticked(control_type, toggle, selected);
        let editable = prop_bool(property::IS_VALUE_PATTERN_AVAILABLE).unwrap_or(false)
            && !prop_bool(property::VALUE_IS_READ_ONLY).unwrap_or(true);
        let role = uia::role_of(&Facts {
            control_type,
            is_password: secure,
            is_dialog: prop_bool(property::IS_DIALOG).unwrap_or(false),
            heading_level: prop(property::HEADING_LEVEL)
                .and_then(|v| i32::try_from(&v).ok())
                .unwrap_or(0),
            framework: &framework,
            class: &class,
            editable,
        });
        Node {
            identity: identity.unwrap_or(0),
            control_type,
            role,
            name: el
                .CachedName()
                .map(|b| text(&b))
                .ok()
                .filter(|_| !uia::holds_a_popup(&class))
                .unwrap_or_default(),
            frame: el
                .CachedBoundingRectangle()
                .map(rect_of)
                .unwrap_or_default(),
            enabled: el.CachedIsEnabled().map_or(true, |b| b.as_bool()),
            focused: flag(el.CachedHasKeyboardFocus()),
            selected: selected && control_type != control::RADIO_BUTTON,
            ticked,
            secure,
            offscreen: flag(el.CachedIsOffscreen()),
            pid: pid.unwrap_or(0),
            class,
            in_a_page: matches!(framework.as_str(), "Chrome" | "Gecko"),
            in_firefox: framework == "Gecko",
        }
    }
}

/// Does it say that it is not on the screen?
fn is_offscreen(el: &IUIAutomationElement) -> bool {
    // SAFETY: a getter of a property cached on a live element.
    unsafe { el.CachedIsOffscreen().is_ok_and(|b| b.as_bool()) }
}

/// A group in a page may be a date or a time. Firefox, and Chromium of a time,
/// say so only by what is in it.
fn may_be_a_date(of: &Node) -> bool {
    of.control_type == control::GROUP && of.in_a_page
}

/// Is `inside` what a date or a time has: numbers with no text to write in?
/// The half of the day is a text in Firefox, and comes first in Korean.
fn holds_a_date(inside: impl Iterator<Item = IUIAutomationElement>) -> bool {
    /// "Month", "/", "Day", or "AM/PM", " ", "Hour", ":", "Minute".
    const FIRST: usize = 5;
    let mut parts = Vec::new();
    for (i, el) in inside.take(FIRST).enumerate() {
        let n = read_cached(&el);
        if n.control_type == control::SPINNER
            && pattern_of::<IUIAutomationTextPattern>(&el, pattern::TEXT).is_none()
        {
            parts.push(n.name);
        } else if i == 0 && n.control_type != control::EDIT {
            return false;
        }
    }
    are_a_date(parts.iter().map(String::as_str))
}

fn a_date() -> Role {
    Role::Other("date_field".into())
}

fn cached_children(el: &IUIAutomationElement) -> Vec<IUIAutomationElement> {
    // SAFETY: reads the children cached with `el`; no cross-process call.
    unsafe {
        let Ok(arr) = el.GetCachedChildren() else {
            return Vec::new();
        };
        let n = arr.Length().unwrap_or(0);
        (0..n).filter_map(|i| arr.GetElement(i).ok()).collect()
    }
}

fn pattern_of<T: Interface>(el: &IUIAutomationElement, id: i32) -> Option<T> {
    // SAFETY: asks a live element for a pattern interface; an element
    // without the pattern answers with an error or null, both None.
    unsafe { el.GetCurrentPatternAs::<T>(UIA_PATTERN_ID(id)).ok() }
}

/// The pattern of a slider for its number. Those of Windows' own apps have no
/// other value.
fn ranged(el: &IUIAutomationElement) -> Option<IUIAutomationRangeValuePattern> {
    pattern_of(el, pattern::RANGE_VALUE)
}

/// Where the slider `el` stands.
fn number_of(el: &IUIAutomationElement) -> Option<String> {
    // SAFETY: a getter on a live pattern.
    let n = unsafe { ranged(el)?.CurrentValue() }.ok()?;
    n.is_finite().then(|| uia::number(n))
}

/// The text of a document that is written in, as Notepad's, or of a field. Of
/// a very long one only the beginning and the end are asked for.
fn document_text(el: &IUIAutomationElement) -> Option<String> {
    let p = pattern_of::<IUIAutomationTextPattern>(el, pattern::TEXT)?;
    // Counted in UTF-16, where a character is one or two.
    let most = 2 * MAX_VALUE + 1;
    // SAFETY: calls on a live element's pattern and on ranges of its text,
    // which are ours; the BSTRs own what they hold.
    unsafe {
        let all = p.DocumentRange().ok()?;
        let start = text(&all.GetText(most as i32).ok()?);
        if start.encode_utf16().count() < most {
            return Some(uia::kept_value(&start));
        }
        let end = all.Clone().ok()?;
        let (from, to) = (TextPatternRangeEndpoint_Start, TextPatternRangeEndpoint_End);
        end.MoveEndpointByRange(from, &all, to).ok()?;
        end.MoveEndpointByUnit(from, TextUnit_Character, -(VALUE_END as i32))
            .ok()?;
        let end = text(&end.GetText(most as i32).ok()?);
        Some(uia::kept_value(&(start + &end)))
    }
}

/// All the text of the edit window that `el` is. UI Automation tells no more
/// than its beginning ([`uia::may_go_on`]), as its value and as its text.
fn window_text(el: &IUIAutomationElement) -> Option<String> {
    /// Of a text that goes on after so much, only this is read.
    const MOST: usize = 8 << 20;
    // SAFETY: a getter on a live element.
    let window = unsafe { el.CurrentNativeWindowHandle() }.ok()?;
    if window.is_invalid() {
        return None;
    }
    let ask = |message: u32, into: &mut [u16]| {
        let mut answer = 0;
        let to = match into.is_empty() {
            true => 0,
            false => into.as_mut_ptr() as isize,
        };
        // SAFETY: a query on a window that may be gone by now (it fails then).
        // Both messages are of those that Windows itself takes to another
        // process: the text comes into our buffer, which is as long as we say,
        // before the call returns.
        let answered = unsafe {
            SendMessageTimeoutW(
                window,
                message,
                WPARAM(into.len()),
                LPARAM(to),
                SMTO_ABORTIFHUNG,
                TIMEOUT_MS,
                Some(&mut answer),
            )
        };
        (answered.0 != 0).then_some(answer)
    };
    let long = ask(WM_GETTEXTLENGTH, &mut [])?.min(MOST);
    let mut all = vec![0; long + 1];
    let long = ask(WM_GETTEXT, &mut all)?.min(long);
    Some(uia::kept_value(&String::from_utf16_lossy(&all[..long])))
}

/// All that is in the field `el`, which gives `value` as its value.
fn field_text(el: &IUIAutomationElement, value: &str) -> String {
    let told = uia::kept_value(value);
    if !uia::may_go_on(value) {
        return told;
    }
    let all = [window_text(el), document_text(el)].into_iter().flatten();
    all.fold(told, |a, b| if b.len() > a.len() { b } else { a })
}

/// What it is (a control type), and the toolkit that made it.
fn toolkit(el: &IUIAutomationElement) -> (i32, String) {
    // SAFETY: getters on a live element.
    unsafe {
        (
            el.CurrentControlType().map_or(0, |c| c.0),
            el.CurrentFrameworkId().map_or(String::new(), |f| text(&f)),
        )
    }
}

/// The address of the page that the document `el` shows. (Both Chromium and
/// Firefox have it for the value.)
fn address_of(el: &IUIAutomationElement) -> PlatformResult<Option<String>> {
    // SAFETY: asks a live element for a pattern, and that for its value; the
    // BSTR owns its text.
    let value = unsafe {
        el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_PATTERN_ID(pattern::VALUE))
            .and_then(|p| p.CurrentValue())
    };
    Ok(in_time(value)?.and_then(|v| uia::web_address(&text(&v))))
}

/// What a page's app said of where it is. `None`: there is no such thing. An
/// error, if it did not answer.
fn in_time<T>(told: windows_core::Result<T>) -> PlatformResult<Option<T>> {
    match told.map_err(err("which page this is")) {
        Err(e @ PlatformError::Timeout(_)) => Err(e),
        told => Ok(told.ok()),
    }
}

/// Is this a field to type into?
fn typed_into(el: &IUIAutomationElement) -> bool {
    // SAFETY: a getter on a live element.
    let kind = unsafe { el.CurrentControlType() }.map_or(0, |c| c.0);
    matches!(kind, control::EDIT | control::SPINNER)
}

/// The window of `el`, if [`insert`] is for it.
fn takes_text(el: &IUIAutomationElement) -> Option<HWND> {
    // SAFETY: a getter on a live element.
    let window = unsafe { el.CurrentNativeWindowHandle() }.unwrap_or_default();
    keys::comes_late(&system::class_name(window)).then_some(window)
}

/// Put `text` where the cursor is in `el`, as an edit window does that itself:
/// the person can undo it. Only in one that does not get exactly what is typed
/// ([`keys::comes_late`]). Others may not want all that they would take so.
fn insert(el: &IUIAutomationElement, text: &str) -> PlatformResult<()> {
    /// `EM_REPLACESEL`.
    const REPLACE_SELECTION: u32 = 0x00C2;
    const CAN_BE_UNDONE: WPARAM = WPARAM(1);
    let Some(window) = takes_text(el) else {
        return Err(PlatformError::unsupported(
            "insert text: UI Automation cannot type at the caret, so it is typed instead",
        ));
    };
    let text = keys::edit_text(text);
    // SAFETY: a query on a window that may be gone by now (it fails then).
    // The message is of those whose text Windows itself takes to another
    // process, before the call returns: up to its NUL, which is there.
    let answered = unsafe {
        if GetWindowLongW(window, GWL_STYLE) & ES_READONLY != 0 {
            return Err(PlatformError::NotTaken(
                "nothing can be written there".into(),
            ));
        }
        SetLastError(WIN32_ERROR(0));
        SendMessageTimeoutW(
            window,
            REPLACE_SELECTION,
            CAN_BE_UNDONE,
            LPARAM(text.as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            TIMEOUT_MS,
            None,
        )
    };
    match answered.0 {
        0 => Err(unanswered("insert text")),
        _ => Ok(()),
    }
}

/// A cache request for `props` over `scope`. Properties this Windows does
/// not know (newer ones, on older versions) are left out.
fn cache_request(
    auto: &IUIAutomation,
    props: &[i32],
    scope: TreeScope,
    filter: Option<&IUIAutomationCondition>,
) -> PlatformResult<IUIAutomationCacheRequest> {
    let e = err("a UI Automation cache request");
    // SAFETY: calls on a live automation object and the request it made.
    unsafe {
        let c = auto.CreateCacheRequest().map_err(&e)?;
        for p in props {
            let _ = c.AddProperty(UIA_PROPERTY_ID(*p));
        }
        c.SetTreeScope(scope).map_err(&e)?;
        if let Some(f) = filter {
            c.SetTreeFilter(f).map_err(&e)?;
        }
        c.SetAutomationElementMode(AutomationElementMode_Full)
            .map_err(&e)?;
        Ok(c)
    }
}

/// `IUIAutomationPropertyChangedEventHandler`, with the new value as what it
/// is: its sender's, who frees it. The `windows` crate's own handler takes it
/// by value and frees it too, and a text freed twice ends the program.
#[windows_core::interface("40cd37d4-c756-4b0c-8c6f-bddfeeb13b50")]
unsafe trait IPropertyChanged: IUnknown {
    fn property_changed(
        &self,
        sender: *mut c_void,
        property: i32,
        value: ManuallyDrop<VARIANT>,
    ) -> HRESULT;
}

/// The handler object of one subscription: every event interface on one
/// COM object, which UI Automation calls on threads of its own.
#[windows_core::implement(
    IUIAutomationEventHandler,
    IUIAutomationFocusChangedEventHandler,
    IPropertyChanged,
    IUIAutomationStructureChangedEventHandler
)]
struct Events {
    sub: u64,
    router: Arc<EventRouter>,
    jobs: mpsc::Sender<Job>,
    /// Only this process's events reach the router.
    pinned: Option<i32>,
    /// Focus moving to another app makes it the one watched.
    follows: bool,
    focus_pid: AtomicI32,
}

impl Events {
    fn notify(&self, n: AxNotification, identity: Option<u64>, pid: Option<i32>) {
        if let Some(p) = self.pinned
            && pid != Some(p)
        {
            return;
        }
        self.router
            .ax_notification(ElementSource::Ax, n, identity, pid);
    }
}

impl IUIAutomationFocusChangedEventHandler_Impl for Events_Impl {
    fn HandleFocusChangedEvent(
        &self,
        sender: Ref<IUIAutomationElement>,
    ) -> windows_core::Result<()> {
        if let Some(el) = sender.as_ref() {
            let (identity, pid, _) = ids(el);
            if let Some(pid) = pid
                && self.follows
                && self.focus_pid.swap(pid, Ordering::SeqCst) != pid
            {
                let sub = self.sub;
                let _ = self
                    .jobs
                    .send(Box::new(move |u: &mut Uia| u.follow(sub, pid)));
            }
            self.notify(AxNotification::FocusedElementChanged, identity, pid);
        }
        Ok(())
    }
}

impl IUIAutomationEventHandler_Impl for Events_Impl {
    fn HandleAutomationEvent(
        &self,
        sender: Ref<IUIAutomationElement>,
        eventid: UIA_EVENT_ID,
    ) -> windows_core::Result<()> {
        if let Some(el) = sender.as_ref() {
            let (identity, pid, hwnd) = ids(el);
            if eventid.0 == event::WINDOW_OPENED
                && hwnd != 0
                && let Some(pid) = pid
            {
                let sub = self.sub;
                let _ = self
                    .jobs
                    .send(Box::new(move |u: &mut Uia| u.window_opened(sub, pid, hwnd)));
            }
            self.notify(uia::event_notification(eventid.0), identity, pid);
        }
        Ok(())
    }
}

impl IPropertyChanged_Impl for Events_Impl {
    /// # Safety
    ///
    /// As UI Automation calls it: `sender` is null or an element that lives
    /// for the duration of the call.
    unsafe fn property_changed(
        &self,
        sender: *mut c_void,
        property: i32,
        // Never read: it may be a password field's text.
        _value: ManuallyDrop<VARIANT>,
    ) -> HRESULT {
        // SAFETY: the caller guarantees it.
        if let Some(el) = unsafe { IUIAutomationElement::from_raw_borrowed(&sender) } {
            let (identity, pid, _) = ids(el);
            self.notify(uia::property_notification(property), identity, pid);
        }
        HRESULT(0)
    }
}

impl IUIAutomationStructureChangedEventHandler_Impl for Events_Impl {
    fn HandleStructureChangedEvent(
        &self,
        sender: Ref<IUIAutomationElement>,
        changetype: StructureChangeType,
        runtimeid: *const SAFEARRAY,
    ) -> windows_core::Result<()> {
        let (mut identity, pid, _) = sender.as_ref().map_or((None, None, 0), ids);
        // A removed child is named by its runtime id: its subtree goes.
        if changetype.0 == 1 {
            // SAFETY: UI Automation passes the removed child's runtime id
            // (or null), live for the duration of the call.
            let removed = unsafe { i32_array(runtimeid) };
            if !removed.is_empty() {
                identity = Some(uia::identity(&removed));
            }
        }
        self.notify(uia::structure_notification(changetype.0), identity, pid);
        Ok(())
    }
}

/// One subscription's handlers and what they are registered on.
struct Subscription {
    id: u64,
    events: IUIAutomationEventHandler,
    focus: IUIAutomationFocusChangedEventHandler,
    property: IUIAutomationPropertyChangedEventHandler,
    structure: IUIAutomationStructureChangedEventHandler,
    root: IUIAutomationElement,
    pinned: Option<i32>,
    /// Watched apps, most recently focused last, with their windows.
    apps: Vec<(i32, Vec<IUIAutomationElement>)>,
}

/// The automation object and what it keeps, owned by the UIA thread.
struct Uia {
    auto: IUIAutomation,
    walker: IUIAutomationTreeWalker,
    /// Sees nothing but documents.
    documents: IUIAutomationTreeWalker,
    /// The control view's subtree, [`uia::WALKED`] cached.
    walk: IUIAutomationCacheRequest,
    /// One element, [`uia::WALKED`] cached.
    one: IUIAutomationCacheRequest,
    /// One element's runtime id and value (the values query).
    values: IUIAutomationCacheRequest,
    value_cond: IUIAutomationCondition,
    /// Identity, process and window: what events carry.
    ids: IUIAutomationCacheRequest,
    name: IUIAutomationCacheRequest,
    handles: HashMap<u64, (IUIAutomationElement, u64)>,
    /// Handles of the elements with no runtime id.
    unnamed: uia::Handles,
    page: uia::PageToCome,
    /// The pages of each app made with Chromium, by its process.
    shown: Shown<i32, NativeHandle>,
    /// An app may have them from another process, as those with a WebView2 do:
    /// that of each such app, by the process of its pages.
    shown_in: HashMap<i32, i32>,
    generation: u64,
    jobs: mpsc::Sender<Job>,
    subs: Vec<Subscription>,
    next_sub: u64,
    quit: bool,
}

impl Uia {
    fn new(jobs: mpsc::Sender<Job>) -> PlatformResult<Uia> {
        let e = err("UI Automation");
        // SAFETY: COM is initialised (multithreaded) on this thread, which
        // owns every object made here.
        let (auto, view, walker, documents) = unsafe {
            let auto: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).map_err(&e)?;
            if let Ok(a2) = auto.cast::<IUIAutomation2>() {
                let _ = a2.SetConnectionTimeout(TIMEOUT_MS);
                let _ = a2.SetTransactionTimeout(TIMEOUT_MS);
            }
            let view = auto.ControlViewCondition().map_err(&e)?;
            let walker = auto.ControlViewWalker().map_err(&e)?;
            let kind = UIA_PROPERTY_ID(property::CONTROL_TYPE);
            let document = auto
                .CreatePropertyCondition(kind, &VARIANT::from(control::DOCUMENT))
                .map_err(&e)?;
            let documents = auto.CreateTreeWalker(&document).map_err(&e)?;
            (auto, view, walker, documents)
        };
        let walk = cache_request(&auto, &uia::WALKED, TreeScope_Subtree, Some(&view))?;
        let one = cache_request(&auto, &uia::WALKED, TreeScope_Element, None)?;
        let values = cache_request(
            &auto,
            &[property::RUNTIME_ID, property::VALUE_VALUE],
            TreeScope_Element,
            None,
        )?;
        let ids = cache_request(
            &auto,
            &[
                property::RUNTIME_ID,
                property::PROCESS_ID,
                property::NATIVE_WINDOW_HANDLE,
            ],
            TreeScope_Element,
            None,
        )?;
        let name = cache_request(&auto, &[property::NAME], TreeScope_Element, None)?;
        let value_cond = value_condition(&auto)?;
        Ok(Uia {
            auto,
            walker,
            documents,
            walk,
            one,
            values,
            value_cond,
            ids,
            name,
            handles: HashMap::new(),
            unnamed: uia::Handles::default(),
            page: uia::PageToCome::default(),
            shown: Shown::default(),
            shown_in: HashMap::new(),
            generation: 0,
            jobs,
            subs: Vec::new(),
            next_sub: 0,
            quit: false,
        })
    }

    /// Keep `el` for its handle (its identity's, or one of its own).
    fn keep(&mut self, identity: u64, el: &IUIAutomationElement) -> NativeHandle {
        let h = self.unnamed.handle(identity);
        self.handles.insert(h, (el.clone(), self.generation));
        NativeHandle(h)
    }

    fn element(&self, h: NativeHandle) -> PlatformResult<IUIAutomationElement> {
        self.handles
            .get(&h.0)
            .map(|(e, _)| e.clone())
            .ok_or(PlatformError::ElementGone)
    }

    fn next_generation(&mut self) {
        self.generation += 1;
        if self.handles.len() > MAX_HANDLES {
            let keep = self.generation.saturating_sub(2);
            self.handles.retain(|_, (_, g)| *g >= keep);
        }
    }

    /// The top-level windows of `pid`, `cache` applied to each; the
    /// foreground window first. Of the frames that show apps, only those with
    /// this one ([`system::framed`]).
    fn windows_of(
        &self,
        pid: i32,
        cache: &IUIAutomationCacheRequest,
    ) -> PlatformResult<Vec<IUIAutomationElement>> {
        let e = err("the app's windows");
        let app = system::framed(pid);
        let pid = app.map_or(pid, |(host, _)| host);
        // SAFETY: calls on live UI Automation objects of this thread.
        unsafe {
            let root = self.auto.GetRootElement().map_err(&e)?;
            let cond = self
                .auto
                .CreatePropertyCondition(UIA_PROPERTY_ID(property::PROCESS_ID), &VARIANT::from(pid))
                .map_err(&e)?;
            let arr = root
                .FindAllBuildCache(TreeScope_Children, &cond, cache)
                .map_err(&e)?;
            let n = arr.Length().map_err(&e)?;
            let mut windows: Vec<IUIAutomationElement> =
                (0..n).filter_map(|i| arr.GetElement(i).ok()).collect();
            if let Some((_, app)) = app {
                windows.retain(|w| system::app_of(window(ids(w).2)) == Some(app));
            }
            let fg = GetForegroundWindow().0 as isize;
            windows.sort_by_key(|w| ids(w).2 != fg);
            Ok(windows)
        }
    }

    /// The values of `window`'s elements that have one and are not
    /// password fields, by identity.
    fn values_of(&self, window: &IUIAutomationElement) -> HashMap<u64, String> {
        let mut out = HashMap::new();
        // SAFETY: as above; the values come from the elements' caches.
        unsafe {
            let Ok(arr) =
                window.FindAllBuildCache(TreeScope_Descendants, &self.value_cond, &self.values)
            else {
                return out;
            };
            for i in 0..arr.Length().unwrap_or(0) {
                let Ok(el) = arr.GetElement(i) else { continue };
                let (Some(id), _, _) = ids(&el) else { continue };
                let value = el
                    .GetCachedPropertyValue(UIA_PROPERTY_ID(property::VALUE_VALUE))
                    .ok()
                    .and_then(|v| BSTR::try_from(&v).ok())
                    .map(|b| text(&b))
                    .filter(|v| !v.is_empty());
                if let Some(v) = value {
                    out.insert(id, field_text(&el, &v));
                }
            }
        }
        out
    }

    fn snapshot(
        &mut self,
        scope: &ObserveScope,
        pinned: Option<i32>,
    ) -> PlatformResult<Vec<RawSnapshot>> {
        let pid = match (pinned, scope.pid) {
            (Some(p), Some(q)) if p != q => {
                return Err(PlatformError::PermissionDenied(format!(
                    "deskmage is scoped to process {p}, not {q}"
                )));
            }
            (Some(p), _) | (None, Some(p)) => p,
            (None, None) => system::foreground_pid()
                .ok_or_else(|| PlatformError::NotFound("no window is active".into()))?,
        };
        // In the pages of an app made with Chromium, everything is where it
        // is now ([`places`]).
        let mut walks = 0;
        loop {
            self.ask_pages(pid, Duration::ZERO);
            let (seen, pages) = self.look(pid, scope)?;
            walks += 1;
            let Some(pages) = pages else {
                return Ok(vec![seen]);
            };
            if self.shown.are(pid, &pages) {
                self.ask(&pages);
            }
            if walks == places::WALKS || !self.has_moved(&pages) {
                return Ok(vec![seen]);
            }
        }
    }

    /// Has the pages that the app `pid` was last seen to show, or that this process
    /// shows in an app, look where everything in them is, unless they did that
    /// within `fresh`.
    fn ask_pages(&mut self, pid: i32, fresh: Duration) {
        let pid = self.shown_in.get(&pid).copied().unwrap_or(pid);
        if let Some(pages) = self.shown.to_ask(&pid, fresh) {
            self.ask(&pages);
        }
    }

    /// Has each of `pages` look where everything in it is ([`places`]).
    fn ask(&self, pages: &Pages<NativeHandle>) {
        for _ in 0..places::ASKS {
            for (page, at) in pages.pages() {
                let page = self.element(*page);
                if page.is_ok_and(|page| !self.look_in(&page, *at)) {
                    return;
                }
            }
        }
    }

    /// Has `page` look at what is `at` there in it. `false`: its app does not
    /// answer.
    fn look_in(&self, page: &IUIAutomationElement, at: Point) -> bool {
        let pt = POINT {
            x: at.x.round() as i32,
            y: at.y.round() as i32,
        };
        let text = pattern_of::<IUIAutomationTextPattern>(page, pattern::TEXT);
        // The page itself is asked, which something else may cover, and then
        // what shows at that place.
        // SAFETY: calls on a live element's pattern and on the live
        // automation object.
        let (itself, shows) = unsafe {
            let itself = text.map(|text| text.RangeFromPoint(pt).map(drop));
            (itself, self.auto.ElementFromPoint(pt).map(drop))
        };
        let late = |asked| matches!(err("a page")(asked), PlatformError::Timeout(_));
        !itself
            .into_iter()
            .chain([shows])
            .filter_map(Result::err)
            .any(late)
    }

    /// Is any of what is in `pages` elsewhere than when it was read?
    fn has_moved(&self, pages: &Pages<NativeHandle>) -> bool {
        for (mark, was) in pages.marks() {
            let Ok(el) = self.element(*mark) else {
                continue;
            };
            // SAFETY: a getter on a live element.
            match in_time(unsafe { el.CurrentBoundingRectangle() }) {
                Ok(Some(now)) if Pages::<NativeHandle>::has_moved(was, &rect_of(now)) => {
                    return true;
                }
                Err(_) => return false,
                _ => {}
            }
        }
        false
    }

    /// The windows of the app `pid`, and the pages in them if it is made with
    /// Chromium.
    fn look(
        &mut self,
        pid: i32,
        scope: &ObserveScope,
    ) -> PlatformResult<(RawSnapshot, Option<Pages<NativeHandle>>)> {
        let mut windows = self.windows_of(pid, &self.walk.clone())?;
        // SAFETY: takes no arguments; the answer is only compared.
        let front = unsafe { GetForegroundWindow() }.0 as isize;
        let kinds: Vec<(String, bool)> = windows
            .iter()
            .map(|w| (read_cached(w).class, ids(w).2 == front))
            .collect();
        if !uia::looks_at_the_shells(&kinds) {
            let mut kinds = kinds.iter();
            windows.retain(|_| kinds.next().is_some_and(|(c, _)| !uia::is_the_shells(c)));
        }
        if windows.is_empty() {
            return Err(PlatformError::NotFound(format!(
                "process {pid} has no window on the desktop"
            )));
        }
        let mut values = HashMap::new();
        for w in &windows {
            values.extend(self.values_of(w));
        }
        let max_depth = scope.max_depth.unwrap_or(MAX_DEPTH);
        let mut elements: Vec<RawElement> = Vec::new();
        // Where each element is in there, by its identity.
        let mut seen: HashMap<u64, u32> = HashMap::new();
        // The pages, and how many windows were looked at with each. Whether
        // the first window has one with something in it, and any tabs.
        let (mut pages, mut looked) = (Vec::new(), 0);
        let (mut filled, mut tabs) = (false, false);
        // Those of Chromium.
        let mut asked = HashSet::new();
        // Each element, what it is in, how deep, and where that is.
        let mut stack: Vec<(IUIAutomationElement, Option<u32>, u32, uia::Where)> = windows
            .iter()
            .rev()
            .map(|w| (w.clone(), None, 0, uia::Where::Window))
            .collect();
        while let Some((el, parent, depth, place)) = stack.pop() {
            if elements.len() >= MAX_ELEMENTS {
                break;
            }
            if place.is_looked_through() && scope.visible_only && is_offscreen(&el) {
                // Most of a page does not show, and nothing else is read of it.
                if depth < max_depth {
                    let inside = cached_children(&el).into_iter().rev();
                    stack.extend(inside.map(|kid| (kid, parent, depth + 1, uia::Where::Hidden)));
                }
                continue;
            }
            let mut n = read_cached(&el);
            let kids = cached_children(&el);
            looked += usize::from(parent.is_none());
            if may_be_a_date(&n) && holds_a_date(kids.iter().cloned()) {
                n.role = a_date();
            }
            if parent.is_some() {
                let tell = match scope.visible_only {
                    true => uia::tells(place, n.offscreen, &n.frame),
                    false => uia::Tell::All,
                };
                match tell {
                    uia::Tell::All => {}
                    uia::Tell::Inside if depth < max_depth => {
                        let inside = kids.into_iter().rev();
                        stack.extend(inside.map(|kid| (kid, parent, depth + 1, place)));
                        continue;
                    }
                    uia::Tell::Inside | uia::Tell::Nothing => continue,
                }
                // A menu's second part is told in both of its pop-ups.
                let again = seen.get(&n.identity).map(|i| &elements[*i as usize]);
                if again.is_some_and(|e| e.label == n.name && e.frame == n.frame) {
                    continue;
                }
                if n.class == uia::POPUP {
                    let inside: Vec<Node> = kids.iter().map(read_cached).collect();
                    let inside: Vec<(i32, &str)> = inside
                        .iter()
                        .map(|k| (k.control_type, k.name.as_str()))
                        .collect();
                    if uia::is_a_key_tip(&inside) {
                        continue;
                    }
                }
            }
            tabs |= looked == 1 && n.role == Role::Tab;
            if n.control_type == control::DOCUMENT && n.in_a_page {
                filled |= looked == 1 && !kids.is_empty();
                pages.push((looked, el.clone()));
                if !n.in_firefox {
                    asked.insert(elements.len());
                    if let Some(its) = ids(&el).1.filter(|its| *its != pid) {
                        if self.shown_in.len() > 256 {
                            self.shown_in.clear();
                        }
                        self.shown_in.insert(its, pid);
                    }
                }
            }
            let idx = elements.len() as u32;
            if n.identity != 0 {
                seen.insert(n.identity, idx);
            }
            let handle = self.keep(n.identity, &el);
            elements.push(RawElement {
                handle,
                identity: n.identity,
                value: match n.role {
                    _ if n.secure => None,
                    Role::TextArea => document_text(&el).filter(|v| !v.is_empty()),
                    _ if n.ticked.is_some() => n.ticked.map(str::to_string),
                    _ => {
                        let told = values.get(&n.identity).cloned();
                        let slides = told.is_none() && n.role == Role::Slider;
                        slides.then(|| number_of(&el)).flatten().or(told)
                    }
                },
                label: shown_name(&n.role, n.name),
                role: n.role,
                frame: n.frame,
                enabled: n.enabled,
                focused: n.focused,
                selected: n.selected,
                secure: n.secure,
                parent,
            });
            if depth < max_depth {
                let place = place.inside(n.control_type, n.in_a_page);
                for kid in kids.into_iter().rev() {
                    stack.push((kid, Some(idx), depth + 1, place));
                }
            }
        }
        self.next_generation();
        let (_, _, first) = ids(&windows[0]);
        if scope.with_page && first == front {
            // A bubble of the browser's ("Save password?") is a window too,
            // with the page in the one behind it.
            let there = filled || !tabs && !pages.is_empty();
            let class = read_cached(&windows[0]).class;
            let now = std::time::Instant::now();
            if let Some(missed) = self.page.missed_for(first, &class, there, now) {
                if missed >= uia::PAGE_ASKED
                    && let Some(e) = elements.first()
                {
                    self.ask_what_is_in(&e.frame);
                }
                let app = system::app_context(pid, None);
                return Err(PlatformError::Starting(app.name));
            }
        }
        let title = elements
            .first()
            .map(|e| e.label.clone())
            .filter(|t| !t.is_empty());
        let mut app = system::app_context(pid, title);
        // The one in front comes first, and another one may lie behind it. A
        // dialog has none.
        let first = pages.first().map(|(window, _)| *window);
        let pages = pages.iter().filter(|(window, _)| Some(*window) == first);
        app.url = pages
            .take(MAX_FRAMES)
            .find_map(|(_, page)| address_of(page).ok().flatten());
        let told = elements.iter().enumerate().map(|(i, e)| Told {
            element: e.handle,
            parent: e.parent,
            page: asked.contains(&i),
            place: Some(e.frame),
        });
        let asked = Pages::of(told);
        let seen = RawSnapshot {
            source: ElementSource::Ax,
            app,
            elements,
        };
        Ok((seen, asked))
    }

    /// A live element from one whose cache was just built.
    fn live_from(&mut self, fresh: &IUIAutomationElement) -> PlatformResult<LiveElement> {
        let mut n = read_cached(fresh);
        if may_be_a_date(&n) && holds_a_date(self.inside(fresh)) {
            n.role = a_date();
        }
        // Never a password field's, nor all of a document.
        let value = match n.role {
            _ if n.secure => None,
            Role::TextArea => document_text(fresh),
            _ if n.ticked.is_some() => n.ticked.map(str::to_string),
            _ if n.control_type == control::DOCUMENT => None,
            _ => pattern_of::<IUIAutomationValuePattern>(fresh, pattern::VALUE)
                // SAFETY: a getter on a live pattern; the BSTR owns its text.
                .and_then(|p| unsafe { p.CurrentValue() }.ok())
                .map(|b| field_text(fresh, &text(&b))),
        };
        let value = value.filter(|v| !v.is_empty());
        let slides = value.is_none() && n.role == Role::Slider;
        let value = slides.then(|| number_of(fresh)).flatten().or(value);
        // SAFETY: a walker call on a live element, its result's cache read.
        let parent_label = unsafe {
            self.walker
                .GetParentElementBuildCache(fresh, &self.name)
                .ok()
                .and_then(|p| p.CachedName().ok())
        }
        .map(|b| text(&b))
        .filter(|s| !s.is_empty());
        let handle = self.keep(n.identity, fresh);
        let mut app = system::app_context(n.pid, None);
        if n.in_a_page {
            app.url = self.page_of(fresh)?;
        }
        // Once Firefox has emptied the editor of a page for somebody, the
        // cursor of some stays in front of each letter that is typed.
        let by_keys = n.in_firefox && n.role.is_text_input() && self.inside(fresh).next().is_some();
        // (So are the parts of a date, which the engine knows by their names.)
        let number = n.in_a_page && n.control_type == control::SPINNER;
        Ok(LiveElement {
            label: shown_name(&n.role, n.name),
            role: n.role,
            value,
            frame: n.frame,
            placed: true,
            enabled: n.enabled,
            focused: n.focused,
            secure: n.secure,
            parent_label,
            autocomplete: None,
            input_type: number.then(|| "number".into()),
            by_keys,
            identity: n.identity,
            handle,
            app,
        })
    }

    /// The address of the page that `el` is in: of the outermost one, for
    /// something in a frame of it. `None` for what is around a page, as the
    /// address bar is. An error, if the app does not answer: that is no reason
    /// to take it for none, as in some pages Return sends a message.
    fn page_of(&self, el: &IUIAutomationElement) -> PlatformResult<Option<String>> {
        let mut page = None;
        let mut at = el.clone();
        for _ in 0..MAX_FRAMES {
            // SAFETY: a call on a live walker and a live element. Where no
            // document is above it, the answer is none, or the desktop.
            let document = in_time(unsafe { self.documents.NormalizeElement(&at) })?;
            let Some(document) = document else { break };
            // SAFETY: a getter on a live element.
            let kind = in_time(unsafe { document.CurrentControlType() })?;
            if kind.is_none_or(|k| k.0 != control::DOCUMENT) {
                break;
            }
            page = address_of(&document)?.or(page);
            // SAFETY: a call on a live walker and a live element. Only the
            // desktop has no parent.
            let up = in_time(unsafe { self.walker.GetParentElement(&document) })?;
            let Some(up) = up else { break };
            at = up;
        }
        Ok(page)
    }

    /// What is right in `el`, one after the other, each with its cache.
    fn inside(&self, el: &IUIAutomationElement) -> impl Iterator<Item = IUIAutomationElement> {
        // SAFETY: a walker call on a live element. One with nothing in it has
        // no first.
        let first = unsafe { self.walker.GetFirstChildElementBuildCache(el, &self.one) };
        std::iter::successors(first.ok(), |at| {
            // SAFETY: the same; the last one has no next.
            unsafe { self.walker.GetNextSiblingElementBuildCache(at, &self.one) }.ok()
        })
    }

    /// What the field `el` has in it, if it is one in a page, and that matters
    /// for `text` to be put in.
    fn holds(&self, el: &IUIAutomationElement, text: &str) -> uia::Holds {
        let (kind, framework) = toolkit(el);
        let inside = self.inside(el).map(|el| read_cached(&el).control_type);
        uia::holds(kind, &framework, text.contains(['\n', '\r']), inside)
    }

    fn set_value(&self, el: &IUIAutomationElement, text: &str) -> PlatformResult<()> {
        let e = err("set value");
        let (kind, framework) = toolkit(el);
        if kind == control::SLIDER
            && let Some(p) = ranged(el)
        {
            let n = text.trim().parse::<f64>().ok().filter(|n| n.is_finite());
            let n = n.ok_or_else(|| PlatformError::NotTaken("this takes a number".into()))?;
            // SAFETY: a call on a live pattern.
            return unsafe { p.SetValue(n) }.map_err(e);
        }
        match self.holds(el, text) {
            uia::Holds::Nothing => {}
            uia::Holds::Parts => {
                let why = "this has no value but in its parts: set each of them instead";
                return Err(PlatformError::NotTaken(why.into()));
            }
            uia::Holds::Text => {
                return Err(PlatformError::unsupported(
                    "set value: the page of an editor hears only of what is typed: type it instead",
                ));
            }
        }
        let p = pattern_of::<IUIAutomationValuePattern>(el, pattern::VALUE).ok_or_else(|| {
            PlatformError::unsupported("set value: the element has no value to set")
        })?;
        // An editor in a page keeps the CR, and may start no line for it.
        let v = BSTR::from(match framework.as_str() {
            "Chrome" | "Gecko" => text.replace("\r\n", "\n"),
            _ => keys::with_line_ends(text),
        });
        // SAFETY: a call on a live pattern; the BSTR outlives it.
        unsafe { p.SetValue(&v) }.map_err(e)
    }

    fn live(&mut self, el: &IUIAutomationElement) -> PlatformResult<LiveElement> {
        if let Some(pid) = ids(el).1 {
            self.ask_pages(pid, places::LAST);
        }
        // SAFETY: rebuilds the cache of a live element (a stale one fails).
        let fresh = unsafe { el.BuildUpdatedCache(&self.one) }.map_err(err("read the element"))?;
        self.live_from(&fresh)
    }

    fn press(&self, el: &IUIAutomationElement) -> PlatformResult<()> {
        let e = err("press");
        let (kind, framework) = toolkit(el);
        if kind == control::TREE_ITEM && self.is_a_folder_tree(el) {
            return Err(PlatformError::unsupported(
                "press: a folder in this tree opens on a click only, so it is clicked instead",
            ));
        }
        // SAFETY: pattern calls on a live element's patterns.
        unsafe {
            if uia::a_click_selects(kind, &framework)
                && let Some(p) =
                    pattern_of::<IUIAutomationSelectionItemPattern>(el, pattern::SELECTION_ITEM)
            {
                p.Select().map_err(&e)?;
                // A click gives its list the keys too. In an app behind
                // another one, that would bring it to the front.
                if el.CurrentProcessId().ok() == system::foreground_pid() {
                    let _ = el.SetFocus();
                }
                return Ok(());
            }
            if let Some(p) = pattern_of::<IUIAutomationInvokePattern>(el, pattern::INVOKE) {
                return p.Invoke().map_err(e);
            }
            if let Some(p) = pattern_of::<IUIAutomationTogglePattern>(el, pattern::TOGGLE) {
                return p.Toggle().map_err(e);
            }
            if let Some(p) =
                pattern_of::<IUIAutomationSelectionItemPattern>(el, pattern::SELECTION_ITEM)
            {
                return p.Select().map_err(e);
            }
            if let Some(p) =
                pattern_of::<IUIAutomationExpandCollapsePattern>(el, pattern::EXPAND_COLLAPSE)
            {
                let collapsed = p
                    .CurrentExpandCollapseState()
                    .map_or(true, |s| s == ExpandCollapseState_Collapsed);
                return if collapsed { p.Expand() } else { p.Collapse() }.map_err(e);
            }
            if uia::has_default_action(&framework)
                && let Some(p) = pattern_of::<IUIAutomationLegacyIAccessiblePattern>(
                    el,
                    pattern::LEGACY_IACCESSIBLE,
                )
            {
                return p.DoDefaultAction().map_err(e);
            }
        }
        Err(PlatformError::unsupported(
            "press: the element offers no action, so it is clicked instead",
        ))
    }

    /// Close the open list of a combo box that `entry`, which was just chosen,
    /// is in, if it is in one. A click on it does that. Without the pointer,
    /// Chromium for one leaves it open: the next Return would choose again.
    fn close_list(&self, entry: &IUIAutomationElement) {
        let mut at = entry.clone();
        // The list may be an element of its own between the two.
        for _ in 0..2 {
            // SAFETY: calls on live elements and on a pattern of one; what is
            // gone by now fails, which ends this.
            unsafe {
                let Ok(up) = self.walker.GetParentElement(&at) else {
                    return;
                };
                if toolkit(&up).0 != control::COMBO_BOX {
                    at = up;
                    continue;
                }
                let of =
                    pattern_of::<IUIAutomationExpandCollapsePattern>(&up, pattern::EXPAND_COLLAPSE);
                let is_open = |p: &IUIAutomationExpandCollapsePattern| {
                    let state = p.CurrentExpandCollapseState();
                    state.is_ok_and(|s| s == ExpandCollapseState_Expanded)
                };
                if let Some(p) = of.filter(is_open) {
                    let _ = p.Collapse();
                }
                return;
            }
        }
    }

    /// Is it a folder in the tree beside a list of files?
    fn is_a_folder_tree(&self, el: &IUIAutomationElement) -> bool {
        let mut at = el.clone();
        for _ in 0..12 {
            // SAFETY: calls on live elements; one that is gone, or that has
            // no parent, ends the walk.
            unsafe {
                if at
                    .CurrentClassName()
                    .is_ok_and(|c| uia::is_a_folder_tree(&text(&c)))
                {
                    return true;
                }
                let Ok(up) = self.walker.GetParentElement(&at) else {
                    return false;
                };
                at = up;
            }
        }
        false
    }

    /// Open it, as a double-click does: what invoking a list's item does,
    /// or else its default action when that is one.
    fn open(&self, el: &IUIAutomationElement) -> PlatformResult<()> {
        let e = err("open");
        let (_, framework) = toolkit(el);
        // SAFETY: pattern calls on a live element's patterns.
        unsafe {
            if let Some(p) = pattern_of::<IUIAutomationInvokePattern>(el, pattern::INVOKE) {
                return p.Invoke().map_err(e);
            }
            if let Some(p) =
                pattern_of::<IUIAutomationLegacyIAccessiblePattern>(el, pattern::LEGACY_IACCESSIBLE)
                && uia::has_default_action(&framework)
                && p.CurrentDefaultAction().is_ok_and(|a| !a.is_empty())
            {
                return p.DoDefaultAction().map_err(e);
            }
        }
        Err(PlatformError::unsupported(
            "open: the element cannot be opened; it is double-clicked in drive mode",
        ))
    }

    fn show_menu(&self, el: &IUIAutomationElement) -> PlatformResult<()> {
        let with_a_menu: IUIAutomationElement3 = el.cast().map_err(|_| {
            PlatformError::unsupported(
                "menu: this Windows shows no element's menu; it is right-clicked in drive mode",
            )
        })?;
        let (kind, framework) = toolkit(el);
        // SAFETY: calls on a live element and its pattern.
        unsafe {
            // A right-click selects a file that is not selected. Asked for its
            // menu, File Explorer adds it to those that are, and "Delete"
            // would be for all of them.
            if uia::a_click_selects(kind, &framework)
                && let Some(p) =
                    pattern_of::<IUIAutomationSelectionItemPattern>(el, pattern::SELECTION_ITEM)
                && !p.CurrentIsSelected().is_ok_and(|s| s.as_bool())
            {
                p.Select().map_err(err("select it for its menu"))?;
            }
            with_a_menu.ShowContextMenu()
        }
        .map_err(err("menu"))
    }

    fn scroll(&self, el: &IUIAutomationElement, dx: i32, dy: i32) -> PlatformResult<()> {
        let mut at = Some(el.clone());
        for _ in 0..8 {
            let Some(e) = at else { break };
            if let Some(p) = pattern_of::<IUIAutomationScrollPattern>(&e, pattern::SCROLL) {
                // SAFETY: getters and a setter on a live scroll pattern and
                // its element.
                unsafe {
                    let r = e
                        .CurrentBoundingRectangle()
                        .map(rect_of)
                        .unwrap_or_default();
                    let h = (dx != 0)
                        .then(|| {
                            uia::scrolled_percent(
                                p.CurrentHorizontalScrollPercent().unwrap_or(uia::NO_SCROLL),
                                p.CurrentHorizontalViewSize().unwrap_or(100.0),
                                r.w,
                                f64::from(dx),
                            )
                        })
                        .flatten();
                    let v = (dy != 0)
                        .then(|| {
                            uia::scrolled_percent(
                                p.CurrentVerticalScrollPercent().unwrap_or(uia::NO_SCROLL),
                                p.CurrentVerticalViewSize().unwrap_or(100.0),
                                r.h,
                                f64::from(dy),
                            )
                        })
                        .flatten();
                    if h.is_some() || v.is_some() {
                        return p
                            .SetScrollPercent(
                                h.unwrap_or(uia::NO_SCROLL),
                                v.unwrap_or(uia::NO_SCROLL),
                            )
                            .map_err(err("scroll"));
                    }
                }
            }
            // SAFETY: a walker call on a live element.
            at = unsafe { self.walker.GetParentElement(&e) }.ok();
        }
        Err(PlatformError::unsupported(
            "scroll: nothing around the element scrolls that way, so the wheel is used",
        ))
    }

    /// How high that is, around `el`, which scrolls up and down, if something
    /// says so.
    fn scrolls_in(&self, el: &IUIAutomationElement) -> Option<f64> {
        let mut at = el.clone();
        for _ in 0..MAX_DEPTH {
            let p = pattern_of::<IUIAutomationScrollPattern>(&at, pattern::SCROLL);
            // SAFETY: getters on a live pattern and its element, and a walker
            // call on that.
            unsafe {
                if p.is_some_and(|p| p.CurrentVerticallyScrollable().is_ok_and(|b| b.as_bool())) {
                    return at.CurrentBoundingRectangle().ok().map(|r| rect_of(r).h);
                }
                at = self.walker.GetParentElement(&at).ok()?;
            }
        }
        None
    }

    fn raise(&self, el: &IUIAutomationElement) -> PlatformResult<()> {
        let mut at = Some(el.clone());
        let mut hwnd = HWND::default();
        for _ in 0..64 {
            let Some(e) = at else { break };
            // SAFETY: getters and a walker call on live elements.
            unsafe {
                if let Ok(h) = e.CurrentNativeWindowHandle()
                    && !h.is_invalid()
                {
                    hwnd = h;
                    break;
                }
                at = self.walker.GetParentElement(&e).ok();
            }
        }
        if hwnd.is_invalid() {
            return Err(PlatformError::unsupported(
                "raise: the element has no window",
            ));
        }
        if system::bring_to_front(hwnd) {
            return Ok(());
        }
        // SAFETY: window calls on a handle UI Automation gave (a stale one
        // fails harmlessly).
        unsafe {
            let root = GetAncestor(hwnd, GA_ROOT);
            let top = if root.is_invalid() { hwnd } else { root };
            // UI Automation's focus can bring a window forward where
            // SetForegroundWindow is refused.
            if let Ok(w) = self.auto.ElementFromHandle(top) {
                let _ = w.SetFocus();
            }
            if GetForegroundWindow() == top {
                Ok(())
            } else {
                Err(PlatformError::unsupported(
                    "raise: Windows kept the window in the background",
                ))
            }
        }
    }

    fn perform(&mut self, el: &IUIAutomationElement, op: ElementOp) -> PlatformResult<()> {
        match op {
            // A field's default action can be what Return does in it, which
            // sends a message in a chat. A press only puts the cursor there.
            ElementOp::Press if typed_into(el) => {
                // SAFETY: a call on a live element.
                unsafe { el.SetFocus() }.map_err(err("focus"))
            }
            ElementOp::Press => {
                self.press(el)?;
                if toolkit(el).0 == control::LIST_ITEM {
                    self.close_list(el);
                }
                Ok(())
            }
            ElementOp::Open => self.open(el),
            ElementOp::ShowMenu => self.show_menu(el),
            // SAFETY: a call on a live element.
            ElementOp::Focus => unsafe { el.SetFocus() }.map_err(err("focus")),
            ElementOp::SetValue(v) => self.set_value(el, &v),
            ElementOp::InsertText(t) => insert(el, &t),
            ElementOp::ScrollBy { dx, dy } => self.scroll(el, dx, dy),
            ElementOp::Raise => self.raise(el),
        }
    }

    /// The element that gets the keys, if one does. An error, if its app does
    /// not answer.
    fn focused(&mut self, scope: Option<i32>) -> PlatformResult<Option<LiveElement>> {
        // SAFETY: a call on the live automation object.
        let el = unsafe { self.auto.GetFocusedElementBuildCache(&self.one) };
        self.found(el, "what has the keys", scope)
    }

    /// The default button of the dialog in front. Only classic dialogs
    /// (`#32770`) can be asked: to other windows the message means
    /// something else.
    fn default_button(&mut self, scope: Option<i32>) -> PlatformResult<Option<LiveElement>> {
        // SAFETY: queries on windows that may be gone by now (they fail
        // then); the answer is written before the call returns, which it
        // does in time also for a window that hangs.
        let button = unsafe {
            let dialog = GetForegroundWindow();
            let mut class = [0u16; 16];
            let n = GetClassNameW(dialog, &mut class);
            if String::from_utf16_lossy(&class[..n.max(0) as usize]) != "#32770" {
                return Ok(None);
            }
            let mut found = 0usize;
            SetLastError(WIN32_ERROR(0));
            let answered = SendMessageTimeoutW(
                dialog,
                DM_GETDEFID,
                WPARAM(0),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                TIMEOUT_MS,
                Some(&mut found),
            );
            if answered.0 == 0 {
                return match unanswered("the default button") {
                    e @ PlatformError::Timeout(_) => Err(e),
                    _ => Ok(None),
                };
            }
            let (id, has) = (found & 0xffff, (found >> 16) & 0xffff);
            if has != DC_HASDEFID as usize {
                return Ok(None);
            }
            match GetDlgItem(Some(dialog), id as i32) {
                Ok(button) => button,
                Err(_) => return Ok(None),
            }
        };
        // SAFETY: a lookup by window handle; a window already gone fails.
        let el = unsafe { self.auto.ElementFromHandleBuildCache(button, &self.one) };
        self.found(el, "the default button", scope)
    }

    /// The element that Windows found, if it is in `scope`. An error, if its
    /// app does not answer.
    fn found(
        &mut self,
        el: windows_core::Result<IUIAutomationElement>,
        what: &'static str,
        scope: Option<i32>,
    ) -> PlatformResult<Option<LiveElement>> {
        let el = match el.map_err(err(what)) {
            Err(e @ PlatformError::Timeout(_)) => return Err(e),
            el => el.ok(),
        };
        let live = el.map(|el| self.live_from(&el)).transpose()?;
        Ok(live.and_then(|live| in_scope(live, scope)))
    }

    /// Has the browser look at what is in the page in `window`
    /// ([`uia::PAGE_ASKED`]).
    fn ask_what_is_in(&self, window: &Rect) {
        let at = window.center();
        let pt = POINT {
            x: at.x.round() as i32,
            y: at.y.round() as i32,
        };
        // SAFETY: a call on the live automation object.
        let _ = unsafe { self.auto.ElementFromPoint(pt) };
    }

    /// Everything on the desktop is in some element, so a failure is not
    /// “nothing”: what is there does not answer, or may not be asked. Nor is
    /// something outside of the scope.
    fn hit_test(&mut self, at: Point, scope: Option<i32>) -> PlatformResult<LiveElement> {
        let pt = POINT {
            x: at.x.round() as i32,
            y: at.y.round() as i32,
        };
        // SAFETY: a call on the live automation object.
        let el = unsafe { self.auto.ElementFromPointBuildCache(pt, &self.one) }
            .map_err(err("what is at that place"))?;
        in_scope(self.live_from(&el)?, scope).ok_or(PlatformError::Blind)
    }

    /// `el`, then what holds it, up to its window: in the control view, as a
    /// snapshot walks it.
    fn holders(&mut self, el: &IUIAutomationElement) -> PlatformResult<Vec<Holder>> {
        let e = err("what holds the element");
        // SAFETY: calls on the live automation object and on an element,
        // whose cache is built again (a stale one fails).
        let (desktop, mut at) = unsafe {
            let root = self.auto.GetRootElementBuildCache(&self.ids).map_err(&e)?;
            (ids(&root).0, el.BuildUpdatedCache(&self.one).map_err(&e)?)
        };
        let mut all = Vec::new();
        while all.len() < 96 {
            let n = read_cached(&at);
            if n.identity != 0 && Some(n.identity) == desktop {
                break;
            }
            all.push(Holder {
                handle: self.keep(n.identity, &at),
                identity: n.identity,
                role: n.role,
            });
            // SAFETY: a walker call on a live element. One that has no
            // parent answers with null, which is an error with code 0.
            match unsafe { self.walker.GetParentElementBuildCache(&at, &self.one) } {
                Ok(up) => at = up,
                Err(none) if none.code().is_ok() => break,
                Err(failed) => return Err(e(failed)),
            }
        }
        Ok(all)
    }

    /// Password fields showing within `region`, and the windows of
    /// credential stores there (all of them). A window whose tree cannot
    /// be read is masked whole.
    fn secure_rects(&self, region: Rect, exclude: &[String]) -> PlatformResult<Vec<Rect>> {
        let e = err("password fields");
        let mut out = Vec::new();
        let ours = system::own_integrity_level();
        // SAFETY: calls on live UI Automation objects of this thread.
        unsafe {
            let root = self.auto.GetRootElement().map_err(&e)?;
            let all = self.auto.CreateTrueCondition().map_err(&e)?;
            let tops = root
                .FindAllBuildCache(TreeScope_Children, &all, &self.one)
                .map_err(&e)?;
            let secure = self
                .auto
                .CreatePropertyCondition(
                    UIA_PROPERTY_ID(property::IS_PASSWORD),
                    &VARIANT::from(true),
                )
                .map_err(&e)?;
            for i in 0..tops.Length().map_err(&e)? {
                let Ok(w) = tops.GetElement(i) else { continue };
                let n = read_cached(&w);
                if n.offscreen || !n.frame.intersects(&region) {
                    continue;
                }
                // An app UI Automation may not see into (UIPI answers for it
                // with nothing, not an error): masked whole.
                if !uia::password_search_sees(system::integrity_level(n.pid), ours) {
                    out.push(n.frame);
                    continue;
                }
                let app = system::app_of(window(ids(&w).2)).unwrap_or(n.pid);
                let exe = system::process_exe(app).unwrap_or_default();
                let stem = exe
                    .strip_suffix(".exe")
                    .or(exe.strip_suffix(".EXE"))
                    .unwrap_or(&exe);
                if is_password_manager(&exe)
                    || is_password_manager(stem)
                    || exclude
                        .iter()
                        .any(|x| x.eq_ignore_ascii_case(stem) || x.eq_ignore_ascii_case(&exe))
                {
                    out.push(n.frame);
                    continue;
                }
                match self.secure_fields(&w, &secure) {
                    Some(fields) => {
                        let show = fields
                            .iter()
                            .filter(|f| !f.offscreen && f.frame.intersects(&region));
                        out.extend(show.map(|f| f.frame));
                    }
                    // Unreadable: masked whole, never shown unchecked.
                    None => out.push(n.frame),
                }
            }
        }
        Ok(out)
    }

    /// The password fields in the window `w`, told apart by `secure`: in a
    /// page of Chromium's where each was, and where it is now ([`places`]).
    /// `None`, if they cannot be read.
    fn secure_fields(
        &self,
        w: &IUIAutomationElement,
        secure: &IUIAutomationCondition,
    ) -> Option<Vec<Node>> {
        let read = || {
            // SAFETY: a search in a live element, and calls on what it found.
            let found = unsafe {
                let found = w.FindAllBuildCache(TreeScope_Descendants, secure, &self.one);
                let found = found.ok()?;
                let n = found.Length().unwrap_or(0);
                (0..n).filter_map(move |i| found.GetElement(i).ok())
            };
            Some(found.map(|el| (read_cached(&el), el)).collect::<Vec<_>>())
        };
        let before = read()?;
        let in_a_page = before.iter().filter(|(n, _)| n.in_a_page && !n.in_firefox);
        let in_a_page: Vec<_> = in_a_page.take(4).collect();
        for _ in 0..places::ASKS {
            for (_, field) in &in_a_page {
                // SAFETY: a call on a live walker and a live element. Where no
                // document is above it, the answer is none, or the desktop.
                let page = unsafe { self.documents.NormalizeElementBuildCache(field, &self.one) };
                if let Ok(page) = page
                    && !self.look_in(&page, read_cached(&page).frame.center())
                {
                    return None;
                }
            }
        }
        let now = match in_a_page.is_empty() {
            true => Vec::new(),
            false => read()?,
        };
        Some(before.into_iter().chain(now).map(|(n, _)| n).collect())
    }

    fn subscribe(
        &mut self,
        router: Arc<EventRouter>,
        pinned: Option<i32>,
        follows: bool,
    ) -> PlatformResult<u64> {
        self.next_sub += 1;
        let id = self.next_sub;
        let obj = ComObject::new(Events {
            sub: id,
            router,
            jobs: self.jobs.clone(),
            pinned,
            follows,
            focus_pid: AtomicI32::new(0),
        });
        let events: IUIAutomationEventHandler = obj.to_interface();
        let focus: IUIAutomationFocusChangedEventHandler = obj.to_interface();
        let structure: IUIAutomationStructureChangedEventHandler = obj.to_interface();
        let e = err("UI Automation events");
        let property: IUIAutomationPropertyChangedEventHandler =
            obj.to_interface::<IPropertyChanged>().cast().map_err(&e)?;
        // SAFETY: registrations on the live automation object; the handler
        // objects are kept until they are removed.
        let root = unsafe {
            let root = self.auto.GetRootElement().map_err(&e)?;
            self.auto
                .AddFocusChangedEventHandler(&self.ids, &focus)
                .map_err(&e)?;
            self.auto
                .AddAutomationEventHandler(
                    UIA_EVENT_ID(event::WINDOW_OPENED),
                    &root,
                    TreeScope_Children,
                    &self.ids,
                    &events,
                )
                .map_err(&e)?;
            root
        };
        self.subs.push(Subscription {
            id,
            events,
            focus,
            property,
            structure,
            root,
            pinned,
            apps: Vec::new(),
        });
        if let Some(pid) = pinned.or_else(system::foreground_pid) {
            self.follow(id, pid);
        }
        Ok(id)
    }

    /// Register a subscription's handlers on one window.
    fn register(&self, s: &Subscription, window: &IUIAutomationElement) {
        // SAFETY: registrations on the live automation object.
        unsafe {
            for ev in event::WATCHED {
                let _ = self.auto.AddAutomationEventHandler(
                    UIA_EVENT_ID(ev),
                    window,
                    TreeScope_Subtree,
                    &self.ids,
                    &s.events,
                );
            }
            let props: Vec<UIA_PROPERTY_ID> = uia::WATCHED_PROPERTIES
                .iter()
                .map(|p| UIA_PROPERTY_ID(*p))
                .collect();
            let _ = self.auto.AddPropertyChangedEventHandlerNativeArray(
                window,
                TreeScope_Subtree,
                &self.ids,
                &s.property,
                &props,
            );
            let _ = self.auto.AddStructureChangedEventHandler(
                window,
                TreeScope_Subtree,
                &self.ids,
                &s.structure,
            );
        }
    }

    fn unregister(&self, s: &Subscription, window: &IUIAutomationElement) {
        // SAFETY: removals of registrations made by `register`.
        unsafe {
            for ev in event::WATCHED {
                let _ = self
                    .auto
                    .RemoveAutomationEventHandler(UIA_EVENT_ID(ev), window, &s.events);
            }
            let _ = self
                .auto
                .RemovePropertyChangedEventHandler(window, &s.property);
            let _ = self
                .auto
                .RemoveStructureChangedEventHandler(window, &s.structure);
        }
    }

    /// Watch `pid`'s windows for subscription `sub` (it now has focus).
    fn follow(&mut self, sub: u64, pid: i32) {
        let pid = system::framed(pid).map_or(pid, |(_, app)| app);
        let Some(i) = self.subs.iter().position(|s| s.id == sub) else {
            return;
        };
        let mut s = self.subs.swap_remove(i);
        if s.pinned.is_none_or(|p| p == pid) {
            if let Some(at) = s.apps.iter().position(|(p, _)| *p == pid) {
                let app = s.apps.remove(at);
                s.apps.push(app);
            } else {
                let windows = self.windows_of(pid, &self.ids.clone()).unwrap_or_default();
                for w in &windows {
                    self.register(&s, w);
                }
                s.apps.push((pid, windows));
                while s.apps.len() > MAX_WATCHED {
                    let (_, old) = s.apps.remove(0);
                    for w in &old {
                        self.unregister(&s, w);
                    }
                }
            }
        }
        self.subs.push(s);
    }

    /// A new top-level window: watched with its app's.
    fn window_opened(&mut self, sub: u64, pid: i32, hwnd: isize) {
        let Some(i) = self.subs.iter().position(|s| s.id == sub) else {
            return;
        };
        if !self.subs[i].apps.iter().any(|(p, _)| *p == pid) {
            return;
        }
        // SAFETY: a lookup by window handle; a window already gone fails.
        let Ok(w) = (unsafe {
            self.auto
                .ElementFromHandleBuildCache(HWND(hwnd as *mut core::ffi::c_void), &self.ids)
        }) else {
            return;
        };
        let s = self.subs.swap_remove(i);
        self.register(&s, &w);
        let mut s = s;
        if let Some((_, windows)) = s.apps.iter_mut().find(|(p, _)| *p == pid) {
            windows.push(w);
        }
        self.subs.push(s);
    }

    fn unsubscribe(&mut self, sub: u64) {
        let Some(i) = self.subs.iter().position(|s| s.id == sub) else {
            return;
        };
        let s = self.subs.swap_remove(i);
        for (_, windows) in &s.apps {
            for w in windows {
                self.unregister(&s, w);
            }
        }
        // SAFETY: removals of the registrations `subscribe` made.
        unsafe {
            let _ = self.auto.RemoveAutomationEventHandler(
                UIA_EVENT_ID(event::WINDOW_OPENED),
                &s.root,
                &s.events,
            );
            let _ = self.auto.RemoveFocusChangedEventHandler(&s.focus);
        }
    }

    fn shutdown(&mut self) {
        // SAFETY: removes every handler this object registered.
        let _ = unsafe { self.auto.RemoveAllEventHandlers() };
        self.subs.clear();
        self.handles.clear();
    }
}

/// The values query's condition ([`uia::value_query`]).
fn value_condition(auto: &IUIAutomation) -> PlatformResult<IUIAutomationCondition> {
    let e = err("UI Automation conditions");
    let mut cond: Option<IUIAutomationCondition> = None;
    for (prop, m) in uia::value_query() {
        // SAFETY: condition objects made by the live automation object.
        let c = unsafe {
            match m {
                Matches::Is(b) => auto
                    .CreatePropertyCondition(UIA_PROPERTY_ID(prop), &VARIANT::from(b))
                    .map_err(&e)?,
                Matches::Not(v) => {
                    let is = auto
                        .CreatePropertyCondition(UIA_PROPERTY_ID(prop), &VARIANT::from(v))
                        .map_err(&e)?;
                    auto.CreateNotCondition(&is).map_err(&e)?
                }
            }
        };
        cond = Some(match cond {
            None => c,
            // SAFETY: as above.
            Some(prev) => unsafe { auto.CreateAndCondition(&prev, &c) }.map_err(&e)?,
        });
    }
    cond.ok_or_else(|| PlatformError::Backend("an empty values query".into()))
}

fn in_scope(live: LiveElement, scope: Option<i32>) -> Option<LiveElement> {
    match scope {
        Some(pid) if live.app.pid != Some(pid) => None,
        _ => Some(live),
    }
}

/// The UIA thread, and the way jobs reach it.
struct Worker {
    jobs: mpsc::Sender<Job>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Worker {
    fn start() -> PlatformResult<Worker> {
        let (tx, rx) = mpsc::channel::<Job>();
        let (ready_tx, ready_rx) = mpsc::channel::<PlatformResult<()>>();
        let jobs = tx.clone();
        let thread = std::thread::Builder::new()
            .name("deskmage-uia".into())
            .spawn(move || {
                let _com = Com::init();
                let mut uia = match Uia::new(jobs) {
                    Ok(u) => {
                        let _ = ready_tx.send(Ok(()));
                        u
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                while let Ok(job) = rx.recv() {
                    job(&mut uia);
                    if uia.quit {
                        break;
                    }
                }
                uia.shutdown();
            })
            .map_err(|e| PlatformError::Backend(format!("the UI Automation thread: {e}")))?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Worker {
                jobs: tx,
                thread: Mutex::new(Some(thread)),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err(gone())
            }
        }
    }

    fn call<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Uia) -> PlatformResult<T> + Send + 'static,
    ) -> PlatformFuture<'static, T> {
        let (tx, rx) = oneshot::channel();
        let sent = self
            .jobs
            .send(Box::new(move |u: &mut Uia| {
                let _ = tx.send(f(u));
            }))
            .is_ok();
        Box::pin(async move {
            if !sent {
                return Err(gone());
            }
            rx.await.map_err(|_| gone())?
        })
    }

    /// For callers that cannot await (never the UIA thread itself).
    fn blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Uia) -> PlatformResult<T> + Send + 'static,
    ) -> PlatformResult<T> {
        let (tx, rx) = mpsc::channel();
        self.jobs
            .send(Box::new(move |u: &mut Uia| {
                let _ = tx.send(f(u));
            }))
            .map_err(|_| gone())?;
        rx.recv().map_err(|_| gone())?
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.jobs.send(Box::new(|u: &mut Uia| u.quit = true));
        let thread = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(t) = thread
            && t.thread().id() != std::thread::current().id()
        {
            let _ = t.join();
        }
    }
}

/// UI Automation for the whole desktop, or for one process.
pub struct WinAccessibility {
    worker: Worker,
    scope: Option<i32>,
    attached: Mutex<Option<u64>>,
}

impl std::fmt::Debug for WinAccessibility {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WinAccessibility")
            .field("scope", &self.scope)
            .finish()
    }
}

impl WinAccessibility {
    pub fn new() -> PlatformResult<Self> {
        system::dpi_aware();
        Ok(WinAccessibility {
            worker: Worker::start()?,
            scope: None,
            attached: Mutex::new(None),
        })
    }

    /// Only ever observes and acts in `pid`.
    pub fn scoped_to(pid: i32) -> PlatformResult<Self> {
        let mut a = Self::new()?;
        a.scope = Some(pid);
        Ok(a)
    }

    pub fn scope(&self) -> Option<i32> {
        self.scope
    }

    /// Follow focus, and deliver the changes of the apps followed (or of
    /// the scoped one) to `router`.
    pub fn attach(&self, router: Arc<EventRouter>) -> PlatformResult<()> {
        let scope = self.scope;
        let id = self
            .worker
            .blocking(move |u| u.subscribe(router, scope, scope.is_none()))?;
        let old = self
            .attached
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(id);
        if let Some(old) = old {
            let _ = self
                .worker
                .jobs
                .send(Box::new(move |u: &mut Uia| u.unsubscribe(old)));
        }
        Ok(())
    }

    /// Password fields and credential-store windows showing within
    /// `region` (global pixels), for the capture mask. `exclude`: more
    /// apps (executable names) whose windows are masked whole.
    pub fn secure_rects(&self, region: Rect, exclude: Vec<String>) -> PlatformResult<Vec<Rect>> {
        self.worker
            .blocking(move |u| u.secure_rects(region, &exclude))
    }

    /// The probe `deskmage doctor` makes: the desktop's name.
    pub fn probe() -> Result<String, String> {
        let a = Self::new().map_err(|e| e.to_string())?;
        a.worker
            .blocking(|u| {
                // SAFETY: calls on the live automation object.
                let root = unsafe { u.auto.GetRootElementBuildCache(&u.name) }
                    .map_err(err("the desktop"))?;
                // SAFETY: a cached getter.
                Ok(unsafe { root.CachedName() }
                    .map(|b| text(&b))
                    .unwrap_or_default())
            })
            .map_err(|e| e.to_string())
    }
}

impl PlatformAccessibility for WinAccessibility {
    fn name(&self) -> &'static str {
        "windows-uia"
    }

    fn has_access_keys(&self) -> bool {
        true
    }

    fn snapshot<'a>(&'a self, scope: &'a ObserveScope) -> PlatformFuture<'a, Vec<RawSnapshot>> {
        let (scope, pinned) = (scope.clone(), self.scope);
        self.worker.call(move |u| u.snapshot(&scope, pinned))
    }

    fn read_live(&self, handle: NativeHandle) -> PlatformFuture<'_, LiveElement> {
        let scope = self.scope;
        self.worker.call(move |u| {
            let el = u.element(handle)?;
            let live = u.live(&el)?;
            in_scope(live, scope).ok_or_else(|| {
                PlatformError::PermissionDenied("that element is outside the scoped app".into())
            })
        })
    }

    fn perform(&self, handle: NativeHandle, op: ElementOp) -> PlatformFuture<'_, ()> {
        let scope = self.scope;
        self.worker.call(move |u| {
            let el = u.element(handle)?;
            if let Some(pid) = scope {
                let live = u.live(&el)?;
                if live.app.pid != Some(pid) {
                    return Err(PlatformError::PermissionDenied(format!(
                        "that element is outside the app deskmage is scoped to (pid {pid})"
                    )));
                }
            }
            u.perform(&el, op)
        })
    }

    fn offers<'a>(&'a self, handle: NativeHandle, op: &'a ElementOp) -> PlatformFuture<'a, bool> {
        match op {
            ElementOp::InsertText(_) => self
                .worker
                .call(move |u| Ok(takes_text(&u.element(handle)?).is_some())),
            ElementOp::SetValue(v) => {
                let v = v.clone();
                self.worker
                    .call(move |u| Ok(u.holds(&u.element(handle)?, &v) != uia::Holds::Text))
            }
            _ => Box::pin(async { Ok(true) }),
        }
    }

    fn taken(&self, handle: NativeHandle) -> PlatformFuture<'_, Taken> {
        self.worker.call(move |u| {
            let el = u.element(handle)?;
            let (kind, framework) = toolkit(&el);
            // SAFETY: a getter on a live element; the BSTR owns its text.
            let aria = unsafe { el.CurrentAriaProperties() };
            let aria = aria.map_or(String::new(), |a| text(&a));
            Ok(uia::taken(kind, &framework, &aria))
        })
    }

    /// Nothing more can be asked for.
    fn bring_into_view(&self, handle: NativeHandle, clear: bool) -> PlatformFuture<'_, bool> {
        self.worker.call(move |u| {
            let el = u.element(handle)?;
            let item = pattern_of::<IUIAutomationScrollItemPattern>(&el, pattern::SCROLL_ITEM);
            // SAFETY: a call on a live pattern.
            Ok(!clear && item.is_some_and(|p| unsafe { p.ScrollIntoView() }.is_ok()))
        })
    }

    fn out_of_sight(&self, handle: NativeHandle) -> PlatformFuture<'_, bool> {
        self.worker.call(move |u| {
            let el = u.element(handle)?;
            // SAFETY: a getter on a live element.
            let now = in_time(unsafe { el.CurrentIsOffscreen() })?;
            Ok(now.is_some_and(|b| b.as_bool()))
        })
    }

    fn wheel_goes(&self, handle: NativeHandle) -> PlatformFuture<'_, Option<f64>> {
        self.worker.call(move |u| {
            let el = u.element(handle)?;
            // SAFETY: getters on a live element.
            let (place, pid) = unsafe { (el.CurrentBoundingRectangle(), el.CurrentProcessId()) };
            let scale = in_time(place)?.map_or(1.0, |r| system::scale_at(rect_of(r).center()));
            let exe = in_time(pid)?.and_then(system::process_exe);
            let app = keys::Turns::of(&toolkit(&el).1, exe.as_deref().unwrap_or_default());
            let lines = system::wheel_lines();
            let high = match app.by_its_height(lines) {
                true => u.scrolls_in(&el),
                false => None,
            };
            Ok(Some(keys::notch_goes(app, lines, scale, high)))
        })
    }

    fn draws_at_once(&self, handle: NativeHandle) -> PlatformFuture<'_, bool> {
        self.worker.call(move |u| {
            let el = u.element(handle)?;
            let (kind, framework) = toolkit(&el);
            let value = pattern_of::<IUIAutomationValuePattern>(&el, pattern::VALUE);
            // SAFETY: a getter on a live pattern; the BSTR owns its text.
            let value = value.and_then(|p| unsafe { p.CurrentValue() }.ok());
            let value = value.map_or(String::new(), |v| text(&v));
            let inside = u.inside(&el).map(|el| read_cached(&el).control_type);
            Ok(uia::draws_at_once(kind, &framework, &value, inside))
        })
    }

    fn range(&self, handle: NativeHandle) -> PlatformFuture<'_, Option<SliderRange>> {
        self.worker.call(move |u| {
            let el = u.element(handle)?;
            Ok(ranged(&el).and_then(|p| {
                // SAFETY: getters on a live pattern.
                unsafe {
                    Some(SliderRange {
                        from: p.CurrentMinimum().ok()?,
                        to: p.CurrentMaximum().ok()?,
                        at: p.CurrentValue().ok().filter(|n| n.is_finite()),
                    })
                }
            }))
        })
    }

    fn focused(&self) -> PlatformFuture<'_, Option<LiveElement>> {
        let scope = self.scope;
        self.worker.call(move |u| u.focused(scope))
    }

    fn default_button(
        &self,
        _near: Option<NativeHandle>,
        _pid: Option<i32>,
    ) -> PlatformFuture<'_, Option<LiveElement>> {
        let scope = self.scope;
        self.worker.call(move |u| u.default_button(scope))
    }

    fn hit_test(&self, at: Point) -> PlatformFuture<'_, Option<LiveElement>> {
        let scope = self.scope;
        self.worker.call(move |u| u.hit_test(at, scope).map(Some))
    }

    fn holders(&self, handle: NativeHandle) -> PlatformFuture<'_, Vec<Holder>> {
        self.worker.call(move |u| {
            let el = u.element(handle)?;
            u.holders(&el)
        })
    }

    fn frontmost(&self) -> PlatformFuture<'_, AppContext> {
        Box::pin(async {
            let pid = system::foreground_pid()
                .ok_or_else(|| PlatformError::NotFound("no window is active".into()))?;
            Ok(system::app_context(pid, system::foreground_title()))
        })
    }

    fn open_app<'a>(&'a self, name: &'a str) -> PlatformFuture<'a, AppContext> {
        if let Some(pid) = self.scope {
            return Box::pin(async move {
                Err(PlatformError::PermissionDenied(format!(
                    "deskmage is scoped to process {pid} and opens no other app"
                )))
            });
        }
        let name = name.to_string();
        Box::pin(async move { super::shell::open_app(name).await })
    }

    fn today(&self) -> PlatformFuture<'_, Option<String>> {
        Box::pin(async { Ok(Some(system::today())) })
    }

    fn installed(&self) -> PlatformFuture<'_, Vec<String>> {
        Box::pin(super::shell::installed())
    }

    fn navigate<'a>(&'a self, url: &'a str) -> PlatformFuture<'a, Option<AppContext>> {
        if let Some(pid) = self.scope {
            return Box::pin(async move {
                Err(PlatformError::PermissionDenied(format!(
                    "deskmage is scoped to process {pid} and opens no page"
                )))
            });
        }
        let url = url.to_string();
        Box::pin(async move { super::shell::open_url(url).await.map(|()| None) })
    }

    fn watch(&self, pid: i32, router: Arc<EventRouter>) -> PlatformResult<StreamHandle> {
        if let Some(scope) = self.scope
            && scope != pid
        {
            return Err(PlatformError::PermissionDenied(format!(
                "deskmage is scoped to process {scope}, not {pid}"
            )));
        }
        let id = self
            .worker
            .blocking(move |u| u.subscribe(router, Some(pid), false))?;
        let jobs = self.worker.jobs.clone();
        Ok(StreamHandle::new(move || {
            let _ = jobs.send(Box::new(move |u: &mut Uia| u.unsubscribe(id)));
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deskmage_core::frame::FramePipeline;

    /// How many references an object has.
    fn references(of: &IUnknown) -> u32 {
        // SAFETY: a live object's reference is added and given back.
        unsafe {
            (of.vtable().AddRef)(of.as_raw());
            (of.vtable().Release)(of.as_raw())
        }
    }

    /// UI Automation frees the value it sends with a property's change. A
    /// handler that frees it too ends the program, sooner or later.
    #[test]
    fn a_property_event_leaves_its_value_to_the_sender() {
        let (jobs, _jobs) = mpsc::channel::<Job>();
        let registry = Arc::new(Mutex::new(Default::default()));
        let events = ComObject::new(Events {
            sub: 1,
            router: EventRouter::new(registry, FramePipeline::default()),
            jobs,
            pinned: None,
            follows: false,
            focus_pid: AtomicI32::new(0),
        });
        let handler: IUIAutomationPropertyChangedEventHandler =
            events.to_interface::<IPropertyChanged>().cast().unwrap();
        // An object as the value: its references can be counted.
        let object: IUnknown = handler.cast().unwrap();
        let value = VARIANT::from(object.clone());
        let before = references(&object);
        for _ in 0..3 {
            // SAFETY: a call on a live handler, with a value that outlives it.
            unsafe {
                handler.HandlePropertyChangedEvent(None, UIA_PROPERTY_ID(property::NAME), &value)
            }
            .unwrap();
        }
        assert_eq!(references(&object), before);
    }
}

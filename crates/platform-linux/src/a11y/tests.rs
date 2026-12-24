//! The AT-SPI client against a fake desktop over a socket pair: the same
//! calls, signatures and replies as on a Linux accessibility bus.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use deskmage_core::events::{AxNotification, EventRouter};
use deskmage_core::frame::FramePipeline;
use deskmage_core::geometry::{Point, Rect};
use deskmage_core::platform::{ElementOp, ObserveScope, PlatformAccessibility, PlatformError};
use deskmage_core::snapshot::{RawElement, RawSnapshot, Role, SnapshotRegistry};
use zbus::Connection;

use super::apps::DesktopApp;
use super::fake::{self, Desktop, Node, Shared};
use super::roles::{role, state};
use super::*;
use crate::dbus::BusThread;
use crate::dbus::testing::pair;
use crate::windows::Windows;

pub(crate) const APP: &str = ":1.7";
pub(crate) const OTHER: &str = ":1.9";
const OTHER_PID: u32 = 4_000_001;

pub(crate) fn p(n: u32) -> String {
    format!("/org/a11y/atspi/accessible/{n}")
}

/// A sign-in window (active) and an iconified one in one app; a terminal
/// with a sudo password prompt in another.
pub(crate) fn desktop() -> Shared {
    let mut d = Desktop::new();
    d.app(APP, std::process::id(), "Login Demo");
    d.add(
        APP,
        &p(1),
        ROOT_PATH,
        Node::new(role::FRAME, "Sign in — Demo")
            .at(100, 100, 400, 400)
            .state(state::ACTIVE),
    );
    d.add(
        APP,
        &p(2),
        &p(1),
        Node::new(role::PANEL, "").at(100, 130, 400, 270),
    );
    d.add(
        APP,
        &p(3),
        &p(2),
        Node::new(role::LABEL, "Email").at(110, 140, 60, 20),
    );
    let mut email = Node::new(role::ENTRY, "")
        .at(180, 140, 200, 24)
        .state(state::FOCUSABLE)
        .state(state::SINGLE_LINE)
        .text("me@example.com")
        .with(EDITABLE_TEXT);
    email.labelled_by = Some((APP.into(), p(3)));
    email.caret = 2;
    d.add(APP, &p(4), &p(2), email);
    d.add(
        APP,
        &p(5),
        &p(2),
        Node::new(role::PASSWORD_TEXT, "Password")
            .at(180, 180, 200, 24)
            .text("hunter2")
            .with(EDITABLE_TEXT),
    );
    d.add(
        APP,
        &p(6),
        &p(2),
        Node::new(role::CHECK_BOX, "Remember me")
            .at(180, 220, 120, 20)
            .actions(&["toggle"]),
    );
    d.add(
        APP,
        &p(7),
        &p(2),
        Node::new(role::BUTTON, "Sign in")
            .at(180, 260, 80, 30)
            .actions(&["click"]),
    );
    let mut volume = Node::new(role::SLIDER, "Volume")
        .at(180, 300, 100, 20)
        .with(VALUE);
    volume.value = 0.5;
    d.add(APP, &p(8), &p(2), volume);
    d.add(
        APP,
        &p(9),
        &p(2),
        Node::new(role::BUTTON, "Hidden")
            .without(state::SHOWING)
            .actions(&["click"]),
    );
    d.add(APP, &p(10), &p(9), Node::new(role::LABEL, "Inside hidden"));
    d.add(
        APP,
        &p(11),
        ROOT_PATH,
        Node::new(role::FRAME, "Other window")
            .without(state::SHOWING)
            .state(state::ICONIFIED),
    );
    let mut doc = Node::new(role::DOCUMENT_WEB, "Docs")
        .at(100, 400, 400, 100)
        .with(DOCUMENT);
    doc.attributes
        .insert("DocURL".into(), "https://example.com/docs".into());
    d.add(APP, &p(12), &p(1), doc);

    d.app(OTHER, OTHER_PID, "Terminal");
    d.add(
        OTHER,
        &p(1),
        ROOT_PATH,
        Node::new(role::FRAME, "sudo").at(600, 100, 300, 200),
    );
    d.add(
        OTHER,
        &p(2),
        &p(1),
        Node::new(role::PASSWORD_TEXT, "Password:")
            .at(620, 150, 200, 24)
            .text("root-secret"),
    );
    d.shared()
}

/// A backend over `desktop`, its connection made on the backend's own bus
/// thread; and the fake's end, kept open.
pub(crate) fn backend(desktop: &Shared, scope: Option<i32>) -> (LinuxAccessibility, Connection) {
    backend_on(desktop, scope, None)
}

/// As [`backend`], where `windows` says where the apps' windows are.
fn backend_on(
    desktop: &Shared,
    scope: Option<i32>,
    windows: Option<Arc<dyn Windows>>,
) -> (LinuxAccessibility, Connection) {
    let bus = BusThread::start("test-atspi").unwrap();
    let d = desktop.clone();
    let (client, server) = bus
        .block(async move { Ok(pair(move |b| fake::serve(b, &d)).await) })
        .unwrap();
    let mut ax = LinuxAccessibility::with_bus(bus, Some(client), windows);
    ax.scope = scope;
    (ax, server)
}

fn visible() -> ObserveScope {
    ObserveScope {
        visible_only: true,
        ..Default::default()
    }
}

fn find<'a>(s: &'a RawSnapshot, label: &str) -> &'a RawElement {
    s.elements
        .iter()
        .find(|e| e.label == label)
        .unwrap_or_else(|| panic!("no {label:?} in {:#?}", s.elements))
}

#[tokio::test]
async fn a_snapshot_walks_the_active_app_and_reads_what_a_person_sees() {
    let desk = desktop();
    let (ax, _server) = backend(&desk, None);
    let snaps = ax.snapshot(&visible()).await.unwrap();
    assert_eq!(snaps.len(), 1);
    let s = &snaps[0];
    assert_eq!(s.app.name, "Login Demo");
    assert_eq!(s.app.pid, Some(std::process::id() as i32));
    assert_eq!(s.app.window_title.as_deref(), Some("Sign in — Demo"));
    assert_eq!(s.app.url.as_deref(), Some("https://example.com/docs"));
    assert_eq!(s.app.bundle_id, apps::app_identity(std::process::id()));

    let button = find(s, "Sign in");
    assert_eq!(button.role, Role::Button);
    assert_eq!(button.frame, Rect::new(180.0, 260.0, 80.0, 30.0));
    assert!(button.enabled && !button.focused && !button.secure);
    let panel = &s.elements[button.parent.unwrap() as usize];
    assert_eq!(panel.role, Role::Group);
    let window = &s.elements[panel.parent.unwrap() as usize];
    assert_eq!(window.role, Role::Window);

    // An unnamed field takes its label's name, and its text is its value.
    let email = find(s, "Email");
    let email = if email.role == Role::StaticText {
        s.elements
            .iter()
            .find(|e| e.label == "Email" && e.role == Role::TextField)
            .expect("the email field, labelled by its label")
    } else {
        email
    };
    assert_eq!(email.value.as_deref(), Some("me@example.com"));
    assert_eq!(find(s, "Remember me").value.as_deref(), Some("0"));
    assert_eq!(find(s, "Volume").value.as_deref(), Some("0.5"));

    // Not on screen: left out, with what is under it.
    for gone in ["Hidden", "Inside hidden", "Other window"] {
        assert!(s.elements.iter().all(|e| e.label != gone), "{gone}");
    }
    // Handles are identities, and stable across snapshots.
    let again = ax.snapshot(&visible()).await.unwrap();
    assert_eq!(find(&again[0], "Sign in").handle, button.handle);
    assert_eq!(button.handle.0, button.identity);
}

#[tokio::test]
async fn rows_and_buttons_without_a_name_go_by_the_text_in_them() {
    let desk = desktop();
    {
        let mut d = desk.lock().unwrap();
        let mut n = 40;
        // Each: the object, and the texts in it, one level further down.
        let mut add = |role: u32, name: &str, texts: &[(u32, &str)]| {
            let own = n;
            d.add(
                APP,
                &p(own),
                &p(2),
                Node::new(role, name)
                    .at(180, 340 + own as i32, 200, 24)
                    .actions(&["click"]),
            );
            d.add(APP, &p(own + 1), &p(own), Node::new(role::FILLER, ""));
            for (i, (role, text)) in (own + 2..).zip(texts) {
                d.add(APP, &p(i), &p(own + 1), Node::new(*role, text));
            }
            n += 10;
            own
        };
        // A picture with initials in it comes before the name.
        add(
            role::LIST_ITEM,
            "",
            &[(role::LABEL, "AS"), (role::LABEL, "Anna Silva")],
        );
        add(role::BUTTON, "", &[(role::LABEL, "Delete all")]);
        add(role::TABLE_CELL, "", &[(role::LABEL, "7")]);
        add(role::LIST_ITEM, "Tom", &[(role::LABEL, "Not me")]);
        add(
            role::LIST_ITEM,
            "",
            &[(role::ENTRY, "A field"), (role::LABEL, "")],
        );
        add(role::FILLER, "", &[(role::LABEL, "In a group")]);
    }
    let (ax, _server) = backend(&desk, None);
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let named = |r: Role| -> Vec<&str> {
        let e = s.elements.iter().filter(|e| e.role == r);
        e.map(|e| e.label.as_str()).collect()
    };
    assert_eq!(named(Role::Row), ["Anna Silva", "Tom", ""]);
    assert_eq!(named(Role::Cell), ["7"]);
    assert!(named(Role::Button).contains(&"Delete all"));
    assert!(!named(Role::Group).contains(&"In a group"));
    // Read again before a step, each has the same name.
    for e in &s.elements {
        let live = ax.read_live(e.handle).await.unwrap();
        assert_eq!(live.label, e.label);
    }
}

#[tokio::test]
async fn a_window_that_takes_every_click_is_a_dialog() {
    let desk = desktop();
    desk.lock()
        .unwrap()
        .node(APP, &p(1))
        .states
        .push(state::MODAL);
    let (ax, _server) = backend(&desk, None);
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    assert_eq!(find(s, "Sign in — Demo").role, Role::Dialog);
}

#[tokio::test]
async fn a_password_field_is_secure_and_its_text_is_never_read() {
    let desk = desktop();
    let (ax, _server) = backend(&desk, None);
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let pw = find(s, "Password");
    assert_eq!(pw.role, Role::SecureTextField);
    assert!(pw.secure);
    assert_eq!(pw.value, None);
    let live = ax.read_live(pw.handle).await.unwrap();
    assert!(live.secure && live.value.is_none());
    assert_eq!(live.parent_label, None, "the panel is unnamed");
    let read = desk.lock().unwrap().texts_read.clone();
    assert!(
        !read.contains(&(APP.to_string(), p(5))),
        "the password's text was read: {read:?}"
    );
    assert!(read.contains(&(APP.to_string(), p(4))));
}

#[tokio::test]
async fn presses_values_text_and_focus_reach_the_app() {
    let desk = desktop();
    let (ax, _server) = backend(&desk, None);
    let s = ax.snapshot(&visible()).await.unwrap().remove(0);
    let h = |label: &str, r: Role| {
        s.elements
            .iter()
            .find(|e| e.label == label && e.role == r)
            .unwrap()
            .handle
    };
    let (button, check, email, volume, label) = (
        h("Sign in", Role::Button),
        h("Remember me", Role::CheckBox),
        h("Email", Role::TextField),
        h("Volume", Role::Slider),
        h("Email", Role::StaticText),
    );

    ax.perform(button, ElementOp::Press).await.unwrap();
    ax.perform(check, ElementOp::Press).await.unwrap();
    assert_eq!(
        ax.read_live(check).await.unwrap().value.as_deref(),
        Some("1")
    );
    ax.perform(email, ElementOp::SetValue("you@example.org".into()))
        .await
        .unwrap();
    ax.perform(email, ElementOp::InsertText("XY".into()))
        .await
        .unwrap();
    assert_eq!(
        ax.read_live(email).await.unwrap().value.as_deref(),
        Some("yoXYu@example.org")
    );
    ax.perform(volume, ElementOp::SetValue("0.75".into()))
        .await
        .unwrap();
    assert_eq!(
        ax.read_live(volume).await.unwrap().value.as_deref(),
        Some("0.75")
    );
    ax.perform(email, ElementOp::Focus).await.unwrap();
    let focused = ax.focused().await.unwrap().expect("a focused element");
    assert_eq!(focused.handle, email);
    assert_eq!(focused.parent_label, None);

    let log = desk.lock().unwrap().log.clone();
    assert_eq!(
        log,
        [
            format!("DoAction {} click", p(7)),
            format!("DoAction {} toggle", p(6)),
            format!("SetTextContents {} you@example.org", p(4)),
            format!("InsertText {} 2 XY", p(4)),
            format!("CurrentValue {} 0.75", p(8)),
            format!("GrabFocus {}", p(4)),
        ]
    );

    // What AT-SPI cannot do is Unsupported, so the engine uses input.
    for (h, op) in [
        (label, ElementOp::Press),
        (volume, ElementOp::ScrollBy { dx: 0, dy: 3 }),
        (button, ElementOp::Raise),
        (volume, ElementOp::SetValue("loud".into())),
    ] {
        match ax.perform(h, op.clone()).await {
            Err(PlatformError::Unsupported(_)) => {}
            other => panic!("{op:?}: {other:?}"),
        }
    }
}

/// A field's "activate" is what Return does in it: a chat would send.
#[tokio::test]
async fn a_press_on_a_text_field_only_puts_the_focus_in_it() {
    let desk = desktop();
    let chat = Node::new(role::ENTRY, "Reply")
        .at(180, 400, 200, 24)
        .text("half a mess")
        .with(EDITABLE_TEXT)
        .actions(&["activate"]);
    desk.lock().unwrap().add(APP, &p(41), &p(2), chat);
    let (ax, _server) = backend(&desk, None);
    let s = ax.snapshot(&visible()).await.unwrap().remove(0);
    let reply = find(&s, "Reply").handle;
    assert!(ax.offers(reply, &ElementOp::Press).await.unwrap());
    ax.perform(reply, ElementOp::Press).await.unwrap();
    for op in [ElementOp::Open, ElementOp::ShowMenu] {
        assert!(!ax.offers(reply, &op).await.unwrap(), "{op:?}");
        let r = ax.perform(reply, op).await;
        assert!(matches!(r, Err(PlatformError::Unsupported(_))), "{r:?}");
    }
    let log = &desk.lock().unwrap().log;
    assert_eq!(*log, [format!("GrabFocus {}", p(41))]);
}

#[tokio::test]
async fn a_number_box_is_set_by_its_number() {
    let desk = desktop();
    let mut minute = Node::new(role::SPIN_BUTTON, "Minute")
        .at(180, 400, 40, 24)
        .text("05")
        .with(EDITABLE_TEXT)
        .with(VALUE);
    (minute.value, minute.range) = (5.0, (0.0, 59.0));
    minute.caret = 0;
    desk.lock().unwrap().add(APP, &p(40), &p(2), minute);
    let (ax, _server) = backend(&desk, None);
    let s = ax.snapshot(&visible()).await.unwrap().remove(0);
    let minute = find(&s, "Minute").handle;
    let set = async |v: &str| ax.perform(minute, ElementOp::SetValue(v.into())).await;
    set("30").await.unwrap();
    set("07").await.unwrap();
    // The planner hears what the box takes.
    for wrong in ["07:30", "60", "-1", "half past"] {
        let e = set(wrong).await.unwrap_err();
        let want = PlatformError::NotTaken("this box takes a number from 0 to 59".into());
        assert_eq!(e, want, "{wrong}");
    }
    // Emptied and typed into.
    set("").await.unwrap();
    ax.perform(minute, ElementOp::InsertText("45".into()))
        .await
        .unwrap();
    let m = p(40);
    assert_eq!(
        desk.lock().unwrap().log,
        [
            format!("CurrentValue {m} 30"),
            format!("CurrentValue {m} 7"),
            format!("SetTextContents {m} "),
            format!("InsertText {m} 0 45"),
            format!("CurrentValue {m} 45"),
        ]
    );
}

#[tokio::test]
async fn the_focused_field_takes_text_before_any_snapshot() {
    // As when an app was just opened, and typing starts.
    let desk = desktop();
    desk.lock()
        .unwrap()
        .node(APP, &p(4))
        .states
        .push(state::FOCUSED);
    let (ax, _server) = backend(&desk, None);
    let field = ax.focused().await.unwrap().expect("a focused element");
    assert_eq!(field.label, "Email");
    ax.perform(field.handle, ElementOp::InsertText("XY".into()))
        .await
        .unwrap();
    assert_eq!(
        desk.lock().unwrap().log,
        [format!("InsertText {} 2 XY", p(4))]
    );
}

#[tokio::test]
async fn the_default_button_of_the_active_window_is_told() {
    let desk = desktop();
    let (ax, _server) = backend(&desk, None);
    let default = async || {
        let b = ax.default_button(None, None).await.unwrap();
        b.map(|b| b.label)
    };
    assert_eq!(default().await, None);
    desk.lock()
        .unwrap()
        .node(APP, &p(7))
        .states
        .push(state::IS_DEFAULT);
    assert_eq!(default().await.as_deref(), Some("Sign in"));
}

#[tokio::test]
async fn hit_testing_descends_to_the_deepest_object_in_the_active_window() {
    let desk = desktop();
    let (ax, _server) = backend(&desk, None);
    let hit = ax
        .hit_test(Point { x: 200.0, y: 270.0 })
        .await
        .unwrap()
        .expect("something under the point");
    assert_eq!(hit.label, "Sign in");
    assert_eq!(hit.role, Role::Button);
    // A hit-tested element can be acted on by its handle.
    ax.perform(hit.handle, ElementOp::Press).await.unwrap();
    let outside = ax.hit_test(Point { x: 50.0, y: 50.0 }).await.unwrap();
    assert!(outside.is_none());
    let front = ax.frontmost().await.unwrap();
    assert_eq!(front.name, "Login Demo");
    assert_eq!(front.window_title.as_deref(), Some("Sign in — Demo"));
}

#[tokio::test]
async fn a_scoped_backend_acts_only_in_its_app() {
    let desk = desktop();
    let (ax, _server) = backend(&desk, Some(std::process::id() as i32));
    let other = ax
        .snapshot(&ObserveScope {
            pid: Some(OTHER_PID as i32),
            ..Default::default()
        })
        .await
        .unwrap()
        .remove(0);
    assert_eq!(other.app.name, "Terminal");
    let field = find(&other, "Password:").handle;
    match ax.perform(field, ElementOp::Focus).await {
        Err(PlatformError::PermissionDenied(m)) => assert!(m.contains("scoped"), "{m}"),
        r => panic!("{r:?}"),
    }
    assert!(desk.lock().unwrap().log.is_empty());
    // Its own app is fine.
    let mine = ax.snapshot(&visible()).await.unwrap().remove(0);
    ax.perform(find(&mine, "Sign in").handle, ElementOp::Press)
        .await
        .unwrap();
    // An app that is not on the bus is not found.
    let none = ax
        .snapshot(&ObserveScope {
            pid: Some(1),
            ..visible()
        })
        .await;
    assert!(matches!(none, Err(PlatformError::NotFound(_))), "{none:?}");
}

#[tokio::test]
async fn password_fields_are_masked_where_they_are_and_wayland_takes_no_screenshot() {
    let desk = desktop();
    let (ax, _server) = backend(&desk, None);
    let screen = Rect::new(0.0, 0.0, 1920.0, 1080.0);
    let mut rects = ax.secure_fields(screen, true).await.unwrap();
    rects.sort_by(|a, b| a.x.total_cmp(&b.x));
    assert_eq!(
        rects,
        [
            Rect::new(180.0, 180.0, 200.0, 24.0),
            Rect::new(620.0, 150.0, 200.0, 24.0)
        ]
    );
    // A region away from them needs no mask.
    let corner = Rect::new(0.0, 900.0, 100.0, 100.0);
    assert!(ax.secure_fields(corner, true).await.unwrap().is_empty());
    // Where positions are window-relative, a showing password field
    // stops the screenshot.
    match ax.secure_fields(screen, false).await {
        Err(PlatformError::PermissionDenied(m)) => assert!(m.contains("Wayland"), "{m}"),
        r => panic!("{r:?}"),
    }
    // A password field whose app gives no position does too.
    desk.lock().unwrap().node(OTHER, &p(2)).extents = (0, 0, 0, 0);
    assert!(matches!(
        ax.secure_fields(screen, true).await,
        Err(PlatformError::PermissionDenied(_))
    ));
}

const SCREEN: Rect = Rect::new(0.0, 0.0, 1920.0, 1080.0);
/// The sign-in window, and the terminal's sudo password field.
const SIGN_IN: Rect = Rect::new(100.0, 100.0, 400.0, 400.0);
const SUDO: Rect = Rect::new(620.0, 150.0, 200.0, 24.0);

async fn masked(ax: &LinuxAccessibility) -> Vec<Rect> {
    let mut rects = ax.secure_fields(SCREEN, true).await.unwrap();
    rects.sort_by(|a, b| a.x.total_cmp(&b.x));
    rects
}

/// A password field under an object that does not answer cannot be
/// found: its app's windows are masked whole on X11; on Wayland, or where
/// the windows themselves cannot be placed, no screenshot is taken.
#[tokio::test]
async fn an_app_that_cannot_be_read_in_full_is_masked_whole_or_refused() {
    let refused = |r: PlatformResult<Vec<Rect>>, why: &str| match r {
        Err(PlatformError::PermissionDenied(m)) => assert!(m.contains(APP), "{why}: {m}"),
        r => panic!("{why}: {r:?}"),
    };
    // The panel holding the password field, or only its list of children.
    for half in [false, true] {
        let desk = desktop();
        {
            let mut d = desk.lock().unwrap();
            let panel = d.node(APP, &p(2));
            if half {
                panel.broken_children = true;
            } else {
                panel.broken = true;
            }
        }
        let (ax, _server) = backend(&desk, None);
        assert_eq!(masked(&ax).await, [SIGN_IN, SUDO], "children only: {half}");
        // Away from the window, nothing needs masking.
        let corner = Rect::new(0.0, 900.0, 100.0, 100.0);
        assert!(ax.secure_fields(corner, true).await.unwrap().is_empty());
        refused(ax.secure_fields(SCREEN, false).await, "on Wayland");
    }
    // A window that does not answer cannot be placed; nor can the windows
    // of an app that does not answer at all.
    for (path, what) in [(p(1), "a window"), (ROOT_PATH.to_string(), "an app")] {
        let desk = desktop();
        desk.lock().unwrap().node(APP, &path).broken = true;
        let (ax, _server) = backend(&desk, None);
        refused(ax.secure_fields(SCREEN, true).await, what);
    }
}

/// An app larger than the walk may go through, by count or by depth, is
/// masked whole.
#[tokio::test]
async fn an_app_beyond_the_walks_reach_is_masked_whole() {
    for (max_elements, max_depth) in [(4, 64), (5000, 2)] {
        let desk = desktop();
        let (mut ax, _server) = backend(&desk, None);
        let inner = Arc::get_mut(&mut ax.inner).unwrap();
        (inner.max_elements, inner.max_depth) = (max_elements, max_depth);
        assert_eq!(
            masked(&ax).await,
            [SIGN_IN, SUDO],
            "{max_elements} objects, {max_depth} levels"
        );
    }
}

/// A tree that leads back into itself is walked once: it neither runs
/// into the limits nor lists an object twice.
#[tokio::test]
async fn a_tree_that_leads_back_into_itself_is_walked_once() {
    let desk = desktop();
    desk.lock()
        .unwrap()
        .node(APP, &p(2))
        .children
        .push((APP.into(), p(1)));
    let (ax, _server) = backend(&desk, None);
    assert_eq!(
        masked(&ax).await,
        [Rect::new(180.0, 180.0, 200.0, 24.0), SUDO]
    );
    let s = ax.snapshot(&visible()).await.unwrap().remove(0);
    let n = s.elements.iter().filter(|e| e.label == "Sign in").count();
    assert_eq!(n, 1, "{:#?}", s.elements);
}

/// On Wayland a screenshot is refused while a password manager shows: one
/// that does not say whether it does counts as showing, and one that
/// cannot even be named refuses the screenshot.
#[tokio::test]
async fn an_app_that_does_not_say_whether_it_shows_counts_as_showing() {
    const VAULT: &str = ":1.11";
    for part in ["window", "window list", "app"] {
        let desk = desktop();
        {
            let mut d = desk.lock().unwrap();
            d.app(VAULT, 4_000_011, "KeePassXC");
            d.add(
                VAULT,
                &p(1),
                ROOT_PATH,
                Node::new(role::FRAME, "Vault").at(0, 0, 500, 400),
            );
            match part {
                "window" => d.node(VAULT, &p(1)).broken = true,
                "window list" => d.node(VAULT, ROOT_PATH).broken_children = true,
                _ => d.node(VAULT, ROOT_PATH).broken = true,
            }
        }
        let (ax, _server) = backend(&desk, None);
        let showing = ax.showing_apps().await;
        if part == "app" {
            match showing {
                Err(PlatformError::PermissionDenied(m)) => assert!(m.contains(VAULT), "{m}"),
                r => panic!("{r:?}"),
            }
            continue;
        }
        let showing = showing.unwrap();
        assert!(
            showing.iter().any(|a| a == "KeePassXC"),
            "{part}: {showing:?}"
        );
        // The apps that answer are as they are: the iconified window's
        // app shows its other one, and both are listed.
        assert!(showing.iter().any(|a| a == "Login Demo"), "{showing:?}");
        assert!(showing.iter().any(|a| a == "Terminal"), "{showing:?}");
    }
    // Hidden, it is not listed.
    let desk = desktop();
    {
        let mut d = desk.lock().unwrap();
        d.app(VAULT, 4_000_011, "KeePassXC");
        d.add(
            VAULT,
            &p(1),
            ROOT_PATH,
            Node::new(role::FRAME, "Vault").without(state::SHOWING),
        );
    }
    let (ax, _server) = backend(&desk, None);
    let showing = ax.showing_apps().await.unwrap();
    assert!(!showing.iter().any(|a| a == "KeePassXC"), "{showing:?}");
}

#[tokio::test]
async fn an_element_that_went_away_is_gone() {
    let desk = desktop();
    let (ax, _server) = backend(&desk, None);
    let s = ax.snapshot(&visible()).await.unwrap().remove(0);
    let button = find(&s, "Sign in").handle;
    desk.lock().unwrap().nodes.remove(&(APP.to_string(), p(7)));
    assert_eq!(ax.read_live(button).await, Err(PlatformError::ElementGone));
    assert_eq!(
        ax.perform(button, ElementOp::Press).await,
        Err(PlatformError::ElementGone)
    );
    // A defunct object is gone too.
    desk.lock()
        .unwrap()
        .node(APP, &p(6))
        .states
        .push(state::DEFUNCT);
    let check = find(&s, "Remember me").handle;
    assert_eq!(ax.read_live(check).await, Err(PlatformError::ElementGone));
    // A handle never handed out is gone.
    assert_eq!(
        ax.read_live(deskmage_core::snapshot::NativeHandle(7)).await,
        Err(PlatformError::ElementGone)
    );
}

fn router() -> Arc<EventRouter> {
    EventRouter::new(
        Arc::new(Mutex::new(SnapshotRegistry::new())),
        FramePipeline::default(),
    )
}

#[tokio::test]
async fn focus_events_move_the_focus_and_watched_apps_changes_are_routed() {
    let desk = desktop();
    let (ax, _server) = backend(&desk, None);
    // Snapshotting the app watches it.
    ax.snapshot(&visible()).await.unwrap();
    let router = router();
    let mut events = router.bus().subscribe();
    let signal = |bus: &str, path: String, member: &str, detail: &str, d1: i32| Signal {
        obj: ObjRef::new(bus, path),
        iface: "org.a11y.atspi.Event.Object".into(),
        member: member.into(),
        detail: detail.into(),
        detail1: d1,
    };
    let send = |s: Signal| {
        let (inner, router) = (ax.inner.clone(), router.clone());
        ax.bus.run(async move {
            let conn = inner.conn().await?;
            Ok(inner.on_signal(&conn, &s, Some(&router), None).await)
        })
    };
    // Focus moved to the email field (its app tells, the field does not
    // say FOCUSED yet in the fake: the event is what moves it).
    desk.lock()
        .unwrap()
        .node(APP, &p(4))
        .states
        .push(state::FOCUSED);
    let routed = send(signal(APP, p(4), "StateChanged", "focused", 1))
        .await
        .unwrap();
    assert_eq!(routed, Some(AxNotification::FocusedElementChanged));
    let ev = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(format!("{:?}", ev.kind).contains("FocusedElementChanged"));
    assert_eq!(
        *lock(&ax.inner.focus),
        Some(ObjRef::new(APP, p(4))),
        "the tracker follows the event"
    );
    let focused = ax.focused().await.unwrap().unwrap();
    assert_eq!(focused.label, "Email");
    // The other app is not watched: its changes are not passed on, but its
    // focus still moves the tracker.
    let routed = send(signal(OTHER, p(2), "StateChanged", "focused", 1))
        .await
        .unwrap();
    assert_eq!(routed, None);
    assert_eq!(*lock(&ax.inner.focus), Some(ObjRef::new(OTHER, p(2))));
    // Losing focus moves nothing.
    let routed = send(signal(APP, p(4), "StateChanged", "focused", 0))
        .await
        .unwrap();
    assert_eq!(routed, None);
}

#[tokio::test]
async fn an_app_in_front_is_followed_before_any_snapshot() {
    let desk = desktop();
    let (ax, _server) = backend(&desk, None);
    let router = router();
    let send = |bus: &str, iface: &str, member: &str| {
        let s = Signal {
            obj: ObjRef::new(bus, p(4)),
            iface: format!("org.a11y.atspi.Event.{iface}"),
            member: member.into(),
            detail: "insert".into(),
            detail1: 1,
        };
        let (inner, router) = (ax.inner.clone(), router.clone());
        ax.bus.run(async move {
            let conn = inner.conn().await?;
            Ok(inner.on_signal(&conn, &s, Some(&router), None).await)
        })
    };
    let typed = ("Object", "TextChanged");
    assert_eq!(send(APP, typed.0, typed.1).await.unwrap(), None);
    ax.frontmost().await.unwrap();
    assert!(send(APP, typed.0, typed.1).await.unwrap().is_some());
    // Another one comes to the front, which is told too.
    assert_eq!(send(OTHER, typed.0, typed.1).await.unwrap(), None);
    assert_eq!(
        send(OTHER, "Window", "Activate").await.unwrap(),
        Some(AxNotification::FocusedWindowChanged)
    );
    assert!(send(OTHER, typed.0, typed.1).await.unwrap().is_some());
}

#[tokio::test]
async fn attaching_registers_for_every_event_class() {
    let desk = desktop();
    let (ax, _server) = backend(&desk, None);
    let mut registrations = desk.lock().unwrap().registrations.subscribe();
    ax.attach(router());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let got = desk.lock().unwrap().registered.clone();
        if got.len() >= events::REGISTERED.len() {
            assert_eq!(got, events::REGISTERED);
            break;
        }
        let more = tokio::time::timeout_at(deadline, registrations.changed()).await;
        assert!(more.is_ok_and(|r| r.is_ok()), "registered only {got:?}");
    }
}

#[test]
fn the_press_action_is_the_toolkits_click() {
    assert_eq!(press_action(&["SetFocus", "Press"]), Some(1));
    assert_eq!(press_action(&["toggle"]), Some(0));
    assert_eq!(press_action(&["jump", "click"]), Some(1));
    assert_eq!(press_action(&["custom"]), Some(0));
    assert_eq!(press_action(&[]), None);
}

#[test]
fn what_a_widget_does_to_itself_is_no_press() {
    // A file and a label in GTK 4.
    assert_eq!(press_action(&["listitem.scroll-to"]), None);
    assert_eq!(
        press_action(&["clipboard.copy", "selection.delete", "menu.popup"]),
        None
    );
    // A list in Qt.
    assert_eq!(press_action(&["SetFocus", "ShowMenu", "ScrollDown"]), None);
    assert_eq!(press_action(&["SetFocus", "Custom"]), Some(1));
}

#[test]
fn opening_and_menus_use_only_actions_that_say_so() {
    assert_eq!(open_action(&["click", "Activate"]), Some(1));
    assert_eq!(open_action(&["click", "custom"]), None);
    assert_eq!(menu_action(&["click", "ShowMenu"]), Some(1));
    assert_eq!(menu_action(&["click"]), None);
}

#[test]
fn identities_differ_by_app_and_by_path() {
    let a = ObjRef::new(":1.7", "/org/a11y/atspi/accessible/1");
    assert_eq!(a.identity(), a.clone().identity());
    assert_ne!(a.identity(), ObjRef::new(":1.8", &a.path).identity());
    assert_ne!(a.identity(), ObjRef::new(":1.7", ROOT_PATH).identity());
    // The boundary between name and path matters.
    assert_ne!(
        ObjRef::new("ab", "/c").identity(),
        ObjRef::new("a", "b/c").identity()
    );
    assert!(ObjRef::new(":1.7", NULL_PATH).is_null());
    assert!(ObjRef::new("", "/x").is_null());
}

#[test]
fn numbers_read_as_people_write_them() {
    assert_eq!(number(3.0), "3");
    assert_eq!(number(0.5), "0.5");
    assert_eq!(number(-2.0), "-2");
}

/// The display server's side of a desktop: its windows, and what is done
/// to them.
#[derive(Default)]
struct Screen {
    windows: Mutex<Vec<Window>>,
    raised: Mutex<Vec<u32>>,
    /// What bringing a window to the front does to its app.
    on_raise: Option<Box<dyn Fn(u32) + Send + Sync>>,
    watchers: Mutex<Vec<Changed>>,
}

type Changed = Box<dyn Fn() + Send>;

impl Screen {
    fn with(windows: Vec<Window>) -> Screen {
        Screen {
            windows: Mutex::new(windows),
            ..Screen::default()
        }
    }

    /// Another window is in front now (or none).
    fn front(&self, id: Option<u32>) {
        for w in self.windows.lock().unwrap().iter_mut() {
            w.active = Some(w.id) == id;
        }
        self.changed();
    }

    fn changed(&self) {
        for w in self.watchers.lock().unwrap().iter() {
            w();
        }
    }
}

impl Windows for Screen {
    fn list(&self) -> PlatformResult<Vec<Window>> {
        Ok(self.windows.lock().unwrap().clone())
    }

    fn activate(&self, id: u32) -> PlatformResult<()> {
        self.raised.lock().unwrap().push(id);
        if let Some(f) = &self.on_raise {
            f(id);
        }
        self.front(Some(id));
        Ok(())
    }

    fn watch(&self, changed: Changed) -> PlatformResult<StreamHandle> {
        self.watchers.lock().unwrap().push(changed);
        Ok(StreamHandle::new(|| {}))
    }
}

const CALCULATOR: &str = ":1.20";
const CALCULATOR_PID: u32 = 4_000_020;

/// A calculator made with GTK 4, its menu open: positions are within its
/// window, which is at (800, 64), and the menu is a window of its own at
/// (1160, 80), wherever its app says it is.
fn calculator() -> (Desktop, Vec<Window>) {
    let mut d = Desktop::new();
    d.app(CALCULATOR, CALCULATOR_PID, "gnome-calculator");
    d.gtk4.push(CALCULATOR.into());
    let mut add = |n: u32, parent: u32, node: Node| {
        let parent = if parent == 0 {
            ROOT_PATH.into()
        } else {
            p(parent)
        };
        d.add(CALCULATOR, &p(n), &parent, node);
    };
    let frame = Node::new(role::FRAME, "Calculator").at(0, 0, 360, 500);
    add(1, 0, frame.state(state::ACTIVE));
    add(2, 1, Node::new(role::PANEL, "").at(0, 0, 360, 500));
    let seven = Node::new(role::BUTTON, "7").at(10, 300, 80, 40);
    add(3, 2, seven.actions(&["click"]));
    add(
        4,
        2,
        Node::new(role::BUTTON, "Main Menu")
            .at(206, 6, 34, 34)
            .actions(&[]),
    );
    let toggle = Node::new(role::TOGGLE_BUTTON, "Main Menu").at(211, 11, 34, 34);
    add(5, 4, toggle.actions(&["click"]).state(state::FOCUSABLE));
    add(6, 5, Node::new(role::PANEL, "").at(214, 14, 16, 16));
    let mut menu = Node::new(role::MENU, "Main Menu").at(206, 6, 274, 418);
    menu.layer = layout::LAYER_POPUP;
    add(7, 4, menu);
    // Named by the text of a label that has no name.
    let mut item = Node::new(role::MENU_ITEM, "").at(216, 26, 254, 32);
    item.labelled_by = Some((CALCULATOR.into(), p(9)));
    add(8, 7, item.actions(&["click"]));
    add(
        9,
        8,
        Node::new(0, "").at(226, 30, 90, 20).text("New Window"),
    );
    let pin = Node::new(role::PASSWORD_TEXT, "PIN").at(20, 100, 200, 30);
    add(10, 2, pin.text("1234"));
    // A layer over it all, that shows and takes nothing.
    add(11, 2, Node::new(role::PANEL, "").at(0, 0, 360, 500));
    let field = |name, y| Node::new(role::TEXT, name).at(20, y, 200, 30);
    let mut code = field("Code", 140).text("0000");
    code.draws = Some('\u{2022}');
    add(12, 2, code);
    add(13, 2, field("Neues Passwort", 180).text(""));
    add(14, 2, field("Name", 220).text("Ada"));
    let window = |id, popup, frame| Window {
        id,
        popup,
        frame,
        pid: Some(CALCULATOR_PID),
        shown: true,
        ..Window::default()
    };
    let mut main = window(1, false, Rect::new(800.0, 64.0, 360.0, 500.0));
    main.title = "Calculator".into();
    main.active = true;
    let menu = window(2, true, Rect::new(1160.0, 80.0, 274.0, 418.0));
    (d, vec![main, menu])
}

#[tokio::test]
async fn a_gtk4_apps_controls_are_where_its_window_is() {
    let (desk, windows) = calculator();
    let screen = Arc::new(Screen::with(windows));
    let (ax, _server) = backend_on(&desk.shared(), None, Some(screen.clone()));
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let seven = find(s, "7");
    let at = Rect::new(810.0, 364.0, 80.0, 40.0);
    assert_eq!(seven.frame, at);
    assert_eq!(ax.read_live(seven.handle).await.unwrap().frame, at);
    // In the menu, which is a window of its own.
    let item = find(s, "New Window");
    let at = Rect::new(1170.0, 100.0, 254.0, 32.0);
    assert_eq!(item.frame, at);
    assert_eq!(ax.read_live(item.handle).await.unwrap().frame, at);

    // A point is looked up on the screen: in the open menu, then in the
    // window, past the empty layer on top of it.
    let hit = async |x, y| {
        let hit = ax.hit_test(Point::new(x, y)).await.unwrap();
        hit.map(|l| (l.role, l.label))
    };
    let named = |r, l: &str| Some((r, l.to_string()));
    assert_eq!(
        hit(1200.0, 110.0).await,
        named(Role::MenuItem, "New Window")
    );
    assert_eq!(hit(850.0, 380.0).await, named(Role::Button, "7"));
    assert_eq!(hit(700.0, 380.0).await, None);
    // What a hit found has a place too.
    let el = ax
        .hit_test(Point::new(850.0, 380.0))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(el.frame, Rect::new(810.0, 364.0, 80.0, 40.0));

    // A window that is not found on the screen has nothing in a place.
    screen.windows.lock().unwrap().clear();
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    assert_eq!(find(s, "7").frame, Rect::default());
    let live = ax.read_live(find(s, "7").handle).await.unwrap();
    assert_eq!(live.frame, Rect::default());
}

/// What GTK 4 says of a calendar's views, a file and a button that is down.
#[tokio::test]
async fn what_is_selected_or_down_is_told_and_what_a_file_offers() {
    let (mut d, windows) = calculator();
    let mut add = |n: u32, node: Node| {
        let y = 60 + 40 * (n - 40) as i32;
        d.add(CALCULATOR, &p(n), &p(2), node.at(0, y, 360, 30));
    };
    add(40, Node::new(role::PAGE_TAB, "Week").actions(&["click"]));
    let month = Node::new(role::PAGE_TAB, "Month").actions(&["click"]);
    add(41, month.state(state::PRESSED).state(state::SELECTED));
    let file = Node::new(role::TABLE_CELL, "Trip.txt").actions(&["listitem.scroll-to"]);
    add(42, file.state(state::SELECTED));
    let bold = Node::new(role::TOGGLE_BUTTON, "Bold").actions(&["click"]);
    add(43, bold.state(state::PRESSED));
    let screen = Arc::new(Screen::with(windows));
    let (ax, _server) = backend_on(&d.shared(), None, Some(screen));
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let told = |label| {
        let e = find(s, label);
        (e.selected, e.value.as_deref())
    };
    assert_eq!(told("Week"), (false, None));
    assert_eq!(told("Month"), (true, None));
    assert_eq!(told("Trip.txt"), (true, None));
    assert_eq!(told("Bold"), (false, Some("1")));

    // The file is clicked: pressing it does nothing, and it says so.
    let file = find(s, "Trip.txt").handle;
    for op in [ElementOp::Press, ElementOp::Open, ElementOp::ShowMenu] {
        assert!(!ax.offers(file, &op).await.unwrap(), "{op:?}");
        let err = ax.perform(file, op).await.unwrap_err();
        assert!(matches!(err, PlatformError::Unsupported(_)), "{err:?}");
    }
    let week = find(s, "Week").handle;
    assert!(ax.offers(week, &ElementOp::Press).await.unwrap());
    assert!(!ax.offers(week, &ElementOp::Open).await.unwrap());
    ax.perform(week, ElementOp::Press).await.unwrap();
}

/// GTK 3 answers nothing while a dialog is open that a press through
/// accessibility opened. A click opens it without that.
#[tokio::test]
async fn what_opens_a_dialog_in_gtk_3_is_left_to_the_pointer() {
    let desk = desktop();
    let open = |name| Node::new(role::MENU_ITEM, name).at(100, 100, 80, 20);
    {
        let mut d = desk.lock().unwrap();
        d.add(APP, &p(20), &p(1), open("Open…").actions(&["click"]));
        d.add(APP, &p(21), &p(1), open("Save As...").actions(&["click"]));
        d.app(CALCULATOR, 4_000_002, "Calculator");
        d.gtk4.push(CALCULATOR.into());
        let window = Node::new(role::FRAME, "Calculator").at(0, 0, 360, 400);
        d.add(CALCULATOR, &p(1), ROOT_PATH, window);
        d.add(CALCULATOR, &p(2), &p(1), open("Open…").actions(&["click"]));
    }
    let (ax, _server) = backend(&desk, None);
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    for name in ["Open…", "Save As..."] {
        let item = find(s, name).handle;
        assert!(!ax.offers(item, &ElementOp::Press).await.unwrap());
        let err = ax.perform(item, ElementOp::Press).await.unwrap_err();
        assert!(matches!(&err, PlatformError::Unsupported(m) if m.contains("clicked in auto")));
    }
    let sign_in = find(s, "Sign in").handle;
    assert!(ax.offers(sign_in, &ElementOp::Press).await.unwrap());
    // GTK 4 opens it and goes on.
    let of_four = ObserveScope {
        pid: Some(4_000_002),
        ..Default::default()
    };
    let s = &ax.snapshot(&of_four).await.unwrap()[0];
    let item = find(s, "Open…").handle;
    assert!(ax.offers(item, &ElementOp::Press).await.unwrap());
    ax.perform(item, ElementOp::Press).await.unwrap();
    let log = desk.lock().unwrap().log.clone();
    assert_eq!(log, [format!("DoAction {} click", p(2))]);
}

#[tokio::test]
async fn an_app_that_does_not_answer_is_named() {
    let desk = desktop();
    let (ax, _server) = backend(&desk, None);
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let sign_in = find(s, "Sign in").handle;
    desk.lock().unwrap().node(APP, &p(7)).broken = true;
    let hangs = PlatformError::Timeout("Login Demo does not answer".into());
    assert_eq!(ax.read_live(sign_in).await.unwrap_err(), hangs);
    let press = ax.offers(sign_in, &ElementOp::Press).await;
    assert_eq!(press.unwrap_err(), hangs);
    let press = ax.perform(sign_in, ElementOp::Press).await;
    assert_eq!(press.unwrap_err(), hangs);
}

/// The hidden columns of a GTK 3 table say that they are showing.
#[tokio::test]
async fn cells_without_a_size_are_not_on_the_screen() {
    let desk = desktop();
    {
        let mut d = desk.lock().unwrap();
        let cell = |name| Node::new(role::TABLE_CELL, name);
        d.add(APP, &p(20), &p(1), cell("notes.txt").at(100, 400, 200, 20));
        d.add(APP, &p(21), &p(1), cell("/home/ada/notes.txt"));
        d.add(APP, &p(22), &p(1), cell("0").at(300, 400, 0, 20));
    }
    let (ax, _server) = backend(&desk, None);
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let cells = |s: &RawSnapshot| {
        let of = s.elements.iter().filter(|e| e.role == Role::Cell);
        of.map(|e| e.label.clone()).collect::<Vec<_>>()
    };
    assert_eq!(cells(s), ["notes.txt"]);
    let all = &ax.snapshot(&ObserveScope::default()).await.unwrap()[0];
    assert_eq!(cells(all).len(), 3);
}

/// A form of three rows, each a caption and its field.
#[tokio::test]
async fn a_tree_is_told_as_a_person_reads_it() {
    let (mut d, windows) = calculator();
    let mut add = |n: u32, parent: u32, node: Node| {
        d.add(CALCULATOR, &p(n), &p(parent), node);
    };
    for (i, name) in (0..).zip(["Title", "Place", "Time"]) {
        let (row, y) = (40 + 10 * i, 60 + 40 * i as i32);
        let at = |n: Node, x, w| n.at(x, y, w, 30);
        add(row, 2, at(Node::new(role::PANEL, ""), 0, 360));
        let caption = Node::new(role::LABEL, name);
        add(row + 1, row, at(caption, 0, 100));
        let field = Node::new(role::ENTRY, "").text("");
        add(row + 2, row, at(field, 100, 260));
    }
    let screen = Arc::new(Screen::with(windows));
    let (ax, _server) = backend_on(&d.shared(), None, Some(screen));
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let form = s
        .elements
        .iter()
        .skip_while(|e| e.label != "Title")
        .filter(|e| e.role != Role::Group)
        .map(|e| (e.role.as_str(), e.label.as_str()));
    assert_eq!(
        form.take(6).collect::<Vec<_>>(),
        [
            ("static_text", "Title"),
            ("text_field", ""),
            ("static_text", "Place"),
            ("text_field", ""),
            ("static_text", "Time"),
            ("text_field", ""),
        ]
    );
    // Whatever the order, parents come first, and are the right ones.
    for (i, e) in s.elements.iter().enumerate() {
        assert!(e.parent.is_none_or(|p| (p as usize) < i), "{e:?}");
    }
    let item = find(s, "New Window");
    assert_eq!(
        s.elements[item.parent.unwrap() as usize].role,
        Role::Other("menu".into())
    );
}

/// GTK 4 gives the rows of a list first and the headings between them last.
/// A grid, whose items stand side by side, is told as its app gives it.
#[tokio::test]
async fn a_lists_headings_are_told_above_their_rows() {
    let (mut d, windows) = calculator();
    let mut list = |n: u32, kind: u32, items: [(u32, &str, i32, i32, i32); 4]| {
        let y = 60 + 10 * (n as i32 - 40);
        d.add(
            CALCULATOR,
            &p(n),
            &p(2),
            Node::new(kind, "").at(0, y, 360, 200),
        );
        for (k, (role, name, x, y, high)) in (1..).zip(items) {
            let item = Node::new(role, name).at(x, y, 90, high);
            d.add(CALCULATOR, &p(n + k), &p(n), item);
        }
    };
    // The places are GNOME Calendar's: a row begins a little above the end of
    // its heading.
    let agenda = [
        (role::LIST_ITEM, "No events", 0, 129, 21),
        (role::LIST_ITEM, "Team meeting", 0, 177, 30),
        (role::LABEL, "Today", 0, 106, 27),
        (role::LABEL, "Tomorrow", 0, 154, 27),
    ];
    list(40, role::LIST, agenda);
    let icons = [
        (role::LIST_ITEM, "Trips", 100, 300, 30),
        (role::LIST_ITEM, "Music", 0, 300, 30),
        (role::LIST_ITEM, "Work", 100, 270, 30),
        (role::LIST_ITEM, "Home", 0, 270, 30),
    ];
    list(50, role::LIST_BOX, icons);
    let screen = Arc::new(Screen::with(windows));
    let (ax, _server) = backend_on(&d.shared(), None, Some(screen));
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let told = |names: [&str; 4]| -> Vec<String> {
        let labels = s.elements.iter().map(|e| e.label.clone());
        labels.filter(|l| names.contains(&l.as_str())).collect()
    };
    assert_eq!(
        told(agenda.map(|i| i.1)),
        ["Today", "No events", "Tomorrow", "Team meeting"]
    );
    assert_eq!(told(icons.map(|i| i.1)), ["Trips", "Music", "Work", "Home"]);
}

#[tokio::test]
async fn the_open_apps_are_those_with_a_window() {
    let (desk, mut windows) = calculator();
    let window = |id, class: &str| Window {
        id,
        class: vec![class.to_lowercase(), class.into()],
        shown: true,
        ..Window::default()
    };
    windows[0].class = vec!["gnome-calculator".into(), "Calculator".into()];
    windows.extend([
        Window {
            fixture: true,
            ..window(5, "Panel")
        },
        window(6, "Notes"),
        window(7, "Mail"),
        window(8, "Notes"),
    ]);
    let screen = Arc::new(Screen::with(windows));
    let (ax, _server) = backend_on(&desk.shared(), None, Some(screen));
    assert_eq!(ax.apps().await.unwrap(), ["Notes", "Mail", "Calculator"]);
    // On Wayland, those that show a window on the accessibility bus.
    let (ax, _server) = backend(&desktop(), None);
    assert_eq!(ax.apps().await.unwrap(), ["Login Demo", "Terminal"]);
}

/// GTK says of a calendar's next year that it is on the screen. It is
/// scrolled out of the window, and reading it all takes a second.
#[tokio::test]
async fn what_is_scrolled_out_of_view_is_left_out() {
    let (mut d, mut windows) = calculator();
    let mut add = |n: u32, parent: u32, node: Node| {
        d.add(CALCULATOR, &p(n), &p(parent), node);
    };
    let row = |name, y| Node::new(role::LIST_ITEM, name).at(0, y, 360, 30);
    add(20, 2, Node::new(role::SCROLL_PANE, "").at(0, 240, 360, 60));
    add(21, 20, Node::new(role::PANEL, "").at(0, 40, 360, 2000));
    add(22, 21, row("Just now", 215));
    add(23, 21, row("Today", 250));
    add(24, 21, row("Yesterday", 310));
    add(25, 24, row("What was done yesterday", 310));
    let focused = row("Last year", 1700).state(state::FOCUSED);
    add(26, 21, focused);
    add(27, 21, row("Not placed yet", 0).at(0, 0, 0, 0));
    let button = |name, x, y| Node::new(role::BUTTON, name).at(x, y, 80, 40);
    add(28, 2, button("Next year", 10, 1500));
    // The menu and a popover without a role of its own stick out.
    let item = |name, y| Node::new(role::MENU_ITEM, name).at(370, y, 90, 20);
    add(29, 7, item("About", 60));
    add(30, 4, Node::new(role::PANEL, "").at(206, 6, 220, 700));
    add(31, 30, button("Send feedback", 216, 640));
    windows.push(Window {
        id: 3,
        frame: Rect::new(900.0, 80.0, 220.0, 700.0),
        ..windows[1].clone()
    });
    let screen = Arc::new(Screen::with(windows));
    let (ax, _server) = backend_on(&d.shared(), None, Some(screen));

    let all = ObserveScope {
        visible_only: false,
        ..visible()
    };
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let whole = &ax.snapshot(&all).await.unwrap()[0];
    let has = |s: &RawSnapshot, name: &str| s.elements.iter().any(|e| e.label == name);
    for name in [
        "Just now",
        "Today",
        "Not placed yet",
        "About",
        "Send feedback",
        "7",
    ] {
        assert!(has(s, name), "{name}");
    }
    for name in [
        "Yesterday",
        "What was done yesterday",
        "Last year",
        "Next year",
    ] {
        assert!(!has(s, name), "{name}");
        assert!(has(whole, name), "{name}");
    }
    // The keyboard still goes there.
    let focused = ax.focused().await.unwrap().unwrap();
    assert_eq!(focused.label, "Last year");
}

/// An app is on the bus before it says that it is made with GTK 4. Taken
/// for another until then, its controls would be clicked, and its
/// passwords masked, in the wrong place, for as long as deskmage runs.
#[tokio::test]
async fn an_app_that_is_starting_is_asked_again_what_it_is() {
    let (desk, windows) = calculator();
    let shared = desk.shared();
    shared.lock().unwrap().starting.push(CALCULATOR.into());
    let screen = Arc::new(Screen::with(windows));
    let (ax, _server) = backend_on(&shared, None, Some(screen));
    let all = Rect::new(0.0, 0.0, 1920.0, 1080.0);
    ax.frontmost().await.unwrap();
    let early = ax.snapshot(&visible()).await;
    assert!(matches!(early, Err(PlatformError::Timeout(_))), "{early:?}");
    let refused = ax.secure_fields(all, true).await;
    assert!(matches!(refused, Err(PlatformError::PermissionDenied(_))));

    shared.lock().unwrap().starting.clear();
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let at = Rect::new(810.0, 364.0, 80.0, 40.0);
    assert_eq!(find(s, "7").frame, at);
    assert_eq!(ax.secure_fields(all, true).await.unwrap().len(), 3);
}

#[tokio::test]
async fn a_gtk4_menu_button_is_one_button() {
    let (desk, windows) = calculator();
    let screen = Arc::new(Screen::with(windows));
    let (ax, _server) = backend_on(&desk.shared(), None, Some(screen));
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let named: Vec<&Role> = s
        .elements
        .iter()
        .filter(|e| e.label == "Main Menu" && e.role.is_interactive())
        .map(|e| &e.role)
        .collect();
    assert_eq!(named, [&Role::Button]);
    let hit = ax
        .hit_test(Point::new(1020.0, 84.0))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hit.identity, find_button(s, "Main Menu").identity);
}

fn find_button<'a>(s: &'a RawSnapshot, label: &str) -> &'a RawElement {
    s.elements
        .iter()
        .find(|e| e.label == label && e.role == Role::Button)
        .unwrap()
}

#[tokio::test]
async fn a_password_field_in_gtk4_is_masked_where_it_is_on_the_screen() {
    let (desk, windows) = calculator();
    let screen = Arc::new(Screen::with(windows));
    let (ax, _server) = backend_on(&desk.shared(), None, Some(screen.clone()));
    let all = Rect::new(0.0, 0.0, 1920.0, 1080.0);
    let mut rects = ax.secure_fields(all, true).await.unwrap();
    rects.sort_by(|a, b| a.y.total_cmp(&b.y));
    let field = |y| Rect::new(820.0, y, 200.0, 30.0);
    assert_eq!(rects, [field(164.0), field(204.0), field(244.0)]);
    // Its window is there, but which one it is cannot be told: no picture
    // is better than one with the field in it.
    screen.windows.lock().unwrap().clear();
    let refused = ax.secure_fields(all, true).await;
    assert!(matches!(refused, Err(PlatformError::PermissionDenied(_))));
}

#[tokio::test]
async fn a_gtk4_field_that_draws_dots_is_a_password_field_and_is_not_read() {
    let (desk, windows) = calculator();
    let desk = desk.shared();
    let screen = Arc::new(Screen::with(windows));
    let (ax, _server) = backend_on(&desk, None, Some(screen));
    let snapshot = ax.snapshot(&visible()).await.unwrap();
    let find = |label: &str| {
        let mut found = snapshot[0].elements.iter().filter(|e| e.label == label);
        let e = found.next().unwrap_or_else(|| panic!("no {label}"));
        (e.role.clone(), e.secure, e.value.clone())
    };
    let hidden = (Role::SecureTextField, true, None);
    assert_eq!(find("PIN"), hidden, "by its role");
    assert_eq!(find("Code"), hidden, "by what it draws");
    assert_eq!(find("Neues Passwort"), hidden, "empty, by its label");
    let name = (Role::TextField, false, Some("Ada".to_string()));
    assert_eq!(find("Name"), name);
    let read = &desk.lock().unwrap().texts_read;
    let fields = [10, 12, 13].map(|n| (CALCULATOR.to_string(), p(n)));
    assert!(!read.iter().any(|r| fields.contains(r)), "{read:?}");
    for (drawn, count, hides) in [
        ("•••", 3, true),
        ("*", 1, true),
        ("", 5, true),
        ("", 0, false),
        ("1111", 4, false),
        ("a.b", 3, false),
    ] {
        assert_eq!(hidden_by(drawn, count), hides, "{drawn:?}");
    }
}

/// On GNOME another program draws the title bars of some apps, and says
/// that they are the active windows.
#[tokio::test]
async fn what_draws_the_title_bar_is_not_the_app_in_front() {
    const BARS: &str = ":1.3";
    let desk = desktop();
    {
        let mut d = desk.lock().unwrap();
        d.app(BARS, 4_000_003, "mutter-x11-frames");
        let bar = Node::new(role::FRAME, "Sign in — Demo").at(100, 63, 400, 337);
        d.add(BARS, &p(1), ROOT_PATH, bar.state(state::ACTIVE));
        // It answers first.
        d.node(REGISTRY, ROOT_PATH).children.rotate_right(1);
        d.node(APP, &p(4)).states.push(state::FOCUSED);
    }
    let (ax, _server) = backend(&desk, None);
    for _ in 0..20 {
        assert_eq!(ax.frontmost().await.unwrap().name, "Login Demo");
        assert_eq!(ax.focused().await.unwrap().unwrap().label, "Email");
    }
}

/// Two apps say that they are in front: the display server knows.
#[tokio::test]
async fn of_two_active_windows_the_one_that_gets_the_keys_is_in_front() {
    let desk = desktop();
    let active = Node::new(role::FRAME, "top").at(600, 100, 300, 200);
    desk.lock()
        .unwrap()
        .add(OTHER, &p(3), ROOT_PATH, active.state(state::ACTIVE));
    let window = |id, pid| Window {
        id,
        pid: Some(pid),
        shown: true,
        ..Window::default()
    };
    let own = std::process::id();
    let screen = Arc::new(Screen::with(vec![window(1, own), window(2, OTHER_PID)]));
    let (ax, _server) = backend_on(&desk, None, Some(screen.clone()));
    for _ in 0..10 {
        for (id, name) in [(1, "Login Demo"), (2, "Terminal")] {
            screen.front(Some(id));
            assert_eq!(ax.frontmost().await.unwrap().name, name);
        }
    }
    // An app in a sandbox calls itself by another pid: its own word counts.
    screen.windows.lock().unwrap()[0].pid = Some(2);
    screen.front(Some(1));
    {
        let mut d = desk.lock().unwrap();
        d.node(OTHER, &p(3)).states.retain(|s| *s != state::ACTIVE);
    }
    assert_eq!(ax.frontmost().await.unwrap().name, "Login Demo");
}

#[tokio::test]
async fn an_app_that_accessibility_does_not_know_is_still_the_one_in_front() {
    let desk = desktop();
    let screen = Arc::new(Screen::with(vec![Window {
        id: 5,
        pid: Some(4_000_050),
        title: "~: zsh".into(),
        class: vec!["kitty".into(), "Kitty Terminal".into()],
        shown: true,
        ..Window::default()
    }]));
    let (ax, _server) = backend_on(&desk, None, Some(screen.clone()));
    let snapshot = ax.snapshot(&visible()).await.unwrap();
    let email = find_field(&snapshot[0]);
    ax.perform(email, ElementOp::Focus).await.unwrap();
    assert!(ax.focused().await.unwrap().is_some());

    // It comes to the front. The field keeps its focus, in a window that no
    // longer gets the keys.
    let window = |d: &Shared, active: bool| {
        let mut d = d.lock().unwrap();
        let states = &mut d.node(APP, &p(1)).states;
        states.retain(|s| *s != state::ACTIVE);
        if active {
            states.push(state::ACTIVE);
        }
    };
    window(&desk, false);
    screen.front(Some(5));
    let front = ax.frontmost().await.unwrap();
    assert_eq!(front.name, "Kitty Terminal");
    assert_eq!(front.bundle_id.as_deref(), Some("kitty"));
    assert_eq!(front.pid, Some(4_000_050));
    assert_eq!(front.window_title.as_deref(), Some("~: zsh"));
    assert_eq!(ax.focused().await.unwrap().map(|l| l.label), None);
    match ax.snapshot(&visible()).await {
        Err(PlatformError::NotFound(why)) => assert!(why.starts_with("Kitty Terminal is not on")),
        other => panic!("{other:?}"),
    }

    // Nothing in front at all.
    screen.front(None);
    let nothing = ax.frontmost().await;
    assert!(
        matches!(nothing, Err(PlatformError::NotFound(_))),
        "{nothing:?}"
    );
    window(&desk, true);
    assert_eq!(ax.frontmost().await.unwrap().name, "Login Demo");
}

fn find_field(s: &RawSnapshot) -> NativeHandle {
    s.elements
        .iter()
        .find(|e| e.label == "Email" && e.role == Role::TextField)
        .unwrap()
        .handle
}

fn installed(id: &str, name: &str, program: &str) -> DesktopApp {
    DesktopApp {
        id: id.into(),
        name: name.into(),
        program: Some(program.into()),
        ..DesktopApp::default()
    }
}

/// Another app's window is in front on both sides of the desktop.
fn bring(desk: &Shared, bus: &str, window: &str) {
    let mut d = desk.lock().unwrap();
    for n in d.nodes.values_mut() {
        n.states.retain(|s| *s != state::ACTIVE);
    }
    d.node(bus, window).states.push(state::ACTIVE);
}

async fn open(
    ax: &LinuxAccessibility,
    app: DesktopApp,
    launch: impl FnOnce() + Send + 'static,
) -> PlatformResult<AppContext> {
    let inner = ax.inner.clone();
    let opened = async move {
        let launch = async || {
            launch();
            Ok(())
        };
        open::open(&inner, &app, launch).await
    };
    ax.bus.run(opened).await
}

#[tokio::test]
async fn an_app_that_runs_is_brought_to_the_front_and_not_started_again() {
    let desk = desktop();
    let window = |id, class: &str, shown| Window {
        id,
        class: vec![class.into()],
        shown,
        ..Window::default()
    };
    let d = desk.clone();
    let screen = Arc::new(Screen {
        windows: Mutex::new(vec![
            window(1, "login-demo", true),
            window(2, "demo-terminal", false),
            window(3, "demo-terminal", true),
        ]),
        on_raise: Some(Box::new(move |_| bring(&d, OTHER, &p(1)))),
        ..Screen::default()
    });
    let (ax, _server) = backend_on(&desk, None, Some(screen.clone()));
    let terminal = installed("org.demo.Terminal", "Demo Terminal", "demo-terminal");
    let never = || panic!("it was started again");
    let there = open(&ax, terminal.clone(), never).await.unwrap();
    assert_eq!(there.pid, Some(OTHER_PID as i32));
    assert_eq!(*screen.raised.lock().unwrap(), [3], "not the iconified one");
    // It is in front now: there is nothing to do.
    open(&ax, terminal, never).await.unwrap();
    assert_eq!(screen.raised.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn an_app_is_open_once_its_window_is_in_front_whatever_it_calls_itself() {
    let desk = desktop();
    let screen = Arc::new(Screen::default());
    let (ax, server) = backend_on(&desk, None, Some(screen.clone()));
    let writer = installed("libreoffice-writer", "LibreOffice Writer", "libreoffice");
    let (d, bus) = (desk.clone(), server.clone());
    let there = open(&ax, writer, move || {
        // It joins the bus, then its window comes to the front. Both are
        // announced, and nothing else tells.
        tokio::spawn(async move {
            const OFFICE: &str = ":1.30";
            {
                let mut d = d.lock().unwrap();
                d.app(OFFICE, 4_000_030, "soffice");
                let frame = Node::new(role::FRAME, "Untitled 1").at(0, 0, 500, 500);
                d.add(OFFICE, &p(1), ROOT_PATH, frame);
            }
            let say = async |path: String, member: &str, detail: &str| {
                let none = HashMap::<String, zbus::Variant<'_>>::new();
                let body = (detail, 1i32, 0i32, zbus::Variant::from(""), none);
                let iface = "org.a11y.atspi.Event.Object";
                let said = bus.emit_signal(None::<&str>, path, iface, member, &body);
                said.await.unwrap();
            };
            say(ROOT_PATH.into(), "ChildrenChanged", "add").await;
            bring(&d, OFFICE, &p(1));
            say(p(1), "StateChanged", "active").await;
        });
    })
    .await
    .unwrap();
    assert_eq!(there.pid, Some(4_000_030));
    assert_eq!(there.window_title.as_deref(), Some("Untitled 1"));
}

#[tokio::test]
async fn an_app_that_keeps_the_keyboard_is_named() {
    // Its window comes to the front, but the app with the open menu still
    // has the keys.
    let desk = desktop();
    let screen = Arc::new(Screen::with(vec![Window {
        id: 3,
        class: vec!["demo-terminal".into()],
        shown: true,
        ..Window::default()
    }]));
    let (ax, _server) = backend_on(&desk, None, Some(screen.clone()));
    let terminal = installed("org.demo.Terminal", "Demo Terminal", "demo-terminal");
    let opened = open(&ax, terminal, || panic!("it runs")).await;
    assert_eq!(
        opened.unwrap_err(),
        PlatformError::KeyboardHeld("Login Demo".into())
    );
}

#[tokio::test]
async fn an_app_that_never_joins_the_bus_is_open_when_its_window_is_in_front() {
    let desk = desktop();
    bring(&desk, APP, &p(1));
    desk.lock().unwrap().node(APP, &p(1)).states.clear();
    let screen = Arc::new(Screen::default());
    let (ax, _server) = backend_on(&desk, None, Some(screen.clone()));
    let s = screen.clone();
    let there = open(&ax, installed("kitty", "kitty", "kitty"), move || {
        s.windows.lock().unwrap().push(Window {
            id: 9,
            pid: Some(4_000_050),
            class: vec!["kitty".into(), "kitty".into()],
            shown: true,
            ..Window::default()
        });
        s.front(Some(9));
    })
    .await
    .unwrap();
    assert_eq!(there.pid, Some(4_000_050));
    assert_eq!(there.bundle_id.as_deref(), Some("kitty"));
}

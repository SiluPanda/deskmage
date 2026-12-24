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

use super::fake::{self, Desktop, Node, Shared};
use super::roles::{role, state};
use super::*;
use crate::dbus::BusThread;
use crate::dbus::testing::pair;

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
            .at(100, 100, 400, 300)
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
    let bus = BusThread::start("test-atspi").unwrap();
    let d = desktop.clone();
    let (client, server) = bus
        .block(async move { Ok(pair(move |b| fake::serve(b, &d)).await) })
        .unwrap();
    let mut ax = LinuxAccessibility::with_bus(bus, Some(client));
    ax.scope = scope;
    (ax, server)
}

fn visible() -> ObserveScope {
    ObserveScope {
        pid: None,
        max_depth: None,
        visible_only: true,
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
            max_depth: None,
            visible_only: false,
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
const SIGN_IN: Rect = Rect::new(100.0, 100.0, 400.0, 300.0);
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

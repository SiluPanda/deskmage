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

use super::apps::{DesktopApp, Installed};
use super::fake::{self, Desktop, Node, Shared, UNLISTED};
use super::open::{Launch, Want};
use super::roles::{role, state};
use super::showing::COLLECTION;
use super::*;
use crate::dbus::testing::pair;
use crate::dbus::{BusThread, next_message};
use crate::windows::Windows;
use crate::x11fake::{FakeX, State};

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
    // Without KWin it is GNOME's.
    let shell = desktop.lock().unwrap().wayland && windows.is_none();
    let shell = shell.then(|| Shell::raising(true));
    let bus = BusThread::start("test-atspi").unwrap();
    let d = desktop.clone();
    let (client, server) = bus
        .block(async move { Ok(pair(move |b| fake::serve(b, &d)).await) })
        .unwrap();
    let mut ax = LinuxAccessibility::with_bus(bus, Some(client), windows, shell);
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
async fn a_file_goes_by_its_name_whatever_files_says_of_it() {
    for (app, plain) in [("org.gnome.Nautilus", true), ("Contacts", false)] {
        let desk = desktop();
        for (n, (role, said, _)) in FILES.into_iter().enumerate() {
            let at = Node::new(role, said).at(180, 380 + 2 * n as i32, 200, 24);
            let mut d = desk.lock().unwrap();
            d.add(APP, &p(60 + n as u32), &p(2), at);
            d.node(APP, ROOT_PATH).name = app.into();
        }
        let (ax, _server) = backend(&desk, None);
        let s = &ax.snapshot(&visible()).await.unwrap()[0];
        for (_, said, name) in FILES {
            let shown = find(s, if plain { name } else { said });
            let live = ax.read_live(shown.handle).await.unwrap();
            assert_eq!(live.label, shown.label, "{app}");
        }
    }
}

/// What Files 50 says of files, and their names.
const FILES: [(u32, &str, &str); 7] = [
    (role::TABLE_CELL, "Documents. Folder", "Documents"),
    (role::TABLE_CELL, "notes.txt. File", "notes.txt"),
    (role::TABLE_ROW, "Plans. Folder. Starred", "Plans"),
    (role::TABLE_CELL, "a. File. Starred", "a"),
    // Files 46 says the name alone.
    (role::TABLE_CELL, "No. 5. txt", "No. 5. txt"),
    (role::TABLE_CELL, "Folder", "Folder"),
    // Not a file.
    (role::BUTTON, "New. Folder", "New. Folder"),
];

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
    // Read again before a step, each has the same name. So it has where the page
    // has pushed it out of sight, and the text in it.
    for sight in [true, false] {
        if !sight {
            let mut d = desk.lock().unwrap();
            for node in d.nodes.values_mut() {
                node.states.retain(|s| *s != state::SHOWING);
            }
        }
        for e in &s.elements {
            let live = ax.read_live(e.handle).await.unwrap();
            assert_eq!(live.label, e.label, "{sight}");
        }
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

/// In a terminal, the end is the line that Return runs.
#[tokio::test]
async fn a_very_long_text_is_read_from_both_of_its_ends() {
    let desk = desktop();
    let (ax, _server) = backend(&desk, None);
    let lines = |n: usize| {
        (0..n)
            .map(|i| format!("Zeile {i} – ä\n"))
            .collect::<String>()
    };
    for text in [lines(100), lines(5_000)] {
        desk.lock().unwrap().node(APP, &p(4)).text = text.clone();
        let s = &ax.snapshot(&visible()).await.unwrap()[0];
        let mut fields = s.elements.iter().filter(|e| e.role == Role::TextField);
        let field = fields.find(|e| e.label == "Email").unwrap();
        let read = field.value.clone().unwrap();
        assert_eq!(read, shorten_value(text.clone()));
        assert_eq!(is_shortened(&read), text.len() > 50_000);
        assert!(read.starts_with("Zeile 0 –") && read.ends_with(&text[text.len() - 100..]));
        let live = ax.read_live(field.handle).await.unwrap();
        assert_eq!(live.value, Some(read));
    }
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
            format!("SetCaretOffset {} 4", p(4)),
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

/// Chromium says of a page's fields that they can be written into, and lets
/// nothing but a keyboard do it.
#[tokio::test]
async fn a_field_for_keys_only_takes_no_text_otherwise() {
    for (chromium, number) in [(false, true), (true, false)] {
        let desk = desktop();
        let field = |role, label: &str, y| {
            let node = Node::new(role, label).at(180, y, 200, 24).text("");
            node.state(state::EDITABLE)
        };
        let of_a_date = Node::new(role::SPIN_BUTTON, "Year").at(180, 490, 200, 24);
        for (id, node) in [
            (41, field(role::ENTRY, "Search", 400)),
            (42, field(role::ENTRY, "Reply", 430).with(EDITABLE_TEXT)),
            (43, field(role::SPIN_BUTTON, "Minute", 460).with(VALUE)),
            (44, of_a_date.text("").with(VALUE)),
        ] {
            desk.lock().unwrap().add(APP, &p(id), &p(2), node);
        }
        if chromium {
            desk.lock().unwrap().chromium.push(APP.into());
        }
        let (ax, _server) = backend(&desk, None);
        let s = ax.snapshot(&visible()).await.unwrap().remove(0);
        for (label, set, inserted) in [
            ("Search", false, false),
            ("Reply", true, true),
            ("Minute", number, false),
            ("Year", true, !chromium),
        ] {
            let field = find(&s, label).handle;
            let offers = async |op| ax.offers(field, &op).await.unwrap();
            let given = (
                offers(ElementOp::SetValue("5".into())).await,
                offers(ElementOp::InsertText("5".into())).await,
            );
            assert_eq!(given, (set, inserted), "{label}, Chromium: {chromium}");
            assert!(offers(ElementOp::Focus).await, "{label}");
        }
    }
}

/// Browsers say that they have set a number, and have not.
#[tokio::test]
async fn a_number_that_does_not_arrive_is_no_success() {
    let desk = desktop();
    let speed = Node::new(role::SLIDER, "Speed").at(180, 400, 200, 24);
    let speed = Node {
        value: 20.0,
        range: (0.0, 100.0),
        ..speed
    };
    {
        let mut d = desk.lock().unwrap();
        d.add(APP, &p(41), &p(2), speed.with(VALUE));
        d.chromium.push(APP.into());
    }
    let (ax, _server) = backend(&desk, None);
    let s = ax.snapshot(&visible()).await.unwrap().remove(0);
    let speed = find(&s, "Speed").handle;
    // A share of it can be worked out.
    let range = ax.range(speed).await.unwrap().unwrap();
    assert_eq!((range.from, range.to, range.at), (0.0, 100.0, Some(20.0)));
    let button = find(&s, "Sign in").handle;
    assert_eq!(ax.range(button).await.unwrap(), None);
    let set = async |v: &str| ax.perform(speed, ElementOp::SetValue(v.into())).await;
    let lost = set("35").await;
    assert!(matches!(lost, Err(PlatformError::NotTaken(_))), "{lost:?}");
    // It has that one.
    set("20").await.unwrap();
}

/// A box for numbers in a page of Firefox is a field, and has its number from
/// the text in it. The parts of a date have a text too, which nobody can
/// change.
#[tokio::test]
async fn a_number_in_firefox_is_written() {
    let desk = desktop();
    let box_at = |label: &str, y, text: &str| {
        let node = Node::new(role::SPIN_BUTTON, label).at(180, y, 60, 24);
        node.text(text).with(EDITABLE_TEXT).with(VALUE)
    };
    let mut hours = box_at("Hours", 400, "").state(state::EDITABLE);
    hours.range = (0.0, 40.0);
    {
        let mut d = desk.lock().unwrap();
        d.add(APP, &p(41), &p(2), hours);
        d.add(APP, &p(42), &p(2), box_at("Year", 430, "yyyy"));
        d.gecko.push(APP.into());
    }
    let (ax, _server) = backend(&desk, None);
    let s = ax.snapshot(&visible()).await.unwrap().remove(0);
    let (hours, year) = (find(&s, "Hours").handle, find(&s, "Year").handle);
    assert!(ax.read_live(hours).await.unwrap().takes_a_number());
    assert!(!ax.read_live(year).await.unwrap().takes_a_number());
    let op = ElementOp::SetValue("6".into());
    assert!(ax.offers(hours, &op).await.unwrap());
    let set = async |field, v: &str| ax.perform(field, ElementOp::SetValue(v.into())).await;
    set(hours, "6").await.unwrap();
    assert_eq!(desk.lock().unwrap().node(APP, &p(41)).text, "6");
    let e = set(hours, "60").await.unwrap_err();
    let want = PlatformError::NotTaken("this box takes a number from 0 to 40".into());
    assert_eq!(e, want);
    let e = set(year, "2027").await.unwrap_err();
    assert!(matches!(e, PlatformError::Unsupported(_)), "{e:?}");
    // Emptied and typed into.
    set(hours, "").await.unwrap();
    let typed = ElementOp::InsertText("12".into());
    ax.perform(hours, typed).await.unwrap();
    let mut d = desk.lock().unwrap();
    assert_eq!(d.node(APP, &p(41)).text, "12");
    assert!(d.lost.is_empty(), "{:?}", d.lost);
    assert!(!d.log.iter().any(|l| l.starts_with("CurrentValue")));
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
    assert!(ax.read_live(minute).await.unwrap().takes_a_number());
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
            format!("SetCaretOffset {m} 2"),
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
    let log = &desk.lock().unwrap().log;
    let field = p(4);
    let inserted = format!("InsertText {field} 2 XY");
    assert_eq!(*log, [inserted, format!("SetCaretOffset {field} 4")]);
}

/// What a person would see who typed it: one text after the other, and the
/// selected part replaced.
#[tokio::test]
async fn inserted_text_goes_where_typed_text_would() {
    let desk = desktop();
    let name = Node::new(role::ENTRY, "Name")
        .at(180, 400, 200, 24)
        .text("")
        .with(EDITABLE_TEXT);
    let name = Node { caret: 0, ..name };
    desk.lock().unwrap().add(APP, &p(41), &p(2), name);
    let (ax, _server) = backend(&desk, None);
    let s = ax.snapshot(&visible()).await.unwrap().remove(0);
    let field = find(&s, "Name").handle;
    let says = |select: Option<(i32, i32)>| {
        let mut d = desk.lock().unwrap();
        let node = d.node(APP, &p(41));
        node.selected = select;
        (node.text.clone(), node.caret)
    };
    let insert = async |t: &str| {
        let done = ax.perform(field, ElementOp::InsertText(t.into())).await;
        done.unwrap();
    };
    insert("Köln ").await;
    insert("trip").await;
    assert_eq!(says(Some((0, 4))), ("Köln trip".into(), 9));
    insert("Zürich").await;
    assert_eq!(says(None), ("Zürich trip".into(), 6));
    insert(" and Bern").await;
    // A selection made backwards.
    assert_eq!(says(Some((20, 0))), ("Zürich and Bern trip".into(), 15));
    insert("Home").await;
    assert_eq!(says(None), ("Home".into(), 4));
}

/// In Firefox, words are no objects of their own: they are the text of what
/// they stand in, with a sign in it for each object there.
#[tokio::test]
async fn the_words_of_a_page_in_firefox_are_read() {
    let desk = desktop();
    let text = |role, text: &str| Node::new(role, "").at(180, 400, 200, 24).text(text);
    let long = "word ".repeat(100);
    {
        let mut d = desk.lock().unwrap();
        d.gecko.push(APP.into());
        let trip = "We took the train to \u{fffc} and drank H\u{fffc}O. \u{fffc} \u{fffc}";
        d.add(APP, &p(41), &p(2), text(role::PARAGRAPH, trip));
        let link = Node {
            name: "Lucerne".into(),
            ..text(role::LINK, "Lucerne")
        };
        d.add(APP, &p(42), &p(41), link);
        d.add(APP, &p(43), &p(41), text(role::SUBSCRIPT, "2"));
        let book = Node {
            name: "Book now".into(),
            ..text(role::BUTTON, "Book now")
        };
        d.add(APP, &p(44), &p(41), book);
        d.add(
            APP,
            &p(45),
            &p(2),
            text(role::SECTION, "\u{fffc}\n\u{fffc}"),
        );
        d.add(APP, &p(46), &p(45), text(role::SECTION, "Only a box."));
        d.add(APP, &p(47), &p(45), text(role::BLOCK_QUOTE, &long));
        let mail = Node {
            name: "Email".into(),
            ..text(role::ENTRY, "ana@example.com")
        };
        d.add(APP, &p(48), &p(2), mail.with(EDITABLE_TEXT));
        d.add(APP, &p(49), &p(2), text(role::PASSWORD_TEXT, "secret"));
    }
    let (ax, _server) = backend(&desk, None);
    let s = ax.snapshot(&visible()).await.unwrap().remove(0);
    for (n, role, label, value) in [
        (
            41,
            Role::StaticText,
            "We took the train to Lucerne and drank H2O.",
            None,
        ),
        (42, Role::Link, "Lucerne", None),
        (44, Role::Button, "Book now", None),
        (45, Role::Group, "", None),
        (46, Role::StaticText, "Only a box.", None),
        (47, Role::StaticText, long.trim(), None),
        (48, Role::TextField, "Email", Some("ana@example.com")),
        (49, Role::SecureTextField, "", None),
    ] {
        let id = ObjRef::new(APP, p(n)).identity();
        let e = s.elements.iter().find(|e| e.identity == id).unwrap();
        let live = ax.read_live(e.handle).await.unwrap();
        let read = (&live.role, live.label.as_str(), live.value.as_deref());
        assert_eq!((&e.role, e.label.as_str(), e.value.as_deref()), read);
        assert_eq!(read, (&role, label, value));
    }
}

#[test]
fn a_text_box_of_a_browsers_own_tells_what_element_it_is() {
    for (tag, own) in [("textarea", true), ("INPUT", true), ("div", false)] {
        let told = HashMap::from([(String::from("tag"), String::from(tag))]);
        assert_eq!(is_a_browsers_own(&told), own, "{tag}");
    }
    assert!(!is_a_browsers_own(&HashMap::new()));
}

/// Each paragraph in an editor is one in Firefox, too, and the editor's own
/// text has only a sign for it. What is put in there lands in one paragraph,
/// or beside them all: such a field is typed into.
#[tokio::test]
async fn an_editor_in_firefox_says_what_its_paragraphs_say_and_takes_only_keys() {
    let desk = desktop();
    let object = "\u{fffc}";
    let text = |role, text: &str| Node::new(role, "").at(180, 400, 200, 24).text(text);
    let field = |label: &str, own: &str| {
        let node = Node::new(role::ENTRY, label).at(180, 400, 200, 24);
        let node = node.text(own).with(EDITABLE_TEXT);
        node.state(state::EDITABLE)
    };
    {
        let mut d = desk.lock().unwrap();
        d.gecko.push(APP.into());
        let mut add = |n: u32, parent: u32, node: Node| d.add(APP, &p(n), &p(parent), node);
        add(40, 2, field("Mail", &object.repeat(4)));
        add(41, 40, text(role::PARAGRAPH, "Hi Dana,"));
        add(42, 40, text(role::PARAGRAPH, "\n"));
        add(
            43,
            40,
            text(role::PARAGRAPH, "please read \u{fffc} soon:\n"),
        );
        add(44, 43, text(role::LINK, "the plan"));
        add(45, 40, text(role::LIST, &object.repeat(2)));
        add(46, 45, text(role::LIST_ITEM, "eggs"));
        add(47, 45, text(role::LIST_ITEM, "milk"));
        add(50, 2, field("New note", object));
        add(51, 50, text(role::PARAGRAPH, "\n"));
        add(60, 2, field("Chat", "Hi\nall"));
        add(70, 2, field("Diary", &object.repeat(MOST_PARTS + 1)));
        for n in 0..=MOST_PARTS as u32 {
            add(100 + n, 70, text(role::PARAGRAPH, "A day."));
        }
    }
    let (ax, _server) = backend(&desk, None);
    let s = ax.snapshot(&visible()).await.unwrap().remove(0);
    for (label, value, only_keys) in [
        (
            "Mail",
            "Hi Dana,\n\nplease read the plan soon:\neggs\nmilk",
            true,
        ),
        ("New note", "", true),
        ("Chat", "Hi\nall", false),
    ] {
        let e = find(&s, label);
        assert_eq!(e.value.as_deref(), Some(value), "{label}");
        let live = ax.read_live(e.handle).await.unwrap();
        assert_eq!(live.value.as_deref(), Some(value), "{label}");
        for op in [ElementOp::InsertText, ElementOp::SetValue] {
            let op = op("Bye".into());
            assert_eq!(
                ax.offers(e.handle, &op).await.unwrap(),
                !only_keys,
                "{op:?}"
            );
            let done = ax.perform(e.handle, op).await;
            let refused = matches!(done, Err(PlatformError::Unsupported(_)));
            assert_eq!(refused, only_keys, "{label}: {done:?}");
        }
    }
    // Of a very long one not all is read, and that shows.
    let long = find(&s, "Diary").value.as_deref().unwrap();
    assert!(long.starts_with("A day.\nA day.\n") && is_shortened(long));
    let d = desk.lock().unwrap();
    let written = |l: &&String| l.contains("Bye") && !l.contains("/60 ");
    assert_eq!(d.log.iter().find(written), None);
}

/// In Chromium the words beside a link are elements of their own, too, for
/// which there is no sign. So are bold ones, for which there is one.
#[tokio::test]
async fn an_editor_in_chromium_says_what_its_paragraphs_say() {
    let desk = desktop();
    let object = "\u{fffc}";
    let text = |role, text: &str| Node::new(role, "").at(180, 400, 200, 24).text(text);
    let field = |label: &str, own: &str| {
        let node = Node::new(role::ENTRY, label).at(180, 400, 200, 24);
        node.text(own).state(state::EDITABLE)
    };
    {
        let mut d = desk.lock().unwrap();
        let mut add = |n: u32, parent: u32, node: Node| d.add(APP, &p(n), &p(parent), node);
        add(40, 2, field("Mail", &object.repeat(4)));
        add(41, 40, text(role::PARAGRAPH, "Hi Dana,"));
        add(51, 41, text(role::STATIC, "Hi Dana,"));
        add(42, 40, text(role::PARAGRAPH, "\n"));
        add(52, 42, text(role::STATIC, "\n"));
        let read = "please read \u{fffc} and \u{fffc} soon:";
        add(43, 40, text(role::PARAGRAPH, read));
        add(53, 43, text(role::STATIC, "please read "));
        add(54, 43, text(role::LINK, "the plan"));
        add(55, 54, text(role::STATIC, "the plan"));
        add(56, 43, text(role::STATIC, " and "));
        add(57, 43, text(role::STATIC, "reply"));
        add(58, 57, text(role::STATIC, "reply"));
        add(59, 43, text(role::STATIC, " soon:"));
        add(45, 40, text(role::LIST, &object.repeat(2)));
        for (n, words) in [(46, "eggs"), (47, "milk")] {
            add(n, 45, text(role::LIST_ITEM, &format!("• {words}")));
            add(n + 20, n, text(role::STATIC, "• "));
            add(n + 30, n, text(role::STATIC, words));
        }
        // Beside a line of its own the paragraphs are no lines apart.
        add(80, 2, field("Chat", "See \u{fffc}"));
        add(81, 80, text(role::STATIC, "See "));
        add(82, 80, text(role::LINK, "this"));
        add(83, 82, text(role::STATIC, "this"));
    }
    let (ax, _server) = backend(&desk, None);
    let s = ax.snapshot(&visible()).await.unwrap().remove(0);
    let mail = "Hi Dana,\n\nplease read the plan and reply soon:\n• eggs\n• milk";
    for (label, value) in [("Mail", mail), ("Chat", "See this")] {
        let e = find(&s, label);
        assert_eq!(e.value.as_deref(), Some(value), "{label}");
    }
}

/// A part of a page goes by its own words in Chromium. One that only holds other
/// things has a sign for each, and those are no name.
#[tokio::test]
async fn what_only_holds_others_has_no_name_in_chromium() {
    let desk = desktop();
    let text = |role, text: &str| Node::new(role, "").at(180, 400, 200, 24).text(text);
    {
        let mut d = desk.lock().unwrap();
        let mut add = |n: u32, own: &str| d.add(APP, &p(n), &p(2), text(role::SECTION, own));
        add(40, "\u{fffc}\u{fffc} \u{fffc}\n");
        add(41, "Pick one \u{fffc}");
    }
    let (ax, _server) = backend(&desk, None);
    let s = ax.snapshot(&visible()).await.unwrap().remove(0);
    for (n, name) in [(40, ""), (41, "Pick one \u{fffc}")] {
        let id = ObjRef::new(APP, p(n)).identity();
        let e = s.elements.iter().find(|e| e.identity == id).unwrap();
        assert_eq!(e.label, name);
        assert_eq!(ax.read_live(e.handle).await.unwrap().label, name);
    }
}

/// Of an app that has stopped answering nobody asks for one paragraph after the
/// other: each would take seconds. What is missing shows.
#[tokio::test]
async fn an_editor_that_stops_answering_is_asked_no_more() {
    let desk = desktop();
    let text = |role, text: &str| Node::new(role, "").at(180, 400, 200, 24).text(text);
    {
        let mut d = desk.lock().unwrap();
        let own = "\u{fffc}".repeat(20);
        let field = Node::new(role::ENTRY, "Mail").at(180, 400, 200, 24);
        d.add(APP, &p(40), &p(2), field.text(&own).state(state::EDITABLE));
        for n in 0..20 {
            let day = text(role::PARAGRAPH, &format!("Day {n}."));
            d.add(APP, &p(41 + n), &p(40), day);
        }
    }
    let (ax, _server) = backend(&desk, None);
    let s = ax.snapshot(&visible()).await.unwrap().remove(0);
    let field = find(&s, "Mail");
    assert!(
        field
            .value
            .as_deref()
            .unwrap()
            .ends_with("Day 18.\nDay 19.")
    );
    for n in 3..20 {
        let mut d = desk.lock().unwrap();
        let day = d.nodes.get_mut(&(APP.into(), p(41 + n))).unwrap();
        day.broken = true;
    }
    let live = ax.read_live(field.handle).await.unwrap();
    let value = live.value.unwrap();
    assert!(value.starts_with("Day 0.\nDay 1.\nDay 2.") && is_shortened(&value));
    let d = desk.lock().unwrap();
    let first = (String::from(APP), p(44));
    assert!(!d.silent.is_empty() && d.silent.iter().all(|k| *k == first));
}

/// A time in a page of Firefox is a group with two or three numbers in it.
/// Other groups with numbers are not.
#[tokio::test]
async fn a_time_in_firefox_is_one() {
    for gecko in [true, false] {
        let desk = desktop();
        let group = |label: &str, y| Node::new(role::PANEL, label).at(180, y, 200, 24);
        let part = |label: &str, x, y| {
            let node = Node::new(role::SPIN_BUTTON, label).at(x, y, 20, 20);
            node.text("--").with(EDITABLE_TEXT)
        };
        {
            let mut d = desk.lock().unwrap();
            d.add(APP, &p(40), &p(2), group("Preferred time", 400));
            d.add(APP, &p(41), &p(40), part("Hour", 180, 400));
            d.add(APP, &p(42), &p(40), part("Minute", 200, 400));
            d.add(APP, &p(43), &p(40), part("AM/PM", 220, 400));
            d.add(APP, &p(50), &p(2), group("Guests", 430));
            d.add(APP, &p(51), &p(50), part("Adults", 180, 430));
            d.add(APP, &p(52), &p(50), part("Children", 200, 430));
            d.add(APP, &p(60), &p(2), group("Birthday", 460));
            for (n, label) in [(61, "Day"), (62, "Year")] {
                let field = part(label, 180 + (n - 61) * 20, 460);
                let n = n as u32;
                d.add(APP, &p(n), &p(60), field.state(state::EDITABLE));
            }
            if gecko {
                d.gecko.push(APP.into());
            }
        }
        let (ax, _server) = backend(&desk, None);
        let s = ax.snapshot(&visible()).await.unwrap().remove(0);
        for (label, is) in [
            ("Preferred time", gecko),
            ("Guests", false),
            ("Birthday", false),
        ] {
            let role = match is {
                true => Role::Other("date_field".into()),
                false => Role::Group,
            };
            let e = find(&s, label);
            let live = ax.read_live(e.handle).await.unwrap();
            assert_eq!((&e.role, &live.role), (&role, &role), "{label}");
        }
    }
}

/// Firefox says at once that it has changed a text, and does it a moment
/// later. What it is asked meanwhile would be lost.
#[tokio::test]
async fn firefox_has_changed_a_text_before_it_is_asked_for_more() {
    let desk = desktop();
    let field = |label: &str, y, text: &str| {
        let node = Node::new(role::ENTRY, label).at(180, y, 200, 24).text(text);
        node.with(EDITABLE_TEXT).state(state::EDITABLE)
    };
    let name = Node {
        caret: 0,
        ..field("Name", 400, "")
    };
    let notes = field("Notes", 440, &"word ".repeat(1_000));
    {
        let mut d = desk.lock().unwrap();
        d.add(APP, &p(41), &p(2), name);
        d.add(APP, &p(42), &p(2), notes);
        d.gecko.push(APP.into());
    }
    let (ax, _server) = backend(&desk, None);
    let s = ax.snapshot(&visible()).await.unwrap().remove(0);
    let (name, notes) = (find(&s, "Name").handle, find(&s, "Notes").handle);
    // What is there right after that, if this is selected first.
    let after = async |field, op: ElementOp, selected| {
        desk.lock().unwrap().node(APP, &p(41)).selected = selected;
        ax.perform(field, op).await.unwrap();
        let mut d = desk.lock().unwrap();
        [41, 42].map(|n| d.node(APP, &p(n)).text.clone())
    };
    let put = |t: &str| ElementOp::InsertText(t.into());
    let set = |t: &str| ElementOp::SetValue(t.into());
    for (op, selected, now) in [
        (put("Ada"), None, "Ada"),
        (put(" Lovelace"), None, "Ada Lovelace"),
        (set(""), None, ""),
        (put("Bob"), None, "Bob"),
        (put("Rob"), Some((0, 3)), "Rob"),
        (put("ert"), None, "Robert"),
        (set("Robert"), None, "Robert"),
        (put("a"), None, "Roberta"),
    ] {
        let case = format!("{op:?} with {selected:?}");
        assert_eq!(after(name, op, selected).await[0], now, "{case}");
    }
    assert_eq!(after(notes, set("milk"), None).await[1], "milk");
    // Nothing is waited for that does not change.
    let began = std::time::Instant::now();
    after(notes, set("milk"), None).await;
    after(notes, put(""), None).await;
    assert!(began.elapsed() < TEXT_CHANGES_WITHIN);
    // What it says that it did, and did not, is no success.
    desk.lock().unwrap().deaf.push((APP.into(), p(42)));
    let lost = ax.perform(notes, set("eggs")).await;
    assert!(matches!(lost, Err(PlatformError::NotTaken(_))), "{lost:?}");
    let d = desk.lock().unwrap();
    assert!(d.lost.is_empty(), "{:?}", d.lost);
    let moved = |l: &&String| l.starts_with("SetCaretOffset");
    assert_eq!(d.log.iter().find(moved), None);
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
    assert_eq!(number(0.6), "0.6");
    assert_eq!(number(f64::from(0.6_f32)), "0.6");
}

/// A bar that only says that something goes on has no number. Chromium tells of
/// a zero, and that it does not know.
#[tokio::test]
async fn a_bar_that_does_not_know_how_far_it_is_has_no_number() {
    let desk = desktop();
    let bar = |name: &str| Node::new(role::PROGRESS_BAR, name).at(10, 400, 200, 20);
    for (at, n) in [
        (40, bar("Loading").with(VALUE).state(state::INDETERMINATE)),
        (41, bar("Profile").with(VALUE)),
    ] {
        desk.lock().unwrap().add(APP, &p(at), &p(2), n);
    }
    let (ax, _server) = backend(&desk, None);
    let s = ax.snapshot(&visible()).await.unwrap().remove(0);
    assert_eq!(find(&s, "Loading").value, None);
    assert_eq!(find(&s, "Profile").value.as_deref(), Some("0"));
}

/// The display server's side of a desktop: its windows, and what is done
/// to them.
#[derive(Default)]
struct Screen {
    windows: Mutex<Vec<Window>>,
    /// Where GNOME's shell shows a message.
    message: Option<Rect>,
    /// How much larger than usual the apps draw, if they do.
    scale: f64,
    /// It is KDE's Wayland: the apps do not know where their windows are.
    wayland: bool,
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
    fn apps_know(&self) -> bool {
        !self.wayland
    }

    fn list(&self) -> PlatformResult<Vec<Window>> {
        Ok(self.windows.lock().unwrap().clone())
    }

    fn at(&self, place: Point) -> PlatformResult<Vec<u32>> {
        if self.message.is_some_and(|r| r.contains(place)) {
            // The shell's window is in no list.
            return Ok(vec![9999]);
        }
        let windows = self.windows.lock().unwrap();
        let there = |w: &&Window| w.shown && w.frame.contains(place);
        let top = windows.iter().rev().find(there);
        Ok(top.map(|w| w.id).into_iter().collect())
    }

    fn scale(&self) -> f64 {
        self.scale.max(1.0)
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

/// A window that stays on top gets the click, though another one is in
/// front. That one is asked only for what is its own.
#[tokio::test]
async fn what_lies_over_the_window_in_front_gets_the_click_on_x11() {
    let (mut desk, windows) = calculator();
    let preferences = Node::new(role::FRAME, "Preferences").at(0, 0, 200, 150);
    desk.add(CALCULATOR, &p(30), ROOT_PATH, preferences);
    let reset = Node::new(role::BUTTON, "Reset").at(10, 10, 80, 40);
    desk.add(CALCULATOR, &p(31), &p(30), reset);
    let desk = desk.shared();
    // Over the "7", but not all of it.
    let over = |title: &str, pid| Window {
        id: 9,
        pid,
        title: title.into(),
        frame: Rect::new(840.0, 354.0, 200.0, 150.0),
        active: false,
        ..windows[0].clone()
    };
    let (its, ours) = (Some(CALCULATOR_PID), Some(std::process::id()));
    let seven = || Ok(Some("7".to_string()));
    let cases = [
        (over("Notes", Some(4_000_099)), Ok(Some("Notes".into()))),
        (over("Preferences", its), Ok(Some("Reset".into()))),
        // It is on no list of the app.
        (over("Colors", its), Err(())),
        (over("", ours), seven()),
    ];
    for (window, want) in cases {
        let title = window.title.clone();
        let all = [&windows[..], &[window]].concat();
        let (ax, _server) = backend_on(&desk, None, Some(Arc::new(Screen::with(all))));
        assert_eq!(hit(&ax, 860.0, 380.0).await, want, "{title}");
        assert_eq!(hit(&ax, 815.0, 380.0).await, seven(), "{title}");
    }
    let notes = [&windows[..], &[over("Notes", Some(4_000_099))]].concat();
    let (ax, _server) = backend_on(&desk, None, Some(Arc::new(Screen::with(notes))));
    let el = ax
        .hit_test(Point::new(860.0, 380.0))
        .await
        .unwrap()
        .unwrap();
    assert_eq!((el.role, el.app.pid), (Role::Window, Some(4_000_099)));
    // Beside the window in front, nothing is told.
    assert_eq!(hit(&ax, 700.0, 380.0).await, Ok(None));

    // Another window of its app is there, or was: something is over it.
    let at = |id, frame, pid, title: &str| Window {
        id,
        frame,
        ..over(title, pid)
    };
    let beside = at(9, Rect::new(100.0, 600.0, 200.0, 150.0), its, "Preferences");
    let reset = Ok(Some("Reset".to_string()));
    let bank = Rect::new(50.0, 550.0, 500.0, 300.0);
    // This one does not say whose it is.
    let bank = [at(10, bank, None, "Bank")];
    for (over, want) in [(&[][..], reset), (&bank[..], Ok(Some("Bank".into())))] {
        let all = [&windows[..], std::slice::from_ref(&beside), over].concat();
        let (ax, _server) = backend_on(&desk, None, Some(Arc::new(Screen::with(all))));
        assert_eq!(hit(&ax, 150.0, 630.0).await, want);
    }
    // A tooltip is a pop-up that the app does not tell of.
    let tip = Window {
        popup: true,
        ..at(9, Rect::new(840.0, 354.0, 80.0, 30.0), its, "")
    };
    let all = [&windows[..], &[tip]].concat();
    let (ax, _server) = backend_on(&desk, None, Some(Arc::new(Screen::with(all))));
    assert_eq!(hit(&ax, 860.0, 380.0).await, Err(()));
    assert_eq!(hit(&ax, 815.0, 380.0).await, seven());
    assert_eq!(hit(&ax, 1200.0, 110.0).await, Ok(Some("New Window".into())));

    // A message of GNOME's shell, which is no app's window.
    let screen = Screen {
        message: Some(Rect::new(700.0, 350.0, 400.0, 80.0)),
        ..Screen::with(windows)
    };
    let (ax, _server) = backend_on(&desk, None, Some(Arc::new(screen)));
    assert_eq!(hit(&ax, 860.0, 380.0).await, Err(()));
    assert_eq!(hit(&ax, 1200.0, 110.0).await, Ok(Some("New Window".into())));
    // Its app does not say that it is in front, but the X server does.
    let not_active = |n: &mut Node| n.states.retain(|s| *s != state::ACTIVE);
    not_active(desk.lock().unwrap().node(CALCULATOR, &p(1)));
    assert_eq!(hit(&ax, 860.0, 380.0).await, Err(()));
    assert_eq!(hit(&ax, 1022.0, 86.0).await, Ok(Some("Main Menu".into())));
}

/// A menu of GTK 3's menu bar is in the tree under its title, and on the
/// screen in a window of its own, over the buttons below the bar.
#[tokio::test]
async fn an_open_menu_of_gtk3_gets_the_click_on_x11() {
    let mut d = Desktop::new();
    d.app(EDITOR, 4_000_030, "gimp");
    let mut add = |n: u32, parent: &str, node: Node| d.add(EDITOR, &p(n), parent, node);
    let frame = Node::new(role::FRAME, "Drawing").at(60, 40, 600, 400);
    add(1, ROOT_PATH, frame.state(state::ACTIVE));
    let bar = Node::new(role::MENU_BAR, "").at(60, 40, 600, 25);
    add(2, &p(1), bar);
    let title = Node::new(role::MENU, "File").at(60, 40, 40, 25);
    add(3, &p(2), title.actions(&["click"]));
    let print = Node::new(role::MENU_ITEM, "Print").at(61, 66, 150, 25);
    add(4, &p(3), print.actions(&["click"]));
    let draw = Node::new(role::BUTTON, "Draw").at(70, 68, 60, 30);
    add(5, &p(1), draw.actions(&["click"]));
    let desk = d.shared();
    let window = Window {
        id: 1,
        pid: Some(4_000_030),
        title: "Drawing".into(),
        frame: Rect::new(60.0, 40.0, 600.0, 400.0),
        shown: true,
        active: true,
        ..Window::default()
    };
    let over = |frame| Window {
        id: 2,
        popup: true,
        title: String::new(),
        active: false,
        frame,
        ..window.clone()
    };
    let menu = over(Rect::new(60.0, 65.0, 152.0, 60.0));
    let tooltip = over(Rect::new(90.0, 60.0, 80.0, 20.0));
    let found = |label: &str| Ok(Some(label.to_string()));
    for (popups, want) in [
        (vec![menu.clone()], [found("Print"), Err(())]),
        // It is not known what it is: it may be gone in a moment.
        (vec![tooltip.clone()], [Err(()), found("Draw")]),
        (vec![], [found("Draw"), found("Draw")]),
    ] {
        let all = [std::slice::from_ref(&window), &popups[..]].concat();
        let (ax, _server) = backend_on(&desk, None, Some(Arc::new(Screen::with(all))));
        let hits = [hit(&ax, 100.0, 78.0).await, hit(&ax, 100.0, 95.0).await];
        assert_eq!(hits, want, "{popups:?}");
    }
    // A menu of its own, as one that a right-click opens, is in front.
    {
        let mut d = desk.lock().unwrap();
        let states = &mut d.node(EDITOR, &p(1)).states;
        states.retain(|s| *s != state::ACTIVE);
        let own = Node::new(role::WINDOW, "").at(60, 65, 152, 60);
        d.add(EDITOR, &p(6), ROOT_PATH, own.state(state::ACTIVE));
        let items = Node::new(role::MENU, "").at(60, 65, 152, 60);
        d.add(EDITOR, &p(7), &p(6), items);
        let copy = Node::new(role::MENU_ITEM, "Copy").at(61, 66, 150, 25);
        d.add(EDITOR, &p(8), &p(7), copy.actions(&["click"]));
    }
    let (ax, _server) = backend_on(
        &desk,
        None,
        Some(Arc::new(Screen::with(vec![window, menu]))),
    );
    assert_eq!(hit(&ax, 100.0, 78.0).await, found("Copy"));
}

/// Qt leaves an open menu out of the windows it lists, and only an event
/// tells of it.
/// Dolphin's window with a file in it, which the test adds to, and a backend.
/// What is `out` of the tree is in no list of children.
fn dolphin(more: Vec<(u32, u32, Node)>, out: u32, popup: Option<Rect>) -> (Shared, Arc<Screen>) {
    let mut d = Desktop::new();
    d.app(EDITOR, 4_000_031, "dolphin");
    d.qt.push(EDITOR.into());
    let frame = Node::new(role::FRAME, "Documents").at(60, 40, 600, 400);
    d.add(EDITOR, &p(1), ROOT_PATH, frame.state(state::ACTIVE));
    let file = Node::new(role::LIST_ITEM, "Old notes.txt").at(70, 60, 100, 80);
    d.add(EDITOR, &p(2), &p(1), file);
    for (n, parent, node) in more {
        d.add(EDITOR, &p(n), &p(parent), node);
    }
    d.node(EDITOR, &p(1)).children.retain(|(_, k)| *k != p(out));
    let window = Window {
        id: 1,
        pid: Some(4_000_031),
        title: "Documents".into(),
        frame: Rect::new(60.0, 40.0, 600.0, 400.0),
        shown: true,
        active: true,
        ..Window::default()
    };
    let menu = popup.map(|frame| Window {
        id: 2,
        popup: true,
        title: String::new(),
        active: false,
        frame,
        ..window.clone()
    });
    let windows = std::iter::once(window).chain(menu).collect();
    (d.shared(), Arc::new(Screen::with(windows)))
}

/// `ax` hears of the object `n` of [`dolphin`] that its state `detail` is now
/// `on`.
async fn tells(ax: &LinuxAccessibility, n: u32, detail: &str, on: i32) {
    let s = Signal {
        obj: ObjRef::new(EDITOR, p(n)),
        iface: "org.a11y.atspi.Event.Object".into(),
        member: "StateChanged".into(),
        detail: detail.into(),
        detail1: on,
    };
    let inner = ax.inner.clone();
    let heard = ax.bus.run(async move {
        let conn = inner.conn().await?;
        Ok(inner.on_signal(&conn, &s, None, None).await)
    });
    heard.await.unwrap();
}

#[tokio::test]
async fn an_open_menu_of_qt_is_read_with_the_window_it_belongs_to() {
    let menu = Node::new(role::POPUP_MENU, "").at(100, 90, 150, 60);
    let trash = Node::new(role::MENU_ITEM, "Move to Trash").at(101, 91, 148, 28);
    let more = vec![(3, 1, menu), (4, 3, trash.actions(&["Press"]))];
    let (desk, screen) = dolphin(more, 3, Some(Rect::new(100.0, 90.0, 150.0, 60.0)));
    let (ax, _server) = backend_on(&desk, None, Some(screen));
    let labels = async || {
        let s = ax.snapshot(&visible()).await.unwrap().remove(0);
        let named = s.elements.iter().filter(|e| !e.label.is_empty());
        named.map(|e| e.label.clone()).collect::<Vec<_>>()
    };
    let without = ["dolphin", "Documents", "Old notes.txt"];
    assert_eq!(labels().await, without);
    assert!(hit(&ax, 120.0, 100.0).await.is_err(), "something is there");
    // Other things come up as well.
    for n in [2, 3, 3] {
        tells(&ax, n, "showing", 1).await;
    }
    let s = ax.snapshot(&visible()).await.unwrap().remove(0);
    let item = find(&s, "Move to Trash");
    assert_eq!(item.role, Role::MenuItem);
    assert_eq!(item.frame, Rect::new(101.0, 91.0, 148.0, 28.0));
    let up = |e: &RawElement| s.elements[e.parent.unwrap() as usize].clone();
    let holder = up(item);
    assert_eq!(up(&holder).label, "Documents");
    let found = Ok(Some("Move to Trash".to_string()));
    assert_eq!(hit(&ax, 120.0, 100.0).await, found);
    // Pressed without a click, it would leave the menu open.
    let press = async || ax.offers(item.handle, &ElementOp::Press).await.unwrap();
    assert!(!press().await);
    // It has closed.
    let gone = |s: &u32| *s != state::SHOWING;
    let states = |d: &mut Desktop| d.node(EDITOR, &p(3)).states.retain(gone);
    states(&mut desk.lock().unwrap());
    assert!(press().await);
    assert_eq!(labels().await, without);
}

/// On KDE's Wayland, apps count from the corner of their window, and in a menu
/// from that of the menu. KWin knows where these are.
#[tokio::test]
async fn on_kdes_wayland_a_window_and_its_menu_are_where_kwin_has_them() {
    let menu = Node::new(role::POPUP_MENU, "").at(0, 0, 150, 60);
    let trash = Node::new(role::MENU_ITEM, "Move to Trash").at(1, 1, 148, 28);
    let name = Node::new(role::TEXT, "Name").at(10, 220, 96, 24);
    let more = vec![
        (3, 1, menu),
        (4, 3, trash.actions(&["Press"])),
        (6, 1, name.text("abc").state(state::EDITABLE)),
    ];
    let (desk, screen) = dolphin(more, 3, Some(Rect::new(180.0, 150.0, 150.0, 60.0)));
    {
        let mut d = desk.lock().unwrap();
        d.wayland = true;
        d.node(EDITOR, &p(1)).extents = (0, 0, 600, 400);
        d.node(EDITOR, &p(2)).extents = (10, 20, 100, 80);
    }
    let mut screen = Arc::into_inner(screen).unwrap();
    screen.wayland = true;
    let screen = Arc::new(screen);
    let (ax, _server) = backend_on(&desk, None, Some(screen.clone()));
    let frame = async |label: &str| {
        let s = ax.snapshot(&visible()).await.unwrap().remove(0);
        find(&s, label).frame
    };
    // Dolphin's window is at (60, 40).
    let row = Rect::new(70.0, 60.0, 100.0, 80.0);
    assert_eq!(frame("Old notes.txt").await, row);
    let hits = async |x, y| hit(&ax, x, y).await;
    let there = |label: &str| Ok(Some(label.to_string()));
    assert_eq!(hits(90.0, 80.0).await, there("Old notes.txt"));
    assert_eq!(hits(80.0, 270.0).await, there("Name"));
    assert!(hits(200.0, 160.0).await.is_err(), "nobody told of the menu");
    tells(&ax, 3, "showing", 1).await;
    let item = Rect::new(181.0, 151.0, 148.0, 28.0);
    assert_eq!(frame("Move to Trash").await, item);
    assert_eq!(hits(200.0, 160.0).await, there("Move to Trash"));
    let s = ax.snapshot(&visible()).await.unwrap().remove(0);
    let trash = find(&s, "Move to Trash").handle;
    assert_eq!(ax.read_live(trash).await.unwrap().frame, item);
    assert!(!ax.offers(trash, &ElementOp::Press).await.unwrap());
    // KWin tells of a move at once.
    for w in screen.windows.lock().unwrap().iter_mut() {
        w.frame = Rect::new(w.frame.x + 100.0, w.frame.y, w.frame.w, w.frame.h);
    }
    let moved = Rect::new(281.0, 151.0, 148.0, 28.0);
    assert_eq!(ax.read_live(trash).await.unwrap().frame, moved);
    assert_eq!(hits(200.0, 80.0).await, there("Old notes.txt"));
}

/// Dolphin has the field for a new name in no list. It says that this has the
/// focus, and then that the file does.
#[tokio::test]
async fn a_field_of_qt_that_is_in_no_list_is_read_while_it_has_the_focus() {
    let name = Node::new(role::TEXT, "").at(72, 110, 96, 24);
    let name = name.text("Old notes.txt").with(EDITABLE_TEXT);
    let more = vec![(5, 1, name.state(state::EDITABLE))];
    let (desk, screen) = dolphin(more, 5, None);
    let (ax, _server) = backend_on(&desk, None, Some(screen));
    let field = async || {
        let s = ax.snapshot(&visible()).await.unwrap().remove(0);
        let field = s.elements.iter().find(|e| e.role.is_text_input());
        field.and_then(|e| e.value.clone())
    };
    let focus = async || ax.focused().await.unwrap().map(|e| e.role);
    let states = |n: u32, on: bool| {
        let mut d = desk.lock().unwrap();
        let of = &mut d.node(EDITOR, &p(n)).states;
        of.retain(|s| *s != state::FOCUSED);
        of.extend(on.then_some(state::FOCUSED));
    };
    states(2, true);
    tells(&ax, 2, "focused", 1).await;
    assert_eq!(field().await, None);
    assert_eq!(focus().await, Some(Role::Row));
    states(5, true);
    for (n, on) in [(2, 0), (5, 1), (5, 0), (2, 1)] {
        tells(&ax, n, "focused", on).await;
    }
    assert_eq!(field().await.as_deref(), Some("Old notes.txt"));
    assert_eq!(focus().await, Some(Role::TextField));
    // Return has closed it.
    states(5, false);
    assert_eq!(field().await, None);
    assert_eq!(focus().await, Some(Role::Row));
}

/// The text in Kate says no when asked to take the focus.
#[tokio::test]
async fn a_field_of_qt_that_takes_no_focus_when_asked_is_clicked() {
    let text = Node::new(role::TEXT, "Groceries.txt").at(72, 110, 300, 200);
    let text = text.text("milk").state(state::EDITABLE);
    let (desk, screen) = dolphin(vec![(5, 1, text)], 0, None);
    desk.lock().unwrap().no_focus = true;
    let (ax, _server) = backend_on(&desk, None, Some(screen));
    let s = ax.snapshot(&visible()).await.unwrap().remove(0);
    let text = find(&s, "Groceries.txt").handle;
    let r = ax.perform(text, ElementOp::Focus).await;
    assert!(matches!(r, Err(PlatformError::Unsupported(_))), "{r:?}");
    // It is there already.
    let focused = |d: &mut Desktop| d.node(EDITOR, &p(5)).states.push(state::FOCUSED);
    focused(&mut desk.lock().unwrap());
    ax.perform(text, ElementOp::Focus).await.unwrap();
}

/// By what holds the thing under the pointer, what lies over a target is told
/// from what is a part of it. What a button opened hangs from it, in GTK 4.
#[tokio::test]
async fn what_holds_an_element_is_told_up_to_its_window() {
    let (mut desk, windows) = calculator();
    let mut popover = Node::new(role::PANEL, "").at(0, 0, 90, 60);
    popover.layer = layout::LAYER_POPUP;
    desk.add(CALCULATOR, &p(20), &p(3), popover);
    let sure = Node::new(role::LABEL, "Sure?").at(5, 5, 80, 20);
    desk.add(CALCULATOR, &p(21), &p(20), sure);
    let screen = Arc::new(Screen::with(windows));
    let (ax, _server) = backend_on(&desk.shared(), None, Some(screen));
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let known = |id: u64| s.elements.iter().find(|e| e.identity == id);
    let over = |name: &str| Role::Other(name.into());
    let (group, button) = (Role::Group, Role::Button);
    for (n, roles) in [
        (3, vec![button.clone(), group.clone(), Role::Window]),
        // One button in another is one button.
        (
            6,
            vec![
                group.clone(),
                button.clone(),
                group.clone(),
                group.clone(),
                Role::Window,
            ],
        ),
        (
            8,
            vec![
                Role::MenuItem,
                over("menu"),
                button.clone(),
                group.clone(),
                Role::Window,
            ],
        ),
        (
            21,
            vec![
                Role::StaticText,
                over("popover"),
                button.clone(),
                group.clone(),
                Role::Window,
            ],
        ),
        (1, vec![Role::Window]),
    ] {
        let id = ObjRef::new(CALCULATOR, p(n)).identity();
        assert!(known(id).is_some(), "{n}");
        let all = ax.holders(NativeHandle(id)).await.unwrap();
        let found: Vec<Role> = all.iter().map(|h| h.role.clone()).collect();
        assert_eq!(found, roles, "{n}");
        assert_eq!(all[0].identity, id);
        for h in &all {
            assert!(ax.read_live(h.handle).await.is_ok(), "{n}: {h:?}");
        }
    }
    let gone = ax.holders(NativeHandle(1)).await;
    assert_eq!(gone, Err(PlatformError::ElementGone));
}

/// The way down a menu of GNOME's text editor, as GTK 4.14 has it: the sixth
/// is the page of a stack. (Pictures of it show the item at (536, 46). It
/// says where its text begins, which is 12 further.)
#[test]
fn a_page_says_for_its_own_place_where_the_widget_on_it_is() {
    let said = [
        (506, 6, 258, 386),
        (530, 40, 212, 328),
        (530, 40, 210, 326),
        (530, 40, 210, 326),
        (530, 40, 210, 326),
        (536, 46, 210, 326),
        (542, 52, 210, 326),
        (542, 52, 198, 314),
        (554, 52, 198, 32),
    ];
    let rect = |(x, y, w, h): (i32, i32, i32, i32)| {
        Rect::new(f64::from(x), f64::from(y), f64::from(w), f64::from(h))
    };
    let mut above = Above::default();
    let is = said.map(|r| {
        let mut own = Some(rect(r));
        above = above.down_to(&mut own);
        own.unwrap()
    });
    assert_eq!(is[..6], said.map(rect)[..6]);
    assert_eq!(is[6], rect((536, 46, 210, 326)));
    assert_eq!(is[8], rect((548, 46, 198, 32)));
}

#[tokio::test]
async fn what_is_on_a_page_of_a_stack_is_not_counted_twice_as_far_in() {
    let (mut d, windows) = calculator();
    let mut add = |n, parent, node| d.add(CALCULATOR, &p(n), &p(parent), node);
    let panel = |x, y, w, h| Node::new(role::PANEL, "").at(x, y, w, h);
    // In the middle of the stack: 30 from its left, and 24 from its top.
    add(20, 2, panel(0, 100, 360, 400));
    add(21, 20, panel(30, 124, 300, 350));
    add(22, 21, panel(60, 148, 300, 350));
    let done = Node::new(role::BUTTON, "Done").at(70, 160, 40, 30);
    add(23, 22, done.state(state::FOCUSED));
    let desk = d.shared();
    let screen = || Some(Arc::new(Screen::with(windows.clone())) as Arc<dyn Windows>);
    let at = Rect::new(840.0, 200.0, 40.0, 30.0);
    let (ax, _server) = backend_on(&desk, None, screen());
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    assert_eq!(find(s, "Done").frame, at);
    assert_eq!(placed(&ax, find(s, "Done").handle).await, (at, true));
    assert_eq!(hit(&ax, 850.0, 210.0).await, Ok(Some("Done".into())));
    assert_eq!(hit(&ax, 810.0, 370.0).await, Ok(Some("7".into())));
    // One that no walk has seen.
    let (ax, _server) = backend_on(&desk, None, screen());
    let focused = ax.focused().await.unwrap().unwrap();
    assert_eq!((focused.label.as_str(), focused.frame), ("Done", at));
}

/// The calculator with its shadow, and its menu, as GNOME's shell draws
/// them: its window is at (800, 64), the menu at (1160, 80).
const DRAWN: [fake::Drawn; 2] = [(739, 9, 482, 622), (1160, 80, 274, 418)];
/// Another app's window, larger, that lies under it.
const UNDER: fake::Drawn = (66, 32, 1374, 868);

fn over(under: &[fake::Drawn], more: &[fake::Drawn]) -> Vec<fake::Drawn> {
    [under, &DRAWN, more].concat()
}

async fn placed(ax: &LinuxAccessibility, h: NativeHandle) -> (Rect, bool) {
    let live = ax.read_live(h).await.unwrap();
    (live.frame, live.placed)
}

/// What a click at (`x`, `y`) would go to: `Err` if that cannot be told.
async fn hit(ax: &LinuxAccessibility, x: f64, y: f64) -> Result<Option<String>, ()> {
    match ax.hit_test(Point::new(x, y)).await {
        Ok(hit) => Ok(hit.map(|l| {
            assert!(l.placed && l.frame.contains(Point::new(x, y)), "{l:?}");
            l.label
        })),
        Err(PlatformError::Blind) => Err(()),
        Err(e) => panic!("{e}"),
    }
}

#[tokio::test]
async fn on_gnomes_wayland_the_window_in_front_is_where_the_shell_draws_it() {
    let (mut d, _) = calculator();
    d.gnome_wayland(&over(&[UNDER], &[]));
    let desk = d.shared();
    let (ax, _server) = backend(&desk, None);
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let seven = (Rect::new(810.0, 364.0, 80.0, 40.0), true);
    let item = (Rect::new(1170.0, 100.0, 254.0, 32.0), true);
    for (label, at) in [("7", seven), ("New Window", item)] {
        let e = find(s, label);
        assert_eq!(e.frame, at.0, "{label}");
        assert_eq!(placed(&ax, e.handle).await, at, "{label}");
    }
    assert!(ax.sees_places().await.unwrap());

    let named = |l: &str| Ok(Some(l.to_string()));
    assert_eq!(hit(&ax, 850.0, 380.0).await, named("7"));
    assert_eq!(hit(&ax, 1200.0, 110.0).await, named("New Window"));
    // The wallpaper, or the bar on top.
    assert_eq!(hit(&ax, 1700.0, 900.0).await, Ok(None));
    // The window under it, and its own shadow, over that.
    assert_eq!(hit(&ax, 200.0, 380.0).await, Err(()));
    assert_eq!(hit(&ax, 760.0, 380.0).await, Err(()));
    // The apps that are open; the desktop is none.
    assert_eq!(ax.apps().await.unwrap(), ["gnome-calculator"]);

    // A tooltip, or another app's window that stays on top, covers what is
    // under it, and nothing else.
    desk.lock()
        .unwrap()
        .draw(&over(&[UNDER], &[(820, 370, 90, 31)]));
    assert_eq!(hit(&ax, 850.0, 380.0).await, Err(()));
    assert_eq!(hit(&ax, 815.0, 366.0).await, named("7"));
    assert_eq!(placed(&ax, find(s, "7").handle).await, seven);

    // So does a message of the desktop, which is no window.
    {
        let mut desk = desk.lock().unwrap();
        desk.draw(&over(&[UNDER], &[]));
        desk.message((600, 300, 500, 90));
    }
    assert_eq!(hit(&ax, 850.0, 380.0).await, Err(()));
    assert_eq!(hit(&ax, 850.0, 395.0).await, named("7"));
    assert_eq!(placed(&ax, find(s, "7").handle).await, seven);
}

/// What an app says of its window is right only if the shell draws that. A
/// wrong place would be clicked.
#[tokio::test]
async fn on_wayland_a_place_that_nobody_tells_is_not_made_up() {
    let own = Rect::new(10.0, 300.0, 80.0, 40.0);
    let screen = Rect::new(810.0, 364.0, 80.0, 40.0);
    type Change = fn(&mut Desktop);
    let cases: [(&str, Change); 5] = [
        ("another desktop than GNOME's", |d| {
            d.node(fake::SHELL, ROOT_PATH).name = "plasmashell".into();
        }),
        ("the overview, or the lock screen", |d| {
            let windows = d.node(fake::SHELL, fake::WINDOWS);
            windows.states.retain(|s| *s != state::SHOWING);
        }),
        ("a shadow that is not known", |d| {
            d.draw(&[(700, 0, 520, 640)]);
        }),
        ("a larger window on top of it", |d| {
            d.draw(&over(&[], &[UNDER]));
        }),
        ("it is not in front", |d| {
            let window = d.node(CALCULATOR, &p(1));
            window.states.retain(|s| *s != state::ACTIVE);
        }),
    ];
    for (why, change) in cases {
        let scope = ObserveScope {
            pid: Some(CALCULATOR_PID as i32),
            ..visible()
        };
        // From the start: it is told in its window, and can be pressed.
        let (mut d, _) = calculator();
        d.gnome_wayland(&over(&[], &[]));
        change(&mut d);
        let desk = d.shared();
        let (ax, _server) = backend(&desk, None);
        let s = &ax.snapshot(&scope).await.unwrap()[0];
        assert_eq!(find(s, "7").frame, own, "{why}");
        assert_eq!(placed(&ax, find(s, "7").handle).await, (own, false));
        assert!(!ax.sees_places().await.unwrap(), "{why}");
        assert_eq!(hit(&ax, 850.0, 380.0).await, Err(()), "{why}");
        let seven = find(s, "7").handle;
        ax.perform(seven, ElementOp::Press).await.unwrap();
        assert_eq!(
            desk.lock().unwrap().log,
            ["DoAction /org/a11y/atspi/accessible/3 click"]
        );

        // Later: it is the same element, and has not moved, but there is no
        // place to click any more.
        let (mut d, _) = calculator();
        d.gnome_wayland(&over(&[], &[]));
        let desk = d.shared();
        let (ax, _server) = backend(&desk, None);
        let s = &ax.snapshot(&scope).await.unwrap()[0];
        assert_eq!(find(s, "7").frame, screen, "{why}");
        change(&mut desk.lock().unwrap());
        if why.starts_with("another") {
            continue;
        }
        let seven = find(s, "7").handle;
        assert_eq!(placed(&ax, seven).await, (screen, false), "{why}");
        assert_eq!(hit(&ax, 850.0, 380.0).await, Err(()), "{why}");
    }
}

/// A window grows into its place as it opens. Meanwhile it would be taken
/// for the one of the same size that lies under it.
#[tokio::test]
async fn a_window_that_opens_is_placed_once_it_has_grown() {
    let old: fake::Drawn = (100, 200, 482, 622);
    let (mut d, _) = calculator();
    d.gnome_wayland(&[old]);
    d.next_drawn.extend([
        vec![old, (977, 626, 5, 31)],
        vec![old, (820, 300, 320, 420)],
        vec![old, (742, 14, 476, 614)],
    ]);
    d.next_drawn.push_back([&[old][..], &DRAWN].concat());
    let (ax, _server) = backend(&d.shared(), None);
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    assert_eq!(find(s, "7").frame, Rect::new(810.0, 364.0, 80.0, 40.0));
}

/// The shell has a menu of its own open: then the windows are not the first
/// thing in its tree.
#[tokio::test]
async fn the_windows_are_found_past_a_menu_of_the_shell() {
    let (mut d, _) = calculator();
    d.gnome_wayland(&DRAWN);
    let empty = Node::new(role::PANEL, "").at(0, 0, 0, 0);
    d.add(fake::SHELL, &p(99), fake::STAGE, empty);
    d.node(fake::SHELL, fake::STAGE).children.reverse();
    let (ax, _server) = backend(&d.shared(), None);
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    assert_eq!(find(s, "7").frame, Rect::new(810.0, 364.0, 80.0, 40.0));
}

/// GTK 4 before 4.18 does not say of a dialog that it is the active window.
/// Something in it has the focus then. (In Chrome that is no sign.)
#[tokio::test]
async fn a_dialog_of_gtk_4_is_in_front_if_something_in_it_has_the_focus() {
    // Where it is drawn, with its shadow.
    let drawn: fake::Drawn = (578, 278, 348, 244);
    let at = Rect::new(752.0, 450.0, 152.0, 50.0);
    let scene = |role: u32, focused: bool| {
        let (mut d, windows) = calculator();
        browser(&mut d, 1.0, (0, 0), (1374, 868));
        d.node(BROWSER, &p(5)).states.push(state::FOCUSED);
        for bus in [CALCULATOR, BROWSER] {
            let states = &mut d.node(bus, &p(1)).states;
            states.retain(|s| *s != state::ACTIVE);
        }
        let dialog = Node::new(role, "Question").at(0, 0, 304, 200);
        d.add(CALCULATOR, &p(30), ROOT_PATH, dialog);
        let mut yes = Node::new(role::BUTTON, "Yes please").at(152, 150, 152, 50);
        yes.states.extend(focused.then_some(state::FOCUSED));
        d.add(CALCULATOR, &p(31), &p(30), yes.actions(&["click"]));
        (d, windows)
    };
    // (One of keyboard shortcuts is said to be nothing in particular.)
    for role in [role::DIALOG, role::ALERT, role::FILLER] {
        let (mut d, _) = scene(role, true);
        d.gnome_wayland(&[UNDER, DRAWN[0], drawn]);
        let (ax, _server) = backend(&d.shared(), None);
        let s = &ax.snapshot(&visible()).await.unwrap()[0];
        assert_eq!(find(s, "Yes please").frame, at);
        assert_eq!(placed(&ax, find(s, "Yes please").handle).await, (at, true));
        assert_eq!(hit(&ax, 800.0, 470.0).await, Ok(Some("Yes please".into())));
        let focused = ax.focused().await.unwrap().unwrap();
        assert_eq!((focused.label.as_str(), focused.frame), ("Yes please", at));
        // The window behind it.
        assert!(!placed(&ax, find(s, "7").handle).await.1);
        assert_eq!(hit(&ax, 850.0, 260.0).await, Err(()));
    }

    // Nothing has the focus: nobody says what is in front.
    let (mut d, _) = scene(role::DIALOG, false);
    d.gnome_wayland(&[UNDER, DRAWN[0], drawn]);
    let (ax, _server) = backend(&d.shared(), None);
    match ax.snapshot(&visible()).await {
        Err(PlatformError::NotFound(why)) => assert_eq!(why, "no window is active"),
        other => panic!("{other:?}"),
    }

    // On X11 too.
    let (d, mut windows) = scene(role::DIALOG, true);
    windows.iter_mut().for_each(|w| w.active = false);
    windows.push(Window {
        id: 9,
        pid: Some(CALCULATOR_PID),
        title: "Question".into(),
        frame: Rect::new(600.0, 300.0, 304.0, 200.0),
        shown: true,
        active: true,
        ..Window::default()
    });
    let screen = Arc::new(Screen::with(windows)) as Arc<dyn Windows>;
    let (ax, _server) = backend_on(&d.shared(), None, Some(screen));
    let focused = ax.focused().await.unwrap().unwrap();
    assert_eq!((focused.label.as_str(), focused.frame), ("Yes please", at));
    assert_eq!(hit(&ax, 800.0, 470.0).await, Ok(Some("Yes please".into())));
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    assert_eq!(s.app.window_title.as_deref(), Some("Question"));
}

/// GTK 3 and Chromium say where things are in their windows too, there. A
/// menu of theirs is a window of its own, and the active one.
#[tokio::test]
async fn an_app_without_gtk_4_is_asked_by_points_in_its_window() {
    for chromium in [false, true] {
        asked_by_points_in_its_window(chromium).await;
    }
}

const EDITOR: &str = ":1.30";

async fn asked_by_points_in_its_window(chromium: bool) {
    let mut d = Desktop::new();
    d.app(EDITOR, 4_000_030, "gedit");
    // GTK 3 opens the menu at a place of the window, as it has it.
    let mut opened = (309, 222);
    if chromium {
        d.chromium.push(EDITOR.into());
        // Chromium knows where in the window it is.
        opened = (680, 70);
    }
    let mut add = |n: u32, parent: &str, node: Node| d.add(EDITOR, &p(n), parent, node);
    // Its window has a shadow of 26 to 29, and counts it in.
    let frame = Node::new(role::FRAME, "Notes").at(0, 0, 952, 652);
    add(1, ROOT_PATH, frame.state(state::ACTIVE));
    let save = Node::new(role::BUTTON, "Save").at(700, 30, 60, 34);
    add(2, &p(1), save.actions(&["click"]));
    d.gnome_wayland(&[UNDER, (300, 100, 952, 652)]);
    let desk = d.shared();
    let (ax, _server) = backend(&desk, None);
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let save = Rect::new(1000.0, 130.0, 60.0, 34.0);
    assert_eq!(find(s, "Save").frame, save);
    let before = find(s, "Save").handle;
    assert_eq!(placed(&ax, before).await, (save, true));
    assert_eq!(hit(&ax, 1010.0, 140.0).await, Ok(Some("Save".into())));
    assert_eq!(hit(&ax, 280.0, 140.0).await, Err(()));

    {
        let mut d = desk.lock().unwrap();
        let window = d.node(EDITOR, &p(1));
        window.states.retain(|s| *s != state::ACTIVE);
        let (x, y) = opened;
        let menu = Node::new(role::WINDOW, "").at(x, y, 220, 300).from(x, y);
        d.add(EDITOR, &p(3), ROOT_PATH, menu.state(state::ACTIVE));
        let item = Node::new(role::MENU_ITEM, "Print").at(x + 8, y + 40, 204, 30);
        d.add(EDITOR, &p(4), &p(3), item.from(x, y).actions(&["click"]));
        d.draw(&[UNDER, (300, 100, 952, 652), (980, 170, 220, 300)]);
    }
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let print = (Rect::new(988.0, 210.0, 204.0, 30.0), true);
    assert_eq!(placed(&ax, find(s, "Print").handle).await, print);
    assert_eq!(hit(&ax, 1000.0, 220.0).await, Ok(Some("Print".into())));
    // Under the menu nothing can be clicked: that would only close it.
    assert_eq!(hit(&ax, 1010.0, 140.0).await, Err(()));
    let (_, there) = placed(&ax, find(s, "Save").handle).await;
    assert!(!there && !ax.sees_places().await.unwrap());
}

/// A popover of GTK 3 belongs to the button that opened it, and the window
/// lists it after what it covers. On Wayland it is drawn as a part of the
/// window, and can stick out of it.
#[tokio::test]
async fn a_popover_of_gtk_3_is_where_it_is_over_its_window() {
    let app = |wayland: bool| {
        // On X11 positions are the screen's: the window's shadow is not at 0.
        let (x, y) = if wayland { (0, 0) } else { (300, 100) };
        let mut d = Desktop::new();
        d.app(EDITOR, 4_000_030, "gedit");
        let mut add = |n: u32, parent: &str, node: Node| d.add(EDITOR, &p(n), parent, node);
        let frame = Node::new(role::FRAME, "Notes").at(x, y, 952, 499);
        add(1, ROOT_PATH, frame.state(state::ACTIVE));
        let text = Node::new(role::TEXT, "Letter").at(x + 26, y + 70, 900, 400);
        add(2, &p(1), text.text("Dear Ada"));
        let bar = Node::new(role::PANEL, "").at(x + 26, y + 23, 900, 47);
        add(3, &p(1), bar);
        let button = Node::new(role::TOGGLE_BUTTON, "Menu").at(x + 757, y + 23, 36, 46);
        add(4, &p(3), button.actions(&["click"]));
        let (left, top) = (x + 641, y + 69);
        let popover = Node::new(role::PANEL, "").at(left, top, 268, 467);
        add(5, &p(1), popover.from(left, top));
        for (n, name, down) in [(6, "Save As...", 118), (7, "About gedit", 440)] {
            let item = Node::new(role::BUTTON, name).at(left + 25, top + down, 218, 26);
            add(n, &p(5), item.from(left, top).actions(&["click"]));
        }
        d.node(EDITOR, &p(5)).parent = Some((EDITOR.into(), p(4)));
        if wayland {
            d.gnome_wayland(&[UNDER, (300, 100, 952, 499)]);
        }
        d.shared()
    };
    let is = |down: f64| Rect::new(966.0, 169.0 + down, 218.0, 26.0);
    for wayland in [true, false] {
        let screen = Arc::new(Screen::default()) as Arc<dyn Windows>;
        let (ax, _server) = backend_on(&app(wayland), None, (!wayland).then_some(screen));
        let s = &ax.snapshot(&visible()).await.unwrap()[0];
        let save = find(s, "Save As...");
        assert_eq!(save.frame, is(118.0), "wayland: {wayland}");
        assert_eq!(placed(&ax, save.handle).await, (is(118.0), true));
        assert_eq!(
            hit(&ax, 1000.0, 300.0).await,
            Ok(Some("Save As...".into())),
            "wayland: {wayland}"
        );
        // Beside it, what it lies on.
        assert_eq!(hit(&ax, 500.0, 300.0).await, Ok(Some("Letter".into())));
        // The last one sticks out of the window, which X11 does not show.
        let about = s.elements.iter().find(|e| e.label == "About gedit");
        assert_eq!(about.map(|e| e.frame), wayland.then_some(is(440.0)));
    }
}

const BROWSER: &str = ":1.31";

/// Chrome with a page: a frame, a button of its own, the panel that the page
/// is in, the page, and a button in it. It counts `k` pixels for a unit in
/// the page, from (`x`, `y`) of the screen in all else.
fn browser(d: &mut Desktop, k: f64, (x, y): (i32, i32), (w, h): (i32, i32)) {
    d.app(BROWSER, 4_000_031, "Google Chrome");
    d.chromium.push(BROWSER.into());
    d.pixels = k;
    let mut add = |n: u32, parent: &str, node: Node| d.add(BROWSER, &p(n), parent, node);
    let button = |name| Node::new(role::BUTTON, name).actions(&["click"]);
    let frame = Node::new(role::FRAME, "Shop").at(x, y, w, h);
    add(1, ROOT_PATH, frame.state(state::ACTIVE));
    add(2, &p(1), button("Reload").at(x + 90, y + 60, 28, 28));
    let panel = Node::new(role::PANEL, "").at(x + 10, y + 153, w - 20, h - 166);
    add(3, &p(1), panel);
    let px = |v: i32| (f64::from(v) * k).round() as i32;
    let at = |n: Node, l: i32, t: i32, w: i32, h: i32| n.at(px(x + l), px(y + t), px(w), px(h));
    let page = Node::new(role::DOCUMENT_WEB, "Shop").with(COLLECTION);
    add(4, &p(3), at(page, 10, 153, w - 20, h - 166));
    add(5, &p(4), at(button("Go"), 40, 300, 80, 30));
    if k > 1.0 {
        // Here looks who takes the pixels for units, or the units for pixels.
        add(6, &p(1), button("Back").at(x + 45, y + 30, 42, 30));
        add(7, &p(4), button("Leave").at(x + 40, y + 300, 80, 30));
    }
}

/// Where Chrome's window is in the tests on Wayland.
const SHOP: fake::Drawn = (467, 125, 1050, 880);

/// Chrome tells of nothing in its windows until somebody asks for what only
/// screen readers want to know. Its page takes a moment longer than its own
/// controls, and is waited for at the first look.
#[tokio::test]
async fn chrome_is_asked_to_tell_of_its_page() {
    for late in [0, 1, 3] {
        let mut d = Desktop::new();
        browser(&mut d, 1.0, (0, 0), (1050, 880));
        d.gnome_wayland(&[UNDER, SHOP]);
        (d.asleep, d.late) = (vec![BROWSER.into()], late);
        let desk = d.shared();
        let (ax, _server) = backend(&desk, None);
        let s = &ax.snapshot(&visible()).await.unwrap()[0];
        for label in ["Reload", "Shop", "Go"] {
            let told = s.elements.iter().any(|e| e.label == label);
            assert!(told, "{label}, {late} times too early");
        }
        // Nobody is asked twice, nor who tells of all of it anyway.
        ax.snapshot(&visible()).await.unwrap();
        assert_eq!(desk.lock().unwrap().asked, [BROWSER]);
    }
    let desk = desktop();
    let (ax, _server) = backend(&desk, None);
    ax.snapshot(&visible()).await.unwrap();
    assert!(desk.lock().unwrap().asked.is_empty());
}

/// Started for an account that never ran it, Chrome shows its terms first, and
/// does not even tell of that window until somebody asks. It has no page that one
/// could wait for.
#[tokio::test]
async fn chrome_is_asked_to_tell_of_its_windows() {
    let mut d = Desktop::new();
    d.app(BROWSER, 4_000_031, "Google Chrome");
    d.chromium.push(BROWSER.into());
    let terms = Node::new(role::DIALOG, "Terms of Service").at(540, 271, 600, 508);
    d.add(BROWSER, &p(1), ROOT_PATH, terms.state(state::ACTIVE));
    let cancel = Node::new(role::BUTTON, "Cancel").at(950, 721, 81, 38);
    d.add(BROWSER, &p(2), &p(1), cancel.actions(&["click"]));
    d.gnome_wayland(&[UNDER, (540, 271, 600, 508)]);
    d.shut = vec![BROWSER.into()];
    let desk = d.shared();
    let (ax, _server) = backend(&desk, None);
    let start = Instant::now();
    let pid = ObserveScope {
        pid: Some(4_000_031),
        ..visible()
    };
    for _ in 0..2 {
        let s = &ax.snapshot(&pid).await.unwrap()[0];
        assert!(s.elements.iter().any(|e| e.label == "Cancel"));
    }
    assert!(start.elapsed() < Duration::from_secs(1));
    assert_eq!(desk.lock().unwrap().asked, [BROWSER]);
}

/// A page that has not come all the way is empty for whoever looks, until
/// somebody asks what is in it: at a point in pixels, of which there can be
/// more than one to a unit.
#[tokio::test]
async fn a_page_that_is_still_coming_is_told_of_when_it_is_asked_about() {
    let look = async |k: f64| {
        let mut d = Desktop::new();
        browser(&mut d, k, (1200, 300), (600, 500));
        (d.asleep, d.coming) = (vec![BROWSER.into()], vec![BROWSER.into()]);
        let desk = d.shared();
        let (ax, _server) = backend(&desk, None);
        for _ in 0..2 {
            let s = &ax.snapshot(&visible()).await.unwrap()[0];
            let told = s.elements.iter().any(|e| e.label == "Go");
            assert!(told, "{k} pixels to a unit");
        }
        assert_eq!(desk.lock().unwrap().asked, [BROWSER]);
    };
    tokio::join!(look(1.0), look(1.5), look(2.0));
}

/// Chrome hears in its own time where things are in a page after that has
/// scrolled, and not at all while the page is loading. Who looks sees it
/// where it is, at the first look already, and when only one button is read.
#[tokio::test]
async fn what_has_scrolled_in_a_page_is_seen_where_it_is() {
    // Before it is asked, while the page is read, and right after that.
    for (k, hears) in [(1.0, 0), (1.0, 1), (1.0, 4), (1.0, 7), (1.5, 2), (2.0, 7)] {
        let mut d = Desktop::new();
        browser(&mut d, k, (100, 50), (1050, 880));
        let desk = d.shared();
        let px = |v: i32| (f64::from(v) * k).round() as i32;
        let scroll = |to: i32, hears: u32| {
            let mut d = desk.lock().unwrap();
            let place = (px(140), px(to), px(80), px(30));
            d.moves = vec![((BROWSER.into(), p(5)), place)];
            d.hears = hears;
        };
        let (ax, _server) = backend(&desk, None);
        let mut go = None;
        for (look, to) in [(1, 250), (2, 600), (3, 300)] {
            // The first time nobody knew what to ask.
            scroll(to, if look == 1 { hears.min(2) } else { hears });
            let s = &ax.snapshot(&visible()).await.unwrap()[0];
            let e = s.elements.iter().find(|e| e.label == "Go").unwrap();
            assert_eq!(e.frame.y, f64::from(px(to)), "look {look}, {k}, {hears}");
            go = Some(e.handle);
        }
        scroll(400, hears);
        let mut read = Vec::new();
        for _ in 0..5 {
            read.push(ax.read_live(go.unwrap()).await.unwrap().frame.y);
            tokio::time::sleep_until(tokio::time::Instant::now() + places::LAST).await;
        }
        assert_eq!(
            read.last(),
            Some(&f64::from(px(400))),
            "{k}, {hears}: {read:?}"
        );
    }
}

/// A page with things that float over it, in Chrome or in Firefox: a notice and
/// a dialog in what has no size, and a button and a field for a password in the
/// end of the page, which is below the window. `tells`: the app tells in one
/// answer what shows.
fn page_under_things(chromium: bool, tells: bool) -> Shared {
    let mut d = Desktop::new();
    browser(&mut d, 1.0, (0, 0), (1000, 800));
    if !chromium {
        d.chromium.clear();
        d.gecko.push(BROWSER.into());
    }
    if !tells {
        d.node(BROWSER, &p(4))
            .interfaces
            .retain(|i| *i != COLLECTION);
    }
    let out = |node: Node| node.without(state::SHOWING);
    let mut add = |n: u32, parent: u32, node: Node| d.add(BROWSER, &p(n), &p(parent), node);
    let section = || Node::new(role::SECTION, "");
    let button = |name, x, y| Node::new(role::BUTTON, name).at(x, y, 120, 30);
    add(10, 4, out(section()));
    add(11, 10, button("Accept cookies", 300, 700));
    add(12, 4, section().at(20, 340, 900, 100));
    add(13, 12, button("Add to cart", 40, 360));
    add(14, 4, out(section().at(20, 1900, 900, 300)));
    add(15, 14, out(button("Older orders", 40, 1950)));
    add(16, 14, out(section()));
    add(
        17,
        16,
        Node::new(role::DIALOG, "Sign in").at(300, 300, 400, 300),
    );
    let field = Node::new(role::PASSWORD_TEXT, "Password").at(320, 400, 200, 24);
    add(18, 17, field.text("hunter2"));
    add(19, 17, out(section()));
    add(20, 19, button("Log in", 320, 440));
    add(21, 14, button("Chat with us", 800, 740));
    // It says so of what is empty, too.
    add(27, 14, Node::new(role::SECTION, "Top of the page"));
    // Chrome says of what is chosen in a closed list that it shows, and that the
    // list does not.
    add(
        22,
        4,
        Node::new(role::COMBO_BOX, "Size").at(40, 410, 200, 24),
    );
    add(23, 22, out(Node::new(role::MENU, "").at(40, 410, 200, 24)));
    add(24, 23, out(section()));
    let choice = |name| Node::new(role::MENU_ITEM, name).at(40, 410, 200, 24);
    add(25, 24, choice("Large"));
    add(26, 23, choice("Any size"));
    d.shared()
}

/// What floats over a page shows, whatever it is in. It is told where a person
/// who reads the page comes by it, and a password in it is masked.
#[tokio::test]
async fn what_floats_over_a_page_is_told_wherever_it_is_in_that() {
    for chromium in [true, false] {
        let desk = page_under_things(chromium, true);
        let (ax, _server) = backend(&desk, None);
        let s = ax.snapshot(&visible()).await.unwrap().remove(0);
        let page = s.elements.iter().position(|e| e.role == Role::WebArea);
        let names: Vec<&str> = s.elements[page.unwrap()..]
            .iter()
            .map(|e| e.label.as_str())
            .filter(|n| !n.is_empty())
            .collect();
        let all = [
            "Shop",
            "Go",
            "Accept cookies",
            "Add to cart",
            "Sign in",
            "Password",
            "Log in",
            "Chat with us",
            "Size",
        ];
        assert_eq!(names, all, "{chromium}");
        let parent = |name: &str| {
            let up = find(&s, name).parent.unwrap() as usize;
            s.elements[up].label.as_str()
        };
        for (name, holder) in [
            ("Accept cookies", "Shop"),
            ("Sign in", "Shop"),
            ("Log in", "Sign in"),
            ("Chat with us", "Shop"),
        ] {
            assert_eq!(parent(name), holder, "{name}");
        }
        let hidden = ax.secure_fields(SCREEN, true).await.unwrap();
        assert!(hidden.contains(&find(&s, "Password").frame), "{hidden:?}");
    }
}

/// A password in what floats over a page is masked, also if the page does not tell
/// what shows in it.
#[tokio::test]
async fn a_password_that_floats_over_a_page_is_always_masked() {
    for (chromium, tells) in [(true, true), (true, false), (false, true), (false, false)] {
        let desk = page_under_things(chromium, tells);
        let (ax, _server) = backend(&desk, None);
        let hidden = ax.secure_fields(SCREEN, true).await.unwrap();
        let field = Rect::new(320.0, 400.0, 200.0, 24.0);
        assert!(hidden.contains(&field), "{chromium} {tells}: {hidden:?}");
    }
}

/// Of a page whose app tells what shows in it, nothing else is asked. An app that
/// does not tell is asked for each of its objects, as before.
#[tokio::test]
async fn only_what_shows_in_a_page_is_read() {
    for (tells, asked) in [(true, false), (false, true)] {
        let desk = page_under_things(true, tells);
        let (ax, _server) = backend(&desk, None);
        let below = (BROWSER.to_string(), p(14));
        desk.lock().unwrap().nodes.get_mut(&below).unwrap().broken = true;
        let s = ax.snapshot(&visible()).await.unwrap().remove(0);
        assert!(s.elements.iter().any(|e| e.label == "Add to cart"));
        let was_asked = desk.lock().unwrap().silent.contains(&below);
        assert_eq!(was_asked, asked, "{tells}");
    }
}

/// A page in which something always moves is read only so often.
#[tokio::test]
async fn a_page_that_never_rests_is_seen_all_the_same() {
    let mut d = Desktop::new();
    browser(&mut d, 1.0, (100, 50), (1050, 880));
    d.restless = Some(((BROWSER.into(), p(5)), 0));
    let desk = d.shared();
    let (ax, _server) = backend(&desk, None);
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    assert!(s.elements.iter().any(|e| e.label == "Go"));
    let times = desk.lock().unwrap().restless.as_ref().unwrap().1;
    assert_eq!(times, 2 * places::WALKS - 1);
}

/// A password field in a page of Chrome is masked, though nobody has looked
/// at that before. Where Chrome was told to keep its pages to itself, all of
/// its window is.
#[tokio::test]
async fn a_page_that_nobody_has_asked_for_hides_no_password_field() {
    let desk = |tells: bool| {
        let mut d = Desktop::new();
        browser(&mut d, 1.0, (100, 100), (1050, 800));
        let field = Node::new(role::PASSWORD_TEXT, "Password").at(300, 400, 200, 24);
        d.add(BROWSER, &p(9), &p(4), field.text("hunter2"));
        match tells {
            true => (d.asleep, d.late) = (vec![BROWSER.into()], 1),
            false => d.node(BROWSER, &p(1)).children.clear(),
        }
        d.shared()
    };
    let field = Rect::new(300.0, 400.0, 200.0, 24.0);
    let window = Rect::new(100.0, 100.0, 1050.0, 800.0);
    for (tells, masked) in [(true, field), (false, window)] {
        let desk = desk(tells);
        let (ax, _server) = backend(&desk, None);
        assert_eq!(ax.secure_fields(SCREEN, true).await.unwrap(), [masked]);
        // And none is taken where it is not known where that is.
        assert!(ax.secure_fields(SCREEN, false).await.is_err());
        assert!(desk.lock().unwrap().texts_read.is_empty());
    }
}

/// Firefox asks a page where everything in it is once somebody wants to know
/// that, and answers with nothing until it has heard. The first look at it has
/// the places all the same, and so has the mask of a password field.
#[tokio::test]
async fn the_first_look_at_firefox_knows_where_everything_is() {
    for unheard in [0, 1, 3] {
        let desk = desktop();
        {
            let mut d = desk.lock().unwrap();
            d.gecko.push(APP.into());
            let page = Node::new(role::DOCUMENT_WEB, "Courses").at(100, 130, 400, 270);
            d.add(APP, &p(41), &p(2), page.with(COLLECTION));
            let button = Node::new(role::BUTTON, "Next").at(180, 200, 80, 30);
            d.add(APP, &p(42), &p(41), button);
            let field = Node::new(role::PASSWORD_TEXT, "Password").at(180, 300, 200, 24);
            d.add(APP, &p(43), &p(41), field.text("hunter2"));
        }
        let (ax, _server) = backend(&desk, None);
        desk.lock().unwrap().unheard = unheard;
        let s = ax.snapshot(&visible()).await.unwrap().remove(0);
        for (label, place) in [
            ("Courses", Rect::new(100.0, 130.0, 400.0, 270.0)),
            ("Next", Rect::new(180.0, 200.0, 80.0, 30.0)),
        ] {
            assert_eq!(find(&s, label).frame, place, "{label}, {unheard}");
        }
        desk.lock().unwrap().unheard = unheard;
        let field = Rect::new(180.0, 300.0, 200.0, 24.0);
        let hidden = ax.secure_fields(SCREEN, true).await.unwrap();
        assert!(hidden.contains(&field), "{unheard}: {hidden:?}");
    }
}

/// What is in a page says which one, for the firewall: a Return in a chat
/// sends. The page of an advertisement in it does not count, and the buttons
/// around it are in none.
#[tokio::test]
async fn what_is_in_a_page_says_which_one() {
    let mut d = Desktop::new();
    browser(&mut d, 1.0, (0, 0), (1050, 880));
    let mut advert = Node::new(role::DOCUMENT_WEB, "Advert").with(DOCUMENT);
    let address = |n: &mut Node, url: &str| n.attributes.insert("DocURL".into(), url.into());
    address(&mut advert, "https://adverts.example/");
    d.add(BROWSER, &p(8), &p(4), advert.at(40, 500, 300, 200));
    let field = Node::new(role::ENTRY, "Your mail").at(50, 510, 200, 24);
    d.add(BROWSER, &p(9), &p(8), field.text("").state(state::FOCUSED));
    d.node(BROWSER, &p(4)).interfaces.push(DOCUMENT);
    address(d.node(BROWSER, &p(4)), "https://chat.example/dana");
    // Another window is behind this one, and listed before it.
    let behind = Node::new(role::FRAME, "Mail").at(0, 0, 1050, 880);
    d.add(BROWSER, &p(30), ROOT_PATH, behind);
    let mut mail = Node::new(role::DOCUMENT_WEB, "Mail").with(DOCUMENT);
    address(&mut mail, "https://mail.example/");
    d.add(BROWSER, &p(31), &p(30), mail.at(10, 153, 1030, 700));
    d.node(BROWSER, ROOT_PATH).children.reverse();
    let desk = d.shared();
    let (ax, _server) = backend(&desk, None);
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let dana = Some("https://chat.example/dana");
    assert_eq!(s.app.url.as_deref(), dana);
    let page_of = async |label: &str| {
        let live = ax.read_live(find(s, label).handle).await.unwrap();
        live.app.url
    };
    for (label, page) in [("Go", dana), ("Your mail", dana), ("Reload", None)] {
        assert_eq!(page_of(label).await.as_deref(), page, "{label}");
    }
    // A dialog in front has no page. It is over one of these windows, and
    // nobody knows over which, until there is but one.
    let mut dialog = Node::new(role::DIALOG, "Open file").at(200, 200, 400, 300);
    dialog = dialog.state(state::ACTIVE);
    {
        let mut d = desk.lock().unwrap();
        d.node(BROWSER, &p(1))
            .states
            .retain(|s| *s != state::ACTIVE);
        d.add(BROWSER, &p(40), ROOT_PATH, dialog);
    }
    for (closes, page) in [(None, None), (Some(p(30)), dana)] {
        {
            let there = |c: &(String, String)| Some(&c.1) != closes.as_ref();
            let mut d = desk.lock().unwrap();
            d.node(BROWSER, ROOT_PATH).children.retain(there);
        }
        let s = &ax.snapshot(&visible()).await.unwrap()[0];
        assert_eq!(s.app.url.as_deref(), page, "{closes:?}");
    }
    {
        let mut d = desk.lock().unwrap();
        let children = &mut d.node(BROWSER, ROOT_PATH).children;
        children.retain(|c| c.1 != p(40));
        d.node(BROWSER, &p(1)).states.push(state::ACTIVE);
    }
    // The next chat, in the same page.
    let robin = "https://chat.example/robin";
    address(desk.lock().unwrap().node(BROWSER, &p(4)), robin);
    assert_eq!(page_of("Go").await.as_deref(), Some(robin));
    let has_the_keys = ax.focused().await.unwrap().unwrap();
    assert_eq!(has_the_keys.label, "Your mail");
    assert_eq!(has_the_keys.app.url.as_deref(), Some(robin));
}

/// An app made with Chromium shows a page of the web in its own. And while a
/// browser does not answer, nobody knows which page it is: that is no reason to
/// take it for none.
#[tokio::test]
async fn a_page_in_an_app_counts_and_one_that_is_not_told_is_an_error() {
    let mut d = Desktop::new();
    browser(&mut d, 1.0, (0, 0), (1050, 880));
    let address = |n: &mut Node, url: &str| n.attributes.insert("URI".into(), url.into());
    d.node(BROWSER, &p(4)).interfaces.push(DOCUMENT);
    address(d.node(BROWSER, &p(4)), "file:///opt/Chat/index.html");
    let mut chat = Node::new(role::DOCUMENT_WEB, "Chat").with(DOCUMENT);
    address(&mut chat, "https://web.whatsapp.com/");
    d.add(BROWSER, &p(8), &p(4), chat.at(40, 500, 300, 200));
    let field = Node::new(role::ENTRY, "Message").at(50, 510, 200, 24);
    d.add(BROWSER, &p(9), &p(8), field.text(""));
    let desk = d.shared();
    let (ax, _server) = backend(&desk, None);
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let chat = Some("https://web.whatsapp.com/");
    assert_eq!(s.app.url.as_deref(), chat);
    let own = Some("file:///opt/Chat/index.html");
    for (label, page) in [("Message", chat), ("Go", own), ("Reload", None)] {
        let live = ax.read_live(find(s, label).handle).await.unwrap();
        assert_eq!(live.app.url.as_deref(), page, "{label}");
    }
    for silent in [8, 4] {
        // A look at another element, whose page is not known yet.
        let (ax, _server) = backend(&desk, None);
        let s = &ax.snapshot(&visible()).await.unwrap()[0];
        let message = find(s, "Message").handle;
        desk.lock().unwrap().node(BROWSER, &p(silent)).broken = true;
        let live = ax.read_live(message).await;
        assert!(
            matches!(live, Err(PlatformError::Timeout(_))),
            "{silent}: {live:?}"
        );
        desk.lock().unwrap().node(BROWSER, &p(silent)).broken = false;
        // Nor is the page that it was in.
        ax.read_live(message).await.unwrap();
        desk.lock().unwrap().node(BROWSER, &p(8)).broken = true;
        let live = ax.read_live(message).await;
        assert!(matches!(live, Err(PlatformError::Timeout(_))), "{live:?}");
        desk.lock().unwrap().node(BROWSER, &p(8)).broken = false;
    }
}

/// Chromium counts in the units of apps, and in a page in pixels.
#[tokio::test]
async fn a_page_of_chromium_is_where_it_is_on_a_scaled_screen() {
    for k in [1.0, 1.25, 1.5, 2.0] {
        let mut d = Desktop::new();
        browser(&mut d, k, (0, 0), (1050, 880));
        d.gnome_wayland(&[UNDER, SHOP]);
        let desk = d.shared();
        let (ax, _server) = backend(&desk, None);
        // The page itself. It is what Chrome answers for the next point,
        // too, before it has looked there.
        for slow in [0, 3, 100] {
            assert_eq!(hit(&ax, 1000.0, 900.0).await, Ok(Some("Shop".into())));
            desk.lock().unwrap().slow = slow;
            let there = hit(&ax, 520.0, 440.0).await;
            assert_eq!(there, Ok(Some("Go".into())), "{k}, {slow}");
            desk.lock().unwrap().slow = 0;
        }
        let s = &ax.snapshot(&visible()).await.unwrap()[0];
        assert!(ax.sees_places().await.unwrap());
        for (label, at) in [
            ("Go", Rect::new(507.0, 425.0, 80.0, 30.0)),
            ("Reload", Rect::new(557.0, 185.0, 28.0, 28.0)),
        ] {
            let e = find(s, label);
            assert!(e.frame.approx_eq(&at, 1.0), "{label} at {k}: {:?}", e.frame);
            let (is, told) = placed(&ax, e.handle).await;
            assert!(told && is.approx_eq(&at, 1.0), "{label} at {k}: {is:?}");
            let Point { x, y } = at.center();
            assert_eq!(hit(&ax, x, y).await, Ok(Some(label.into())), "{k}");
        }
    }
}

/// The developer tools take a part of a page's place, and two pages side by
/// side have a frame. What does not tell how it counts does as the others.
#[tokio::test]
async fn pages_that_do_not_fill_their_panel_are_placed_if_one_tells() {
    let mut d = Desktop::new();
    browser(&mut d, 2.0, (0, 0), (1050, 880));
    let mut add = |n: u32, parent: &str, node: Node| d.add(BROWSER, &p(n), parent, node);
    let button = |name| Node::new(role::BUTTON, name).actions(&["click"]);
    let page = |name| Node::new(role::DOCUMENT_WEB, name);
    add(8, &p(3), page("DevTools").at(20, 306, 2060, 1428));
    add(9, &p(8), button("Clear").at(1100, 400, 60, 40));
    // Out of the window, for one who takes the pixels for units.
    add(10, &p(1), Node::new(role::PANEL, "").at(740, 153, 300, 714));
    add(11, &p(10), page("Reading list").at(1490, 316, 580, 1408));
    add(12, &p(11), button("First").at(1500, 400, 200, 60));
    d.node(BROWSER, &p(4)).extents = (20, 306, 1000, 1428);
    // The page is drawn over the tools.
    d.node(BROWSER, &p(3)).children.reverse();
    d.gnome_wayland(&[UNDER, SHOP]);
    let desk = d.shared();
    let (ax, _server) = backend(&desk, None);
    let all = [
        ("Go", Rect::new(507.0, 425.0, 80.0, 30.0)),
        ("Clear", Rect::new(1017.0, 325.0, 30.0, 20.0)),
        ("First", Rect::new(1217.0, 325.0, 100.0, 30.0)),
    ];
    let check = async || {
        let s = &ax.snapshot(&visible()).await.unwrap()[0];
        for (label, at) in all {
            assert_eq!(find(s, label).frame, at);
            assert_eq!(placed(&ax, find(s, label).handle).await, (at, true));
            let Point { x, y } = at.center();
            assert_eq!(hit(&ax, x, y).await, Ok(Some(label.into())));
        }
    };
    check().await;
    // As the developer tools show a phone: small, and somewhere.
    let set = |n, at| desk.lock().unwrap().node(BROWSER, &p(n)).extents = at;
    set(4, (60, 340, 700, 600));
    check().await;

    // Now no page tells.
    set(8, (60, 340, 1300, 600));
    set(11, (1490, 390, 300, 600));
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    assert!(!ax.sees_places().await.unwrap());
    let go = find(s, "Go").handle;
    assert!(!placed(&ax, go).await.1);
    assert_eq!(hit(&ax, 520.0, 440.0).await, Err(()));
    let reload = Rect::new(557.0, 185.0, 28.0, 28.0);
    assert_eq!(placed(&ax, find(s, "Reload").handle).await, (reload, true));
    assert_eq!(hit(&ax, 570.0, 200.0).await, Ok(Some("Reload".into())));
    // It can still be pressed.
    ax.perform(go, ElementOp::Press).await.unwrap();
    assert_eq!(
        desk.lock().unwrap().log,
        [format!("DoAction {} click", p(5))]
    );
}

/// Chrome's find bar has a corner of its own, that "in the window" counts
/// from. While one types in it, Chrome tells of nothing else.
#[tokio::test]
async fn chromes_find_bar_is_where_it_is_over_the_page() {
    let mut d = Desktop::new();
    browser(&mut d, 2.0, (0, 0), (1050, 880));
    let mut add = |n: u32, parent: &str, node: Node| d.add(BROWSER, &p(n), parent, node);
    let bar = Node::new(role::FRAME, "Find in page").at(484, 82, 487, 86);
    add(20, &p(1), bar.from(484, 82));
    let next = Node::new(role::BUTTON, "Next").at(871, 98, 32, 38);
    add(21, &p(20), next.from(484, 82).actions(&["click"]));
    d.gnome_wayland(&[UNDER, SHOP]);
    let desk = d.shared();
    let (ax, _server) = backend(&desk, None);
    let next = Rect::new(1338.0, 223.0, 32.0, 38.0);
    for alone in [false, true] {
        if alone {
            let mut d = desk.lock().unwrap();
            d.node(BROWSER, &p(1)).children.retain(|c| c.1 == p(20));
        }
        let s = &ax.snapshot(&visible()).await.unwrap()[0];
        let e = find(s, "Next");
        assert_eq!((e.frame, alone), (next, s.elements.len() == 4));
        assert_eq!(placed(&ax, e.handle).await, (next, true));
        assert_eq!(hit(&ax, 1350.0, 240.0).await, Ok(Some("Next".into())));
    }
}

/// A list box in Chrome's page, with its list open. There are three things
/// in it, and one has to scroll to the last. Chrome says that they are below
/// the box, and that those below the page do not show.
fn open_list(d: &mut Desktop, k: f64) {
    let px = |v: i32| (f64::from(v) * k) as i32;
    let at = |n: Node, l: i32, t: i32, w: i32, h: i32| n.at(px(l), px(t), px(w), px(h));
    let of = Node::new(role::COMBO_BOX, "Fruit").state(state::EXPANDED);
    let of = at(of, 60, 800, 72, 20).actions(&["open", "showContextMenu"]);
    d.add(BROWSER, &p(20), &p(4), of);
    let list = Node::new(role::MENU, "");
    d.add(BROWSER, &p(21), &p(20), at(list, 60, 800, 72, 5));
    for (n, name, top) in [(22, "Pear", 820), (23, "Plum", 844), (24, "Quince", 1084)] {
        let mut item = Node::new(role::MENU_ITEM, name).actions(&["select", "showContextMenu"]);
        if n > 22 {
            item = item.without(state::SHOWING);
        }
        d.add(BROWSER, &p(n), &p(21), at(item, 61, top, 55, 24));
    }
}

/// A closed list in a page: Chrome gives a character for what is in it as its
/// text, Firefox no text at all. Newer ones of that have nothing in it, and an
/// attribute for what is chosen. One that a page made by itself has a text,
/// GTK 3's boxes tell by themselves, and Qt's are called by it: what opens below
/// that may have the choice from when it was last open.
#[tokio::test]
async fn a_closed_list_says_what_is_chosen_in_it() {
    let mut d = Desktop::new();
    browser(&mut d, 1.0, (0, 0), (1050, 880));
    let mut add = |n: u32, parent: u32, node: Node| d.add(BROWSER, &p(n), &p(parent), node);
    let of = |n: i32, name: &str| {
        let mut list = Node::new(role::COMBO_BOX, name).at(60, 300 + n, 200, 9);
        if !name.starts_with("Font") {
            list.attributes.insert("tag".into(), "select".into());
        }
        list
    };
    let object = "\u{fffc}";
    add(20, 4, of(20, "Education").text(object));
    add(30, 4, of(30, "Degree"));
    add(40, 4, of(40, "Nothing chosen").text(object));
    let made = of(50, "Shift").text("Please choose");
    add(50, 4, made.with(SELECTION));
    add(60, 4, of(60, "Plum tree").with(SELECTION));
    add(70, 4, of(70, "Plum"));
    add(80, 4, of(80, "City").text(""));
    add(90, 4, of(90, "Font"));
    for (n, name, chosen) in [(100, "Sort by", "Price"), (110, "Size", "")] {
        let mut list = of(n, name);
        list.attributes.insert("valuetext".into(), chosen.into());
        add(n as u32, 4, list);
    }
    for (list, chosen) in [
        (90, "Fig"),
        (20, "Pear"),
        (30, "Plum"),
        (40, ""),
        (60, "Plum"),
        (70, "Plum"),
    ] {
        let own = list == 60;
        if !own {
            add(list + 1, list, Node::new(role::MENU, "").with(SELECTION));
        }
        for (i, name) in ["Fig", "Pear", "Plum"].into_iter().enumerate() {
            let mut entry = Node::new(role::MENU_ITEM, name).without(state::SHOWING);
            if name == chosen {
                entry = entry.state(state::SELECTED);
            }
            let on = if own { list } else { list + 1 };
            add(list + 2 + i as u32, on, entry);
        }
    }
    let (ax, _server) = backend(&d.shared(), None);
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    for (label, value) in [
        ("Education", Some("Pear")),
        ("Degree", Some("Plum")),
        ("Nothing chosen", None),
        ("Shift", Some("Please choose")),
        ("Plum tree", Some("Plum")),
        ("Plum", None),
        ("City", Some("")),
        ("Font", None),
        ("Sort by", Some("Price")),
        ("Size", None),
    ] {
        let e = find(s, label);
        assert_eq!(e.value.as_deref(), value, "{label}");
        let live = ax.read_live(e.handle).await.unwrap();
        assert_eq!(live.value.as_deref(), value, "{label}");
    }
}

/// The fields of a date in Chromium's pages have a number and an empty text.
/// A box for numbers that a person can write in is empty then.
#[tokio::test]
async fn the_parts_of_a_date_tell_their_numbers() {
    let mut d = Desktop::new();
    browser(&mut d, 1.0, (0, 0), (1050, 880));
    let mut add = |n: u32, parent: u32, node: Node| d.add(BROWSER, &p(n), &p(parent), node);
    let number = |x: i32, name: &str, value: f64| {
        let node = Node::new(role::SPIN_BUTTON, name).at(x, 300, 40, 20);
        Node { value, ..node }.text("").with(VALUE)
    };
    let date = Node::new(role::DATE_EDITOR, "Start").at(60, 300, 200, 20);
    add(20, 4, date);
    add(21, 20, number(60, "Month Start", 1.0));
    add(22, 20, number(100, "Year Start", 2027.0));
    let hours = number(300, "Hours", 0.0).state(state::EDITABLE);
    add(23, 4, hours);
    let (ax, _server) = backend(&d.shared(), None);
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    assert_eq!(find(s, "Start").role, Role::Other("date_field".into()));
    for (label, value) in [("Month Start", "1"), ("Year Start", "2027"), ("Hours", "")] {
        let e = find(s, label);
        assert_eq!(e.role, Role::TextField, "{label}");
        assert_eq!(e.value.as_deref(), Some(value), "{label}");
    }
}

/// An open list has a window of its own. That is above its box if there is
/// no room below, and Chrome says nothing of it.
#[tokio::test]
async fn what_is_in_an_open_list_has_a_place_if_the_list_is_where_it_is_told_to_be() {
    let check = async |ax: &LinuxAccessibility, below: bool, first: Rect| {
        let s = &ax.snapshot(&visible()).await.unwrap()[0];
        for (i, label) in ["Pear", "Plum", "Quince"].into_iter().enumerate() {
            let e = find(s, label);
            let (at, told) = placed(ax, e.handle).await;
            assert_eq!(told, below && label != "Quince", "{label}: {at:?}");
            // One without a place has not moved either.
            assert_eq!(e.frame, at, "{label}");
            if told {
                let down = i as f64 * first.h;
                assert_eq!(at, Rect::new(first.x, first.y + down, first.w, first.h));
            }
        }
        find(s, "Pear").handle
    };
    for below in [true, false] {
        // Wayland, at 200%.
        let mut d = Desktop::new();
        browser(&mut d, 2.0, (0, 0), (1050, 880));
        open_list(&mut d, 2.0);
        d.gnome_wayland(&[UNDER, SHOP, (527, if below { 944 } else { 828 }, 72, 97)]);
        let desk = d.shared();
        let (ax, _server) = backend(&desk, None);
        let pear = check(&ax, below, Rect::new(528.0, 945.0, 55.0, 24.0)).await;
        // The list, and a part of the page.
        assert_eq!(hit(&ax, 550.0, 850.0).await.is_err(), !below);
        assert_eq!(hit(&ax, 550.0, 960.0).await.is_err(), below);
        assert_eq!(hit(&ax, 520.0, 440.0).await, Ok(Some("Go".into())));

        // It can be chosen in any case, and the list is closed then. One
        // that is closed stays so.
        ax.perform(pear, ElementOp::Press).await.unwrap();
        ax.perform(pear, ElementOp::Press).await.unwrap();
        let select = format!("DoAction {} select", p(22));
        let open = format!("DoAction {} open", p(20));
        let log = desk.lock().unwrap().log.clone();
        assert_eq!(log, [select.clone(), open, select]);

        // X11, also at 100%.
        for k in [1.0, 2.0] {
            let mut d = Desktop::new();
            browser(&mut d, k, (0, 0), (1050, 880));
            open_list(&mut d, k);
            let on = |x: f64, y: f64, w: f64, h: f64| Rect::new(x * k, y * k, w * k, h * k);
            let window = |id, frame, popup| Window {
                id,
                pid: Some(4_000_031),
                frame,
                outer: frame,
                shown: true,
                popup,
                ..Window::default()
            };
            let list = on(60.0, if below { 819.0 } else { 703.0 }, 72.0, 97.0);
            let windows = vec![
                window(1, on(0.0, 0.0, 1050.0, 880.0), false),
                window(2, list, true),
            ];
            let screen = Screen {
                scale: k,
                ..Screen::with(windows)
            };
            let (ax, _server) = backend_on(&d.shared(), None, Some(Arc::new(screen)));
            check(&ax, below, on(61.0, 820.0, 55.0, 24.0)).await;
        }
    }
}

/// On an X11 screen that is scaled, all but GTK 4 and Chromium's pages count
/// in units of so many pixels. (Measured with GNOME at 200%.)
#[tokio::test]
async fn on_a_scaled_x11_screen_apps_do_not_count_in_pixels() {
    let window = |id: u32, pid: u32, outer: Rect, shadow: f64| Window {
        id,
        pid: Some(pid),
        frame: Rect::new(
            outer.x + shadow,
            outer.y + shadow,
            outer.w - 2.0 * shadow,
            outer.h - 2.0 * shadow,
        ),
        outer,
        shown: true,
        ..Window::default()
    };
    let gedit = window(1, 4_000_030, Rect::new(80.0, 18.0, 1904.0, 1598.0), 52.0);
    let chrome = window(2, 4_000_031, Rect::new(1440.0, 64.0, 1440.0, 1736.0), 0.0);
    let desk = |front: &str| {
        let mut d = Desktop::new();
        d.app(EDITOR, 4_000_030, "gedit");
        let mut add = |n: u32, parent: &str, node: Node| d.add(EDITOR, &p(n), parent, node);
        add(
            1,
            ROOT_PATH,
            Node::new(role::FRAME, "Notes").at(40, 9, 952, 799),
        );
        let save = Node::new(role::BUTTON, "Save").at(726, 32, 65, 46);
        add(2, &p(1), save.actions(&["click"]));
        let secret = Node::new(role::PASSWORD_TEXT, "Password").at(100, 200, 300, 40);
        add(3, &p(1), secret.text("hunter2").state(state::FOCUSED));
        browser(&mut d, 2.0, (720, 32), (720, 868));
        d.node(BROWSER, &p(1))
            .states
            .retain(|s| *s != state::ACTIVE);
        d.node(front, &p(1)).states.push(state::ACTIVE);
        d.shared()
    };
    let on = |windows: &[Window], scale: f64| {
        Some(Arc::new(Screen {
            scale,
            ..Screen::with(windows.to_vec())
        }) as Arc<dyn Windows>)
    };
    let both = [gedit, chrome];
    let save = Rect::new(1452.0, 64.0, 130.0, 92.0);
    let secret = Rect::new(200.0, 400.0, 600.0, 80.0);
    let all = Rect::new(0.0, 0.0, 2880.0, 1800.0);

    let (ax, _server) = backend_on(&desk(EDITOR), None, on(&both, 2.0));
    // Before any snapshot, too.
    let field = ax.focused().await.unwrap().unwrap();
    assert_eq!((field.frame, field.placed), (secret, true));
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    assert_eq!(find(s, "Save").frame, save);
    assert_eq!(placed(&ax, find(s, "Save").handle).await, (save, true));
    assert_eq!(hit(&ax, 1500.0, 100.0).await, Ok(Some("Save".into())));
    // Where the app says that it is.
    assert_eq!(hit(&ax, 750.0, 50.0).await, Ok(Some("Notes".into())));
    assert_eq!(ax.secure_fields(all, true).await.unwrap(), [secret]);

    let (ax, _server) = backend_on(&desk(BROWSER), None, on(&both, 2.0));
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    for (label, at) in [
        ("Go", Rect::new(1520.0, 664.0, 160.0, 60.0)),
        ("Reload", Rect::new(1620.0, 184.0, 56.0, 56.0)),
    ] {
        let e = find(s, label);
        assert_eq!(e.frame, at);
        assert_eq!(placed(&ax, e.handle).await, (at, true));
        let Point { x, y } = at.center();
        assert_eq!(hit(&ax, x, y).await, Ok(Some(label.into())));
    }

    // What says something else of its window (as Qt 6.4 does there) is not
    // where it says: that is not a place to click at, nor all to mask.
    let mut other = both.clone();
    other[0].outer.w += 90.0;
    other[0].frame.w += 90.0;
    let (ax, _server) = backend_on(&desk(EDITOR), None, on(&other, 2.0));
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let handle = find(s, "Save").handle;
    assert!(!placed(&ax, handle).await.1);
    assert_eq!(hit(&ax, 1500.0, 100.0).await, Err(()));
    assert!(ax.secure_fields(all, true).await.is_err());
    ax.perform(handle, ElementOp::Press).await.unwrap();
    // On a screen that is not scaled it is believed.
    let (ax, _server) = backend_on(&desk(EDITOR), None, on(&other, 1.0));
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let as_told = Rect::new(726.0, 32.0, 65.0, 46.0);
    assert_eq!(placed(&ax, find(s, "Save").handle).await, (as_told, true));
    assert_eq!(hit(&ax, 750.0, 50.0).await, Ok(Some("Save".into())));
}

/// While a menu of GTK 3's menu bar is open on Wayland, no window says that
/// it is active, and none is told for the menu. What GTK says of places in
/// it is wrong: it can be pressed, and not clicked.
#[tokio::test]
async fn a_window_with_an_open_menu_is_in_front_on_wayland() {
    let mut d = Desktop::new();
    d.app(":1.29", 4_000_029, "another");
    let other = Node::new(role::FRAME, "Other").at(0, 0, 500, 300);
    d.add(":1.29", &p(1), ROOT_PATH, other);
    d.app(EDITOR, 4_000_030, "gimp");
    let mut add = |n: u32, parent: &str, node: Node| d.add(EDITOR, &p(n), parent, node);
    let frame = Node::new(role::FRAME, "Drawing").at(0, 0, 652, 489);
    add(1, ROOT_PATH, frame.state(state::ACTIVE));
    let bar = Node::new(role::MENU_BAR, "").at(26, 60, 600, 25);
    add(2, &p(1), bar);
    let title = Node::new(role::MENU, "File").at(26, 60, 40, 25);
    add(3, &p(2), title.actions(&["click"]));
    let closed = |n| Node::new(role::MENU_ITEM, n).without(state::SHOWING);
    let print = closed("Print").at(7, 56, 150, 25).from(0, 25);
    add(4, &p(3), print.actions(&["click"]));
    let window = (190, 159, 652, 489);
    d.gnome_wayland(&[UNDER, window]);
    let desk = d.shared();
    let (ax, _server) = backend(&desk, None);
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let file = (Rect::new(216.0, 219.0, 40.0, 25.0), true);
    assert_eq!(placed(&ax, find(s, "File").handle).await, file);
    assert!(s.elements.iter().all(|e| e.label != "Print"));

    let open = |active: bool| {
        let mut d = desk.lock().unwrap();
        let window = d.node(EDITOR, &p(1));
        window.states.retain(|s| *s != state::ACTIVE);
        if active {
            window.states.push(state::ACTIVE);
        }
        let item = d.node(EDITOR, &p(4));
        item.states.retain(|s| *s != state::SHOWING);
        item.states.push(state::SHOWING);
        d.draw(&[UNDER, (190, 159, 652, 489), (209, 238, 164, 114)]);
    };
    // Active: as it is for a moment while the menu opens.
    for active in [false, true] {
        open(active);
        assert_eq!(ax.frontmost().await.unwrap().name, "gimp");
        let s = &ax.snapshot(&visible()).await.unwrap()[0];
        assert_eq!(s.app.window_title.as_deref(), Some("Drawing"));
        let print = find(s, "Print").handle;
        assert!(!placed(&ax, print).await.1, "active: {active}");
        assert_eq!(hit(&ax, 230.0, 280.0).await, Err(()), "active: {active}");
        ax.perform(print, ElementOp::Press).await.unwrap();
        // The title is where it was, whether that is told or not.
        let (at, told) = placed(&ax, find(s, "File").handle).await;
        assert_eq!((at.w, told), (40.0, active));
    }
    assert_eq!(desk.lock().unwrap().log.len(), 2);

    // Nothing is in front: a window that no app tells of may be.
    for (n, state) in [(1, state::ACTIVE), (4, state::SHOWING)] {
        let mut d = desk.lock().unwrap();
        d.node(EDITOR, &p(n)).states.retain(|s| *s != state);
    }
    let err = ax.snapshot(&visible()).await.unwrap_err();
    assert!(matches!(err, PlatformError::NotFound(_)), "{err:?}");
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

/// GTK and Qt tell an app when the focus moves, and some read a field only
/// then. In a GTK 4 app only a click moves it.
#[tokio::test]
async fn a_field_may_have_to_be_left_before_its_app_reads_it() {
    for (toolkit, reads, focuses) in [
        ("GTK 3", true, true),
        ("GTK 4", true, false),
        ("a page", false, true),
    ] {
        let desk = desktop();
        {
            let mut d = desk.lock().unwrap();
            d.app(CALCULATOR, CALCULATOR_PID, "Calendar");
            match toolkit {
                "GTK 4" => d.gtk4.push(CALCULATOR.into()),
                "a page" => d.chromium.push(CALCULATOR.into()),
                _ => {}
            }
            let window = Node::new(role::FRAME, "Calendar").at(0, 0, 360, 400);
            d.add(CALCULATOR, &p(1), ROOT_PATH, window);
            let date = Node::new(role::ENTRY, "Date").at(20, 60, 200, 24);
            let date = date.text("12/26/26").with(EDITABLE_TEXT);
            d.add(CALCULATOR, &p(2), &p(1), date);
        }
        let (ax, _server) = backend(&desk, None);
        let scope = ObserveScope {
            pid: Some(CALCULATOR_PID as i32),
            ..visible()
        };
        let date = find(&ax.snapshot(&scope).await.unwrap()[0], "Date").handle;
        let read = ax.reads_on_leaving(date).await.unwrap();
        assert_eq!(read, reads, "{toolkit}");
        let offers = ax.offers(date, &ElementOp::Focus).await.unwrap();
        assert_eq!(offers, focuses, "{toolkit}");
    }
}

/// A browser goes more than twice as far for a click of the wheel as most
/// apps. Scrolled as they are, it would pass over some of a page.
#[tokio::test]
async fn a_browser_tells_how_far_its_wheel_goes() {
    for (app, far) in [
        ("GTK 3", None),
        ("Chromium", Some(120.0)),
        ("Firefox", Some(114.0)),
    ] {
        let (d, _windows) = calculator();
        let desk = d.shared();
        {
            let mut d = desk.lock().unwrap();
            match app {
                "Chromium" => d.chromium.push(CALCULATOR.into()),
                "Firefox" => d.gecko.push(CALCULATOR.into()),
                _ => {}
            }
        }
        let (ax, _server) = backend(&desk, None);
        let scope = ObserveScope {
            pid: Some(CALCULATOR_PID as i32),
            ..visible()
        };
        let seen = ax.snapshot(&scope).await.unwrap();
        let goes = ax.wheel_goes(seen[0].elements[0].handle).await.unwrap();
        assert_eq!(goes, far, "{app}");
    }
}

/// A browser brings into view what is out of it, or to the middle of its page,
/// where nothing that stays at an edge lies over it. No other app does.
#[tokio::test]
async fn only_a_browser_brings_something_into_view() {
    for (app, does) in [
        ("Firefox", true),
        ("Chromium", true),
        ("GTK 3", false),
        ("GTK 4", false),
    ] {
        let desk = desktop();
        {
            let mut d = desk.lock().unwrap();
            let page = Node::new(role::DOCUMENT_WEB, "Courses").at(100, 130, 400, 270);
            d.add(APP, &p(41), &p(2), page);
            let button = |label, x| Node::new(role::BUTTON, label).at(x, 200, 80, 30);
            d.add(APP, &p(42), &p(41), button("Next", 180));
            d.add(APP, &p(43), &p(41), button("Far right", 300));
            match app {
                "Firefox" => d.gecko.push(APP.into()),
                "Chromium" => d.chromium.push(APP.into()),
                "GTK 4" => d.gtk4.push(APP.into()),
                _ => {}
            }
        }
        let (ax, _server) = backend(&desk, None);
        ax.snapshot(&visible()).await.unwrap();
        {
            let mut d = desk.lock().unwrap();
            d.node(APP, &p(42)).extents = (180, 900, 80, 30);
            d.node(APP, &p(43)).extents = (900, 900, 80, 30);
        }
        let of = |n: u32| NativeHandle(ObjRef::new(APP, p(n)).identity());
        for (n, clear, wants) in [
            (42, false, Some(format!("ScrollTo {} 6", p(42)))),
            (42, true, Some(format!("ScrollToPoint {} 180 250", p(42)))),
            (43, true, Some(format!("ScrollToPoint {} 260 250", p(43)))),
            // That is not in the page.
            (7, true, None),
        ] {
            let did = ax.bring_into_view(of(n), clear).await.unwrap();
            let wants = wants.filter(|_| does);
            assert_eq!(did, wants.is_some(), "{app}: {n}, {clear}");
            let log = std::mem::take(&mut desk.lock().unwrap().log);
            assert_eq!(log, Vec::from_iter(wants), "{app}");
        }
    }
}

/// Firefox lists an action only where a button hears the click itself. Many
/// pages hear it further out, and it presses such a one all the same. The entry
/// of a list may have a link in its middle: that is left to the pointer.
#[tokio::test]
async fn firefox_presses_what_lists_no_action() {
    let (one, none): (&[&str], &[&str]) = (&[UNLISTED], &[]);
    for (firefox, role, actions, offers, does) in [
        (true, role::RADIO_BUTTON, one, true, true),
        (true, role::BUTTON, one, true, true),
        (true, role::LINK, one, true, true),
        (true, role::LIST_ITEM, one, false, false),
        (false, role::RADIO_BUTTON, one, false, false),
        // It says that it did not: then the pointer does it.
        (true, role::RADIO_BUTTON, none, true, false),
    ] {
        let desk = desktop();
        {
            let mut d = desk.lock().unwrap();
            let node = Node::new(role, "Thin crust").at(180, 400, 80, 30);
            d.add(APP, &p(41), &p(2), node.actions(actions));
            if firefox {
                d.gecko.push(APP.into());
            }
        }
        let (ax, _server) = backend(&desk, None);
        let s = ax.snapshot(&visible()).await.unwrap().remove(0);
        let crust = find(&s, "Thin crust").handle;
        let case = format!("{firefox}, {role}, {actions:?}");
        let offered = ax.offers(crust, &ElementOp::Press).await.unwrap();
        assert_eq!(offered, offers, "{case}");
        match ax.perform(crust, ElementOp::Press).await {
            Ok(()) => assert!(does, "{case}"),
            Err(PlatformError::Unsupported(_)) => assert!(!does, "{case}"),
            Err(e) => panic!("{case}: {e:?}"),
        }
        let pressed = format!("DoAction {} {UNLISTED}", p(41));
        assert_eq!(
            desk.lock().unwrap().log,
            Vec::from_iter(does.then_some(pressed))
        );
    }
}

/// While a pop-over or a menu of GTK 4 is open, a click elsewhere only closes
/// it. A button that is to be left to the pointer would not be pressed.
#[tokio::test]
async fn a_click_beside_an_open_popup_reaches_nothing() {
    let (d, windows) = calculator();
    let desk = d.shared();
    for (height, open, reaches) in [
        (418.0, true, false),
        (30.0, true, true),
        (418.0, false, true),
    ] {
        let mut windows = windows.clone();
        for w in windows.iter_mut().filter(|w| w.popup) {
            (w.frame.h, w.shown) = (height, open);
        }
        assert!(windows.iter().any(|w| w.popup));
        let screen = Arc::new(Screen::with(windows));
        let (ax, _server) = backend_on(&desk, None, Some(screen));
        ax.snapshot(&visible()).await.unwrap();
        let of = |n: u32| NativeHandle(ObjRef::new(CALCULATOR, p(n)).identity());
        let seven = ax.reads_on_leaving(of(3)).await.unwrap();
        assert_eq!(seven, reaches, "{height} {open}");
        // An item of the menu itself.
        assert!(ax.reads_on_leaving(of(8)).await.unwrap());
    }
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
    // On Wayland, those that show a window on the accessibility bus. Ubuntu's
    // icons on the desktop are one of `gjs`, and no app.
    let desk = desktop();
    {
        let mut d = desk.lock().unwrap();
        d.app(CALCULATOR, CALCULATOR_PID, "gjs");
        let icons = Node::new(role::FRAME, "Desktop Icons 1").at(0, 0, 1440, 900);
        d.add(CALCULATOR, &p(1), ROOT_PATH, icons);
    }
    let (ax, _server) = backend(&desk, None);
    assert_eq!(ax.apps().await.unwrap(), ["Login Demo", "Terminal"]);
}

/// GTK 4 says of a banner that is folded away that it is showing, and what it
/// would say. Elsewhere such a box may hold what sticks out of it.
#[tokio::test]
async fn what_is_folded_away_is_left_out() {
    const SAYS: &str = "This event is in a read-only calendar.";
    for (gtk4, there) in [(true, false), (false, true)] {
        let desk = desktop();
        {
            let mut d = desk.lock().unwrap();
            d.app(CALCULATOR, CALCULATOR_PID, "Calendar");
            if gtk4 {
                d.gtk4.push(CALCULATOR.into());
            }
            let window = Node::new(role::FRAME, "New Event").at(0, 0, 360, 400);
            d.add(CALCULATOR, &p(1), ROOT_PATH, window);
            let banner = Node::new(role::PANEL, SAYS).at(0, 40, 360, 0);
            d.add(CALCULATOR, &p(2), &p(1), banner);
            let title = Node::new(role::ENTRY, "Title").at(20, 60, 200, 24);
            d.add(CALCULATOR, &p(3), &p(1), title);
        }
        let (ax, _server) = backend(&desk, None);
        let scope = ObserveScope {
            pid: Some(CALCULATOR_PID as i32),
            ..visible()
        };
        let s = &ax.snapshot(&scope).await.unwrap()[0];
        let has = |label| s.elements.iter().any(|e| e.label == label);
        assert!(has("Title"), "{gtk4}");
        assert_eq!(has(SAYS), there, "{gtk4}");
    }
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
    assert!(
        matches!(early, Err(PlatformError::Starting(_))),
        "{early:?}"
    );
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
    // With some of what is around it: GTK 4 is not exact.
    let field = |y| Rect::new(820.0, y, 200.0, 30.0).outset(32.0);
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

/// An app says something about the object at `path`.
async fn say(server: &Connection, path: String, member: &str, detail: &str) {
    let none = HashMap::<String, zbus::Variant<'_>>::new();
    let body = (detail, 1i32, 0i32, zbus::Variant::from(""), none);
    let iface = "org.a11y.atspi.Event.Object";
    let said = server.emit_signal(None::<&str>, path, iface, member, &body);
    said.await.unwrap();
}

/// GTK 4 takes it back for a moment that its window is the active one, each
/// time a menu opens or closes.
#[tokio::test]
async fn a_window_in_front_may_say_for_a_moment_that_it_is_not() {
    let desk = desktop();
    let (ax, server) = backend(&desk, None);
    let takes_back = |times| desk.lock().unwrap().takes_back = times;
    // It comes back without a word.
    for times in [0, 1, 2] {
        takes_back(times);
        assert_eq!(ax.frontmost().await.unwrap().name, "Login Demo");
        takes_back(times);
        assert_eq!(
            ax.snapshot(&visible()).await.unwrap()[0].app.name,
            "Login Demo"
        );
        takes_back(times);
        assert!(hit(&ax, 200.0, 270.0).await.unwrap().is_some());
        assert_eq!(desk.lock().unwrap().takes_back, 0);
    }
    // It is asked again when it says something of it. (On a busy computer the
    // time may be up before that.)
    let goes_on = async || loop {
        say(&server, p(1), "StateChanged", "active").await;
        tokio::task::yield_now().await;
    };
    let mut asked_again = false;
    for _ in 0..50 {
        takes_back(3);
        asked_again |= tokio::select! {
            front = ax.frontmost() => front.is_ok(),
            () = goes_on() => unreachable!(),
        };
    }
    assert!(asked_again);
    // It does not come back.
    takes_back(u32::MAX);
    match ax.frontmost().await {
        Err(PlatformError::NotFound(why)) => assert_eq!(why, "no window is active"),
        other => panic!("{other:?}"),
    }

    // Where the display server tells which one is in front, nobody waits.
    let window = Window {
        id: 5,
        pid: Some(4_000_050),
        class: vec!["kitty".into()],
        shown: true,
        ..Window::default()
    };
    let screen = Arc::new(Screen::with(vec![window]));
    screen.front(Some(5));
    let (ax, _server) = backend_on(&desk, None, Some(screen));
    takes_back(1);
    assert_eq!(ax.frontmost().await.unwrap().name, "kitty");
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
    let launch = Mutex::new(Some(launch));
    open_told(ax, app, Want::App, move |_| {
        let launch = launch.lock().unwrap().take();
        launch.expect("it was launched twice")();
    })
    .await
}

struct Launcher<F>(F);

impl<F: Fn(Option<&str>) + Sync> Launch for Launcher<F> {
    async fn launch(&self, told: Option<&str>) -> PlatformResult<()> {
        (self.0)(told);
        Ok(())
    }
}

/// `launch` gets the name under which the desktop was told of the app.
async fn open_told(
    ax: &LinuxAccessibility,
    app: DesktopApp,
    want: Want,
    launch: impl Fn(Option<&str>) + Send + Sync + 'static,
) -> PlatformResult<AppContext> {
    let inner = ax.inner.clone();
    let launch = Launcher(launch);
    let opened = async move { open::open(&inner, &app, want, &launch).await };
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

/// GNOME's terminal runs as `gnome-terminal-server`. That this is the
/// "Terminal" is known from the desktop's list of apps.
#[tokio::test]
async fn an_app_in_front_is_known_by_what_the_desktop_calls_it() {
    let desk = desktop();
    let (ax, _server) = backend(&desk, None);
    let runs = AppInfo {
        name: "gnome-terminal-server".into(),
        shown: Some("Terminal".into()),
        gtk4: Some(false),
        gtk3: true,
        ..AppInfo::default()
    };
    lock(&ax.inner.apps).insert(APP.into(), runs);
    let terminal = installed("org.gnome.Terminal", "Terminal", "gnome-terminal");
    let there = open(&ax, terminal, || panic!("it was started again")).await;
    assert_eq!(there.unwrap().name, "Terminal");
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
            say(&bus, ROOT_PATH.into(), "ChildrenChanged", "add").await;
            bring(&d, OFFICE, &p(1));
            say(&bus, p(1), "StateChanged", "active").await;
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
    let opened = open(&ax, terminal.clone(), || panic!("it runs")).await;
    assert_eq!(
        opened.unwrap_err(),
        PlatformError::KeyboardHeld("Login Demo".into())
    );

    // KDE's lock screen is an app as well.
    let desk = desktop();
    desk.lock().unwrap().node(APP, ROOT_PATH).name = "kscreenlocker_greet".into();
    let (ax, _server) = backend_on(&desk, None, Some(screen));
    let opened = open(&ax, terminal, || panic!("it runs")).await;
    assert_eq!(opened.unwrap_err(), PlatformError::Locked);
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

/// A Wayland desktop that launchers tell of apps through an X server.
fn told_through_x(desk: &Shared) -> (LinuxAccessibility, Connection, Arc<FakeX>) {
    desk.lock().unwrap().wayland = true;
    let (mut ax, server) = backend(desk, None);
    let x = Arc::new(FakeX::start(State::default()).0);
    let there = x.clone();
    let shell = Shell::raising(true).told_by(Arc::new(move || Ok((there.connect(), 0))));
    Arc::get_mut(&mut ax.inner).unwrap().shell = Some(shell);
    (ax, server, x)
}

/// GNOME leaves the window of an app that runs behind the others, unless the
/// app shows it that the user asks for it.
#[tokio::test]
async fn on_wayland_an_app_that_runs_can_show_that_the_user_asks_for_it() {
    let desk = desktop();
    let (ax, server, x) = told_through_x(&desk);
    let terminal = installed("org.demo.Terminal", "Demo Terminal", "demo-terminal");
    let (d, bus, heard) = (desk.clone(), server.clone(), x.clone());
    let there = open_told(&ax, terminal, Want::App, move |told| {
        let id = told.expect("the desktop was not told").to_string();
        let said = heard.state.lock().unwrap().announced.clone();
        let new = format!(r#"new: ID="{id}" NAME="Demo Terminal" "#);
        assert!(said.len() == 1 && said[0].starts_with(&new), "{said:?}");
        let (d, bus) = (d.clone(), bus.clone());
        tokio::spawn(async move {
            bring(&d, OTHER, &p(1));
            say(&bus, p(1), "StateChanged", "active").await;
        });
    });
    assert_eq!(there.await.unwrap().pid, Some(OTHER_PID as i32));
    // It is there: the desktop waits for it no longer.
    x.wait_for("the end of it", |s| {
        let last = s.announced.last();
        last.is_some_and(|a| a.starts_with("remove: "))
    });
}

/// It comes to the front of itself, but would not if it had said when it was
/// asked for, and the user pressed a key while it started.
#[tokio::test]
async fn on_wayland_an_app_that_has_yet_to_start_is_not_announced() {
    let desk = desktop();
    let (ax, server, x) = told_through_x(&desk);
    let (d, bus) = (desk.clone(), server.clone());
    let paint = installed("org.demo.Paint", "Paint", "demo-paint");
    let there = open_told(&ax, paint, Want::App, move |told| {
        assert_eq!(told, None);
        let (d, bus) = (d.clone(), bus.clone());
        tokio::spawn(async move {
            const PAINT: &str = ":1.31";
            {
                let mut d = d.lock().unwrap();
                d.app(PAINT, 4_000_031, "demo-paint");
                let frame = Node::new(role::FRAME, "Untitled").at(0, 0, 500, 500);
                d.add(PAINT, &p(1), ROOT_PATH, frame);
            }
            bring(&d, PAINT, &p(1));
            say(&bus, p(1), "StateChanged", "active").await;
        });
    });
    assert_eq!(there.await.unwrap().pid, Some(4_000_031));
    assert_eq!(x.state.lock().unwrap().announced, [""; 0]);
}

/// The user pressed a key right after the desktop was told, so it left the
/// app behind. One that is asked on the session bus is asked once more.
#[tokio::test]
async fn on_wayland_an_app_that_stays_behind_is_asked_once_more() {
    let desk = desktop();
    let (ax, server, x) = told_through_x(&desk);
    let terminal = DesktopApp {
        bus_name: Some("org.demo.Terminal".into()),
        ..installed("org.demo.Terminal", "Demo Terminal", "demo-terminal")
    };
    let asked: Arc<Mutex<Vec<String>>> = Arc::default();
    let (d, bus, ids) = (desk.clone(), server.clone(), asked.clone());
    let clock = x.clone();
    let there = open_told(&ax, terminal, Want::App, move |told| {
        clock.state.lock().unwrap().time += 5000;
        let mut ids = ids.lock().unwrap();
        ids.push(told.expect("the desktop was not told").to_string());
        if ids.len() == 2 {
            let (d, bus) = (d.clone(), bus.clone());
            tokio::spawn(async move {
                bring(&d, OTHER, &p(1));
                say(&bus, p(1), "StateChanged", "active").await;
            });
        }
    });
    assert_eq!(there.await.unwrap().pid, Some(OTHER_PID as i32));
    let asked = asked.lock().unwrap();
    assert_ne!(asked[0], asked[1], "the desktop knows each name but once");
    x.wait_for("the end of both", |s| s.announced.len() == 4);
}

/// A page is opened in the browser that runs, wherever its window is. Then
/// the window is raised: many browsers cannot do it by themselves.
#[tokio::test]
async fn a_page_opens_in_a_browser_that_runs_and_that_comes_to_the_front() {
    let desk = desktop();
    let d = desk.clone();
    let screen = Arc::new(Screen {
        windows: Mutex::new(vec![Window {
            id: 7,
            class: vec!["demo-terminal".into()],
            shown: true,
            ..Window::default()
        }]),
        on_raise: Some(Box::new(move |_| bring(&d, OTHER, &p(1)))),
        ..Screen::default()
    });
    let (ax, _server) = backend_on(&desk, None, Some(screen.clone()));
    let browser = installed("org.demo.Terminal", "Demo Terminal", "demo-terminal");
    let opened = Arc::new(Mutex::new(0));
    // The second time it is in front already. The page still has to open.
    for times in [1, 2] {
        let (o, s) = (opened.clone(), screen.clone());
        let there = open_told(&ax, browser.clone(), Want::Page, move |_| {
            assert_eq!(s.raised.lock().unwrap().len(), times - 1);
            *o.lock().unwrap() += 1;
        });
        assert_eq!(there.await.unwrap().pid, Some(OTHER_PID as i32));
        assert_eq!(*opened.lock().unwrap(), times);
    }
}

/// The apps with these `.desktop` files (an id, a name, a program), which
/// all open web pages but the first.
fn browsers(tag: &str, files: &[(&str, &str, &str)]) -> Installed {
    let dir = std::env::temp_dir().join(format!("deskmage-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for (i, (id, name, program)) in files.iter().enumerate() {
        let opens = if i > 0 { "x-scheme-handler/https;" } else { "" };
        let text = format!(
            "[Desktop Entry]\nType=Application\nName={name}\nExec={program} %U\nMimeType={opens}\n"
        );
        std::fs::write(dir.join(format!("{id}.desktop")), text).unwrap();
    }
    let installed = Installed::among(std::slice::from_ref(&dir));
    std::fs::remove_dir_all(&dir).unwrap();
    installed
}

/// The id of the browser that a page would open in, if one is in front.
async fn browser_there(ax: &LinuxAccessibility, installed: &Installed) -> Option<String> {
    let (inner, installed) = (ax.inner.clone(), installed.clone());
    let browser = async move {
        let browser = open::browser_in_front(&inner, &installed).await;
        Ok(browser.map(|a| a.id.clone()))
    };
    ax.bus.run(browser).await.unwrap()
}

#[tokio::test]
async fn a_page_opens_in_the_browser_that_is_in_front() {
    let desk = desktop();
    let installed = browsers(
        "in-front",
        &[
            ("org.demo.Login", "Login Demo", "login-demo"),
            ("org.demo.Web", "Terminal", "demo-web"),
            ("kitty", "Kitty", "kitty"),
        ],
    );
    let screen = Arc::new(Screen::with(vec![Window {
        id: 5,
        class: vec!["kitty".into()],
        shown: true,
        ..Window::default()
    }]));
    let (ax, _server) = backend_on(&desk, None, Some(screen.clone()));
    // What is in front is no browser.
    assert_eq!(browser_there(&ax, &installed).await, None);
    bring(&desk, OTHER, &p(1));
    let web = browser_there(&ax, &installed).await;
    assert_eq!(web.as_deref(), Some("org.demo.Web"));
    // One that accessibility does not know has a window.
    desk.lock().unwrap().node(OTHER, &p(1)).states.clear();
    screen.front(Some(5));
    let there = browser_there(&ax, &installed).await;
    assert_eq!(there.as_deref(), Some("kitty"));
    // On X11 it is known that nothing is in front.
    *lock(&ax.inner.opened) = Some("kitty".into());
    screen.front(None);
    assert_eq!(browser_there(&ax, &installed).await, None);
}

/// With the desktop's accessibility off, no browser says on Wayland that it
/// is in front. It is the one that was opened from here, as long as it runs.
#[tokio::test]
async fn on_wayland_a_page_opens_in_the_browser_that_was_opened_last() {
    let desk = desktop();
    desk.lock().unwrap().gnome_wayland(&[(100, 100, 400, 400)]);
    desk.lock().unwrap().node(APP, &p(1)).states.clear();
    let (ax, _server) = backend(&desk, None);
    let this_test = std::env::current_exe().unwrap();
    let installed = browsers(
        "opened-last",
        &[
            ("org.demo.Notes", "Notes", "notes"),
            ("org.demo.Web", "Web", this_test.to_str().unwrap()),
            ("org.demo.Gone", "Gone", "/opt/gone/no-such-browser"),
        ],
    );
    for (opened, there) in [
        (None, None),
        (Some("org.demo.Notes"), None),
        (Some("org.demo.Gone"), None),
        // What runs is told by /proc.
        (
            Some("org.demo.Web"),
            cfg!(target_os = "linux").then_some("org.demo.Web"),
        ),
    ] {
        *lock(&ax.inner.opened) = opened.map(String::from);
        let browser = browser_there(&ax, &installed).await;
        assert_eq!(browser.as_deref(), there, "{opened:?}");
    }
}

/// A browser that is not the desktop's own choice gets the page from what
/// starts it.
#[test]
fn a_launcher_gets_the_page_with_the_app() {
    let chrome = DesktopApp {
        path: "/usr/share/applications/google-chrome.desktop".into(),
        ..installed("google-chrome", "Google Chrome", "google-chrome-stable")
    };
    let page = "https://example.org/?a=b&c=d";
    let [(gio, args), (gtk, more)] = open::launchers(&chrome, Some(page));
    let file = "/usr/share/applications/google-chrome.desktop";
    assert_eq!(
        (gio, args),
        ("gio", vec!["launch".into(), file.into(), page.into()])
    );
    assert_eq!(
        (gtk, more),
        ("gtk-launch", vec!["google-chrome".into(), page.into()])
    );
    let [(_, args), (_, more)] = open::launchers(&chrome, None);
    assert_eq!((args.len(), more.len()), (2, 1));
}

/// A browser is not on the accessibility bus while the desktop's
/// accessibility is off. It is there once what was in front no longer is, and
/// there is a window more.
#[tokio::test]
async fn on_wayland_an_app_that_tells_nothing_of_itself_is_seen_to_come() {
    const EDITOR: fake::Drawn = (100, 100, 400, 400);
    const BROWSER: fake::Drawn = (66, 32, 1374, 868);
    let desk = desktop();
    desk.lock().unwrap().gnome_wayland(&[EDITOR]);
    let (ax, server) = backend(&desk, None);
    let browser = installed("firefox", "Firefox", "demo-firefox");
    let began = std::time::Instant::now();
    // The second time nothing tells what is in front from the start.
    for drawn in [&[EDITOR, BROWSER][..], &[EDITOR, BROWSER, BROWSER]] {
        let (d, bus) = (desk.clone(), server.clone());
        let there = open(&ax, browser.clone(), move || {
            tokio::spawn(async move {
                {
                    let mut d = d.lock().unwrap();
                    d.node(APP, &p(1)).states.retain(|s| *s != state::ACTIVE);
                    d.draw(drawn);
                }
                say(&bus, p(1), "StateChanged", "active").await;
            });
        });
        let nothing_but_its_name = AppContext {
            name: "Firefox".into(),
            ..AppContext::default()
        };
        assert_eq!(there.await, Ok(nothing_but_its_name));
    }
    assert!(began.elapsed() < Duration::from_secs(12));
}

#[tokio::test]
async fn what_a_launcher_starts_finds_the_name_that_the_desktop_was_told() {
    let file = std::env::temp_dir().join(format!("deskmage-told-{}", std::process::id()));
    let script = r#"echo "$XDG_ACTIVATION_TOKEN|$DESKTOP_STARTUP_ID" > "$0""#;
    let args = || vec!["-c".into(), script.into(), file.clone().into()];
    open::run("sh", args(), Some("me_TIME7")).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "me_TIME7|me_TIME7\n"
    );
    std::fs::remove_file(&file).unwrap();
}

/// An app that opens when it is asked over D-Bus, once it `may`.
struct Asked {
    may: Arc<tokio::sync::Notify>,
    /// What it was told with that.
    told: Arc<Mutex<Vec<(String, String)>>>,
    pages: Arc<Mutex<Vec<String>>>,
}

type About = std::collections::BTreeMap<String, OwnedVariant>;

#[zbus::interface(name = "org.freedesktop.Application")]
impl Asked {
    async fn activate(&self, about: About) {
        self.open(Vec::new(), about).await;
    }

    async fn open(&self, pages: Vec<String>, about: About) {
        let text = |v| String::try_from(v).unwrap();
        let about = about.into_iter().map(|(k, v)| (k, text(v))).collect();
        *self.told.lock().unwrap() = about;
        *self.pages.lock().unwrap() = pages;
        self.may.notified().await;
    }
}

#[tokio::test]
async fn whoever_asks_an_app_to_open_stays_until_it_answers() {
    let (may, told) = (Arc::new(tokio::sync::Notify::new()), Arc::default());
    let app = Asked {
        may: may.clone(),
        told: Arc::clone(&told),
        pages: Arc::default(),
    };
    let (client, server) = pair(|b| b.serve_at("/org/demo/To_Do", app)).await;
    let mut seen = zbus::MessageStream::from(&server);
    // It is slow to start. That is no failure.
    let soon = Duration::from_millis(50);
    let asked = open::ask_to_open(client, "org.demo.To-Do", None, Some("me_TIME7"), soon).await;
    assert_eq!(asked, Ok(()));
    let request = next_message(&mut seen).await.unwrap().unwrap();
    assert_eq!(request.header().member().unwrap().as_str(), "Activate");
    let names = ["activation-token", "desktop-startup-id"];
    assert_eq!(
        *told.lock().unwrap(),
        names.map(|n| (n.to_string(), "me_TIME7".to_string()))
    );
    // A bus delivers nothing for one who has left.
    let more = tokio::time::timeout(soon, next_message(&mut seen)).await;
    assert!(more.is_err(), "it did not wait for the answer: {more:?}");
    may.notify_one();
    let more = tokio::time::timeout(Duration::from_secs(10), next_message(&mut seen)).await;
    assert!(!matches!(more, Ok(Some(Ok(_))) | Err(_)), "{more:?}");
}

#[tokio::test]
async fn an_app_that_cannot_be_asked_to_open_is_told_apart() {
    let app = Asked {
        may: Arc::default(),
        told: Arc::default(),
        pages: Arc::default(),
    };
    let (client, _server) = pair(|b| b.serve_at("/org/demo/Notes", app)).await;
    let soon = Duration::from_secs(10);
    let asked = open::ask_to_open(client, "org.demo.Tasks", None, None, soon).await;
    assert!(asked.is_err(), "{asked:?}");
}

#[tokio::test]
async fn an_app_is_asked_over_d_bus_to_open_a_page() {
    let pages = Arc::default();
    let app = Asked {
        may: Arc::new(tokio::sync::Notify::new()),
        told: Arc::default(),
        pages: Arc::clone(&pages),
    };
    app.may.notify_one();
    let (client, _server) = pair(|b| b.serve_at("/org/demo/Web", app)).await;
    let (page, soon) = ("https://example.org/", Duration::from_secs(10));
    let asked = open::ask_to_open(client, "org.demo.Web", Some(page), None, soon).await;
    assert_eq!(asked, Ok(()));
    assert_eq!(*pages.lock().unwrap(), [page.to_string()]);
}

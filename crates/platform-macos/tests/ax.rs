//! Real AXUIElement against the real fixture app. Every effect is checked
//! through the fixture's own report (`event …` / `state …` lines), not
//! through the accessibility API under test.

#![cfg(target_os = "macos")]

mod common;

use std::time::{Duration, Instant};

use common::{default_engine, find, percentile, visible};
use deskmage_core::action::{Action, Batch, ExecMode, Target};
use deskmage_core::events::{AxNotification, UiEventKind};
use deskmage_core::geometry::{Point, Rect};
use deskmage_core::menus::MenuLook;
use deskmage_core::platform::{ElementOp, ObserveScope, PlatformAccessibility, PlatformError};
use deskmage_core::snapshot::{
    ElementSource, RawElement, RawSnapshot, Role, TokenError, is_shortened, shorten_value,
};
use deskmage_core::under::{Under, under};
use deskmage_platform_macos::ax::{self, MacAccessibility};
use deskmage_platform_macos::fixture::{Fixture, skip_desktop_test};

const WAIT: Duration = Duration::from_secs(5);

#[tokio::test(flavor = "multi_thread")]
async fn snapshot_sees_every_control_with_its_role_and_label() {
    if skip_desktop_test() {
        return;
    }
    let f = Fixture::launch(0.0, 30.0, &["--no-banner"]).unwrap();
    let ax = MacAccessibility::scoped_to(f.pid);
    let snaps = ax.snapshot(&visible()).await.unwrap();
    assert_eq!(snaps.len(), 1);
    let s = &snaps[0];
    assert_eq!(s.source, ElementSource::Ax);
    assert_eq!(s.app.pid, Some(f.pid));
    assert_eq!(s.app.window_title.as_deref(), Some("Deskmage Fixture"));

    let save = find(s, "Save", Role::Button);
    assert!(
        f.frame.contains(save.frame.center()),
        "{:?} outside {:?}",
        save.frame,
        f.frame
    );
    find(s, "Delete", Role::Button);
    find(s, "Add Row", Role::Button);
    find(s, "Name", Role::TextField);
    find(s, "Quarterly Report 2026", Role::StaticText);
    for row in ["Groceries", "Trip ideas", "Q4 deck"] {
        find(s, row, Role::Row);
    }
    let pw = find(s, "Password", Role::SecureTextField);
    assert!(pw.secure && pw.value.is_none());
    assert_eq!(
        pw.frame.center().x.round(),
        f.secure.center().x.round(),
        "the secure field is where the fixture drew it"
    );
    // Parents precede their children, so the tree can be rebuilt in order.
    for (i, e) in s.elements.iter().enumerate() {
        if let Some(p) = e.parent {
            assert!((p as usize) < i, "element {i} has parent {p}");
        }
    }
    // Handles and identities are distinct per element.
    let mut handles: Vec<u64> = s.elements.iter().map(|e| e.handle.0).collect();
    handles.sort_unstable();
    handles.dedup();
    assert_eq!(handles.len(), s.elements.len());
}

#[tokio::test(flavor = "multi_thread")]
async fn secure_field_values_never_cross_into_deskmage() {
    if skip_desktop_test() {
        return;
    }
    let mut f = Fixture::launch(0.0, 30.0, &["--no-banner"]).unwrap();
    f.send("set-password hunter2-correct-horse");
    assert!(
        f.expect(|l| l == "event value Password len=21", WAIT)
            .is_some()
    );
    let json = String::from_utf8(ax::raw_snapshot_json(f.pid)).unwrap();
    assert!(json.contains("\"secure\":true"), "{json}");
    assert!(
        !json.contains("hunter2"),
        "the password reached deskmage's process"
    );
    // Live reads of the field carry no value either.
    let ax = MacAccessibility::scoped_to(f.pid);
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let pw = find(s, "Password", Role::SecureTextField);
    let live = ax.read_live(pw.handle).await.unwrap();
    assert!(live.secure && live.value.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn press_is_semantic_and_reaches_the_app_without_pointer_events() {
    if skip_desktop_test() {
        return;
    }
    let mut f = Fixture::launch(0.0, 30.0, &["--no-banner"]).unwrap();
    let ax = MacAccessibility::scoped_to(f.pid);
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let save = find(s, "Save", Role::Button);
    ax.perform(save.handle, ElementOp::Press).await.unwrap();
    assert!(f.expect(|l| l == "event pressed Save", WAIT).is_some());
    f.send("dump");
    let state = f.expect(|l| l.starts_with("state "), WAIT).unwrap();
    assert!(state.contains("status=Saved 1"), "{state}");
    // AXPress is not a click: the app saw no mouse events at all.
    let rest = f.sync();
    assert!(
        rest.iter().all(|l| !l.starts_with("event mouse")),
        "{rest:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn focus_set_value_and_insert_text_edit_the_real_field() {
    if skip_desktop_test() {
        return;
    }
    let mut f = Fixture::launch(0.0, 30.0, &["--no-banner"]).unwrap();
    let ax = MacAccessibility::scoped_to(f.pid);
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let name = find(s, "Name", Role::TextField);
    ax.perform(name.handle, ElementOp::Focus).await.unwrap();
    ax.perform(name.handle, ElementOp::SetValue("Ada".into()))
        .await
        .unwrap();
    f.send("dump");
    let state = f.expect(|l| l.starts_with("state "), WAIT).unwrap();
    assert!(state.contains("name=Ada "), "{state}");

    ax.perform(name.handle, ElementOp::InsertText(" Lovelace".into()))
        .await
        .unwrap();
    f.send("dump");
    let state = f.expect(|l| l.starts_with("state "), WAIT).unwrap();
    assert!(state.contains("Lovelace"), "{state}");

    let live = ax.read_live(name.handle).await.unwrap();
    assert!(
        live.value
            .as_deref()
            .is_some_and(|v| v.contains("Lovelace")),
        "{live:?}"
    );
    let focused = ax.focused().await.unwrap().expect("a focused element");
    assert_eq!(focused.role, Role::TextField);
    assert_eq!(focused.label, "Name");
    assert_eq!(focused.app.pid, Some(f.pid));
}

/// A new value looks the same all over, and what was bold would be gone.
#[tokio::test(flavor = "multi_thread")]
async fn a_text_keeps_its_looks_where_it_stays_the_same() {
    if skip_desktop_test() {
        return;
    }
    let mut f = Fixture::launch(0.0, 30.0, &["--no-banner", "--text"]).unwrap();
    let ax = MacAccessibility::scoped_to(f.pid);
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let notes = find(s, "Notes", Role::TextArea);
    let mut text = notes.value.clone().unwrap();
    for (from, to, bold) in [
        ("socks", "sandals", "bold Packing|red"),
        ("hat.", "hat.\nAnd 🧦 for Zoë.", "bold Packing|red"),
        ("red ", "", "bold Packing"),
    ] {
        text = text.replace(from, to);
        ax.perform(notes.handle, ElementOp::SetValue(text.clone()))
            .await
            .unwrap();
        let live = ax.read_live(notes.handle).await.unwrap();
        assert_eq!(live.value, Some(text.clone()));
        f.send("bold");
        let now = f.expect(|l| l.starts_with("bold"), WAIT).unwrap();
        assert_eq!(now.trim_end(), bold, "{from} -> {to}");
    }
}

/// A browser is busy for a moment, or hangs. That nobody knows which page it
/// shows is no reason to take it for none: in some, Return sends a message,
/// and "Continue" pays.
#[tokio::test(flavor = "multi_thread")]
async fn an_app_that_does_not_answer_is_asked_again_and_then_an_error() {
    if skip_desktop_test() {
        return;
    }
    let mut f = Fixture::launch(0.0, 30.0, &["--no-banner", "--busy"]).unwrap();
    let ax = MacAccessibility::scoped_to(f.pid);
    let page = Some("https://fixture.example/pay");
    // Before anybody has looked at what the app shows.
    let at = Point::new(f.frame.x + 435.0, f.frame.y + f.frame.h - 70.0);
    let hit = ax.hit_test(at).await.unwrap().unwrap();
    assert_eq!((&*hit.label, hit.app.url.as_deref()), ("Continue", page));
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let go = find(s, "Continue", Role::Button).handle;
    for stall in [0, 1300, 2300] {
        f.send(&format!("stall {stall}"));
        f.expect(|l| l == "event stalls", WAIT).unwrap();
        let live = ax.read_live(go).await.unwrap();
        assert_eq!(live.app.url.as_deref(), page, "after {stall} ms");
    }
    let signal = |name: &str| {
        let kill = std::process::Command::new("kill")
            .args([name, &f.pid.to_string()])
            .status();
        assert!(kill.unwrap().success());
    };
    signal("-STOP");
    let told = [
        ax.read_live(go).await.map(Some),
        ax.focused().await,
        ax.default_button(None, None).await,
    ];
    signal("-CONT");
    for (i, told) in told.into_iter().enumerate() {
        let hangs = |e: &PlatformError| matches!(e, PlatformError::Timeout(who) if who.ends_with(" does not answer"));
        assert!(told.as_ref().is_err_and(hangs), "{i}: {told:?}");
    }
    let live = ax.read_live(go).await.unwrap();
    assert_eq!(live.app.url.as_deref(), page);
}

/// Firefox has a field in the label that names it, if the page has. What is in
/// the field is not a part of its name.
#[tokio::test(flavor = "multi_thread")]
async fn a_field_in_its_label_is_not_called_by_what_it_shows() {
    if skip_desktop_test() {
        return;
    }
    let f = Fixture::launch(0.0, 30.0, &["--no-banner", "--text"]).unwrap();
    let ax = MacAccessibility::scoped_to(f.pid);
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let shown = |e: &&RawElement| e.role == Role::TextField && e.value.as_deref() == Some("Dana");
    let field = s.elements.iter().find(shown).unwrap();
    assert_eq!(field.label, "Nickname");
    let live = ax.read_live(field.handle).await.unwrap();
    assert_eq!(live.label, "Nickname");
}

/// AppKit counts a change when the event is over that brought it about, and
/// through accessibility there is none. The Command of a Command-S must not be
/// the first: TextEdit stands still for good then.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_is_over_without_a_key() {
    if skip_desktop_test() {
        return;
    }
    let f = Fixture::launch(0.0, 30.0, &["--no-banner", "--text"]).unwrap();
    let ax = MacAccessibility::scoped_to(f.pid);
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let notes = find(s, "Notes", Role::TextArea);
    let text = notes.value.clone().unwrap();
    for op in [
        ElementOp::SetValue(text.replace("socks", "sandals")),
        ElementOp::InsertText(" And a map.".into()),
    ] {
        ax.perform(notes.handle, op.clone()).await.unwrap();
        assert!(
            f.expect(|l| l == "event step over", WAIT).is_some(),
            "{op:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_default_button_is_told_wherever_the_focus_is() {
    if skip_desktop_test() {
        return;
    }
    let mut f = Fixture::launch(0.0, 30.0, &["--no-banner"]).unwrap();
    let ax = MacAccessibility::scoped_to(f.pid);
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let name = find(s, "Name", Role::TextField);
    assert_eq!(
        ax.default_button(Some(name.handle), None).await.unwrap(),
        None
    );
    f.send("default-button Delete");
    assert!(f.expect(|l| l == "event default Delete", WAIT).is_some());
    for near in [Some(name.handle), Some(s.elements[0].handle)] {
        let b = ax.default_button(near, None).await.unwrap();
        let b = b.expect("a default button");
        assert_eq!((b.role, b.label.as_str()), (Role::Button, "Delete"));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn rows_are_selected_opened_and_show_their_menu_in_the_background() {
    if skip_desktop_test() {
        return;
    }
    let mut f = Fixture::launch(0.0, 30.0, &["--no-banner"]).unwrap();
    let ax = MacAccessibility::scoped_to(f.pid);
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    // A row has no press action; pressing it, or the text in it, selects it.
    for (label, role) in [
        ("Trip ideas", Role::Row),
        ("Q4 deck", Role::StaticText),
        ("Groceries", Role::Row),
    ] {
        let row = find(s, label, role);
        ax.perform(row.handle, ElementOp::Press).await.unwrap();
        let selected = format!("event selected {label}");
        assert!(f.expect(|l| l == selected, WAIT).is_some(), "{label}");
    }
    let clicked = f.sync();
    assert!(
        clicked.iter().all(|l| !l.starts_with("event mouse")),
        "selecting is no click: {clicked:?}"
    );
    let trip = find(s, "Trip ideas", Role::Row).handle;
    ax.perform(trip, ElementOp::Open).await.unwrap();
    assert!(
        f.expect(|l| l == "event opened Trip ideas", WAIT).is_some(),
        "the row it was asked about opens, not the selected one"
    );
    let deck = find(s, "Q4 deck", Role::Row).handle;
    ax.perform(deck, ElementOp::ShowMenu).await.unwrap();
    assert!(f.expect(|l| l == "event menu Q4 deck", WAIT).is_some());
    f.send("close-menu");
    assert!(f.expect(|l| l == "event menu closed", WAIT).is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn commands_of_closed_menus_are_listed_for_a_request_and_pressed() {
    if skip_desktop_test() {
        return;
    }
    let mut f = Fixture::launch(0.0, 30.0, &["--no-banner"]).unwrap();
    let ax = MacAccessibility::scoped_to(f.pid);
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let commands = |s: &RawSnapshot| {
        let is = |e: &&RawElement| e.role == Role::MenuItem;
        let of = s.elements.iter().filter(is);
        of.map(|e| e.label.clone()).collect::<Vec<_>>()
    };
    assert_eq!(commands(s), [""; 0], "only where they are asked for");
    let scope = |look| ObserveScope {
        menus: Some(look),
        ..visible()
    };
    let about = MenuLook::About("remove the last row and keep the rest".into());
    let s = &ax.snapshot(&scope(about)).await.unwrap()[0];
    assert_eq!(
        commands(s),
        ["Add Another Row", "Last One", "Every One", "Keep Sorted"]
    );
    assert!(!find(s, "Every One", Role::MenuItem).enabled);
    let sorted = find(s, "Keep Sorted", Role::MenuItem);
    assert_eq!(sorted.value.as_deref(), Some("1"));
    let last = find(s, "Last One", Role::MenuItem);
    let live = ax.read_live(last.handle).await.unwrap();
    assert_eq!(
        (live.role, live.label.as_str(), live.enabled),
        (Role::MenuItem, "Last One", true)
    );
    assert_eq!((last.frame, live.frame), (Rect::default(), Rect::default()));
    ax.perform(last.handle, ElementOp::Press).await.unwrap();
    assert!(f.expect(|l| l == "event command Last One", WAIT).is_some());
    let named = |name: &str| scope(MenuLook::Named(name.into()));
    let s = &ax.snapshot(&named("keep sorted")).await.unwrap()[0];
    assert_eq!(commands(s), ["Keep Sorted"]);
    // What can be done now is told as it is now, though the menu was never
    // open since.
    let clear = async || {
        let s = &ax.snapshot(&named("Clear Name")).await.unwrap()[0];
        let command = find(s, "Clear Name", Role::MenuItem);
        (command.enabled, command.handle)
    };
    assert!(!clear().await.0, "there is no name yet");
    let name = find(s, "Name", Role::TextField).handle;
    let ada = ElementOp::SetValue("Ada".into());
    ax.perform(name, ada).await.unwrap();
    // macOS 27 tells it up to a third of a second later.
    let set = Instant::now();
    let mut now = clear().await;
    while !now.0 && set.elapsed() < WAIT {
        now = clear().await;
    }
    assert!(now.0);
    assert!(ax.read_live(now.1).await.unwrap().enabled);
    let seen = f.sync();
    let opened = |l: &String| l.starts_with("event menu") || l.starts_with("event mouse");
    assert!(!seen.iter().any(opened), "nothing opens for it: {seen:?}");
}

/// Terminal gives all that it has shown. The last line is the one that
/// Return runs.
#[tokio::test(flavor = "multi_thread")]
async fn a_very_long_value_keeps_its_end() {
    if skip_desktop_test() {
        return;
    }
    let f = Fixture::launch(0.0, 30.0, &["--no-banner"]).unwrap();
    let ax = MacAccessibility::scoped_to(f.pid);
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let name = find(s, "Name", Role::TextField).handle;
    for (words, long) in [(300, false), (4_000, true)] {
        let text: Vec<String> = (0..words).map(|i| format!("Käse{i}")).collect();
        let text = text.join(" ");
        ax.perform(name, ElementOp::SetValue(text.clone()))
            .await
            .unwrap();
        // macOS 27 tells it up to a third of a second later.
        let want = shorten_value(text);
        let set = Instant::now();
        let mut now = ax.read_live(name).await.unwrap().value;
        while now.as_ref() != Some(&want) && set.elapsed() < WAIT {
            now = ax.read_live(name).await.unwrap().value;
        }
        assert_eq!(now, Some(want.clone()));
        assert_eq!(is_shortened(&want), long);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn sliders_and_check_boxes_take_values_in_words() {
    if skip_desktop_test() {
        return;
    }
    let mut f = Fixture::launch(0.0, 30.0, &["--no-banner"]).unwrap();
    let ax = MacAccessibility::scoped_to(f.pid);
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let volume = find(s, "Volume", Role::Slider).handle;
    let sync = find(s, "Sync", Role::CheckBox).handle;
    let range = ax.range(volume).await.unwrap().unwrap();
    assert_eq!((range.from, range.to), (0.0, 200.0));
    assert!(range.at.is_some());
    for (control, value, state) in [
        (volume, "40", " volume=40 "),
        (volume, "50%", " volume=100 "),
        (sync, "on", " sync=1 "),
        (sync, "on", " sync=1 "),
        (sync, "off", " sync=0 "),
    ] {
        ax.perform(control, ElementOp::SetValue(value.into()))
            .await
            .unwrap();
        f.send("dump");
        let now = f.expect(|l| l.starts_with("state "), WAIT).unwrap();
        assert!(now.contains(state), "{value}: {now}");
    }
    let odd = ax.perform(volume, ElementOp::SetValue("loud".into())).await;
    assert!(matches!(odd, Err(PlatformError::NotTaken(_))), "{odd:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn what_has_no_action_is_clicked_in_its_own_app_unless_covered() {
    if skip_desktop_test() {
        return;
    }
    let mut f = Fixture::launch(0.0, 30.0, &["--no-banner"]).unwrap();
    let ax = MacAccessibility::scoped_to(f.pid);
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let banner = find(s, "Promo banner", Role::Group);
    let at = banner.frame.center();
    ax.perform(banner.handle, ElementOp::Press).await.unwrap();
    for kind in ["down", "up"] {
        let want = format!("event mouse {kind} at={:.0},{:.0} synthetic=1", at.x, at.y);
        assert!(f.expect(|l| l == want, WAIT).is_some(), "{want}");
    }
    f.send("cover");
    assert!(f.expect(|l| l == "event covered", WAIT).is_some());
    let covered = ax.perform(banner.handle, ElementOp::Press).await;
    assert!(
        matches!(&covered, Err(PlatformError::Backend(m)) if m.contains("on top of it")),
        "{covered:?}"
    );
    let rest = f.sync();
    assert!(
        rest.iter().all(|l| !l.starts_with("event mouse")),
        "{rest:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_web_page_gives_its_address() {
    if skip_desktop_test() {
        return;
    }
    let f = Fixture::launch(0.0, 30.0, &["--no-banner", "--page"]).unwrap();
    assert!(f.expect(|l| l == "event loaded", WAIT).is_some());
    let ax = MacAccessibility::scoped_to(f.pid);
    let page = Some("https://fixture.example/inbox");
    // On macOS 27 a page answers only some time after it is first asked.
    let asked = Instant::now();
    let mut s = ax.snapshot(&visible()).await.unwrap().remove(0);
    while s.app.url.is_none() && asked.elapsed() < WAIT {
        s = ax.snapshot(&visible()).await.unwrap().remove(0);
    }
    let s = &s;
    assert_eq!(s.app.url.as_deref(), page);
    let reply = find(s, "Reply", Role::Button);
    let live = ax.read_live(reply.handle).await.unwrap();
    assert_eq!(live.app.url.as_deref(), page);
    // The window's own button is not in the page.
    let save = find(s, "Save", Role::Button);
    let live = ax.read_live(save.handle).await.unwrap();
    assert_eq!(live.app.url, None);
}

/// WebKit says that a page took a text that is put in at the cursor, and
/// drops it: there the text is typed, and the page hears of it.
#[tokio::test(flavor = "multi_thread")]
async fn a_web_page_is_typed_into() {
    if skip_desktop_test() {
        return;
    }
    let mut f = Fixture::launch(0.0, 30.0, &["--no-banner", "--page"]).unwrap();
    assert!(f.expect(|l| l == "event loaded", WAIT).is_some());
    f.send("activate");
    assert!(f.expect(|l| l == "event activated", WAIT).is_some());
    let (engine, ax) = default_engine(f.pid);
    let field = |s: &RawSnapshot, label: &str| {
        let is_it = |e: &&RawElement| e.label == label && e.role == Role::TextField;
        s.elements.iter().find(is_it).map(|e| e.handle)
    };
    let asked = Instant::now();
    let mut s = ax.snapshot(&visible()).await.unwrap().remove(0);
    while field(&s, "To").is_none() && asked.elapsed() < WAIT {
        s = ax.snapshot(&visible()).await.unwrap().remove(0);
    }
    let to = field(&s, "To").expect("the field in the page");
    let name = field(&s, "Name").expect("the window's own field");
    assert!(ax.read_live(to).await.unwrap().by_keys);
    assert!(!ax.read_live(name).await.unwrap().by_keys);
    ax.perform(to, ElementOp::Focus).await.unwrap();
    let put = ax.perform(to, ElementOp::InsertText("lost".into())).await;
    assert!(matches!(put, Err(PlatformError::Unsupported(_))), "{put:?}");

    for (text, clear_first, heard) in [("Ana", false, "Ana"), ("Bo", true, "Bo")] {
        engine.observe().await.unwrap();
        let batch = Batch {
            id: None,
            mode: ExecMode::Auto,
            actions: vec![Action::Type {
                text: text.into(),
                clear_first,
                target: Some(Target::label("To")),
            }],
        };
        let r = engine.run_batch(batch, None, None).await;
        assert!(r.is_completed(), "{:?}", r.status);
        let heard = format!("event heard {heard}");
        assert!(f.expect(|l| l == heard, WAIT).is_some(), "{heard}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_destroyed_element_reads_as_gone() {
    if skip_desktop_test() {
        return;
    }
    let mut f = Fixture::launch(0.0, 30.0, &["--no-banner"]).unwrap();
    let ax = MacAccessibility::scoped_to(f.pid);
    f.send("add-row Temporary");
    assert!(f.expect(|l| l == "event rows 4", WAIT).is_some());
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let row = find(s, "Temporary", Role::Row);
    assert_eq!(ax.read_live(row.handle).await.unwrap().label, "Temporary");
    f.send("close-row");
    assert!(f.expect(|l| l == "event rows 3", WAIT).is_some());
    let gone = ax.read_live(row.handle).await;
    assert!(matches!(gone, Err(PlatformError::ElementGone)), "{gone:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn hit_test_finds_the_element_under_a_point() {
    if skip_desktop_test() {
        return;
    }
    // A spot no other test's fixture overlaps.
    let mut f = Fixture::launch(950.0, 480.0, &["--no-banner"]).unwrap();
    let ax = MacAccessibility::scoped_to(f.pid);
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let save = find(s, "Save", Role::Button);
    let hit = ax
        .hit_test(save.frame.center())
        .await
        .unwrap()
        .expect("an element under the point");
    assert_eq!(hit.app.pid, Some(f.pid));
    assert_eq!(hit.label, "Save");

    // By what holds it, up to the window, it is the button of the snapshot.
    let own = ax.holders(save.handle).await.unwrap();
    assert_eq!(own[0].identity, save.identity);
    assert_eq!(own.last().unwrap().role, Role::Window);
    let top = ax.holders(hit.handle).await.unwrap();
    assert_eq!(under(&top, &own), Under::Target, "{top:?}");
    for h in &own {
        assert!(ax.read_live(h.handle).await.is_ok(), "{h:?}");
    }

    // A dialog of the same window comes up over it.
    f.send("sheet");
    assert!(f.expect(|l| l == "event sheet", WAIT).is_some());
    let deadline = Instant::now() + WAIT;
    let over = loop {
        let hit = ax.hit_test(save.frame.center()).await.unwrap();
        let top = match hit {
            Some(h) => ax.holders(h.handle).await.unwrap(),
            None => Vec::new(),
        };
        if let Under::Other(over) = under(&top, &own) {
            break over;
        }
        assert!(Instant::now() < deadline, "{top:?} over {own:?}");
        f.sync();
    };
    assert_eq!(over.role, Role::Button);
    assert_eq!(ax.read_live(over.handle).await.unwrap().label, "Keep");
}

#[tokio::test(flavor = "multi_thread")]
async fn notifications_arrive_and_invalidate_tokens() {
    if skip_desktop_test() {
        return;
    }
    let mut f = Fixture::launch(0.0, 30.0, &["--no-banner"]).unwrap();
    let (engine, ax) = default_engine(f.pid);
    assert_eq!(ax::watched_pids(&ax), vec![f.pid]);
    let snap = engine.observe().await.unwrap();
    let token = snap
        .elements
        .iter()
        .find(|e| e.label == "Save")
        .unwrap()
        .token;
    let mut rx = engine.router().bus().subscribe();
    f.send("move 20 60");
    assert!(f.expect(|l| l.starts_with("event moved"), WAIT).is_some());
    let deadline = Instant::now() + WAIT;
    let moved = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Ok(ev)) => {
                if let UiEventKind::Ax {
                    notification, pid, ..
                } = ev.kind
                    && pid == Some(f.pid)
                    && matches!(
                        notification,
                        AxNotification::WindowMoved | AxNotification::Moved
                    )
                {
                    break true;
                }
            }
            _ => break false,
        }
    };
    assert!(moved, "no AXWindowMoved for the fixture");
    // The move invalidated the old snapshot's tokens: never act on them.
    let res = engine
        .router()
        .registry()
        .lock()
        .unwrap()
        .resolve(token)
        .map(|_| ());
    assert!(
        matches!(
            res,
            Err(TokenError::Invalidated { .. }) | Err(TokenError::Stale { .. })
        ),
        "{res:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn semantic_click_through_the_engine_meets_the_40_ms_gate() {
    if skip_desktop_test() {
        return;
    }
    let mut f = Fixture::launch(0.0, 30.0, &["--no-banner"]).unwrap();
    let (engine, _ax) = default_engine(f.pid);
    engine.observe().await.unwrap();
    let mut step_ms = Vec::new();
    let mut batch_ms = Vec::new();
    for _ in 0..25 {
        let t0 = Instant::now();
        let r = engine
            .run_batch(
                Batch {
                    id: None,
                    mode: ExecMode::Background,
                    actions: vec![Action::Press {
                        target: Target::label("Save"),
                    }],
                },
                None,
                None,
            )
            .await;
        batch_ms.push(t0.elapsed().as_secs_f64() * 1e3);
        assert!(r.is_completed(), "{:?}", r.status);
        step_ms.push(r.steps[0].elapsed_us as f64 / 1e3);
    }
    f.send("dump");
    let state = f.expect(|l| l.starts_with("state "), WAIT).unwrap();
    assert!(state.contains("status=Saved 25"), "{state}");
    step_ms.sort_by(f64::total_cmp);
    batch_ms.sort_by(f64::total_cmp);
    let (p50, p90) = (percentile(&step_ms, 0.5), percentile(&step_ms, 0.9));
    eprintln!(
        "semantic click step p50 {p50:.2} ms p90 {p90:.2} ms; whole batch p50 {:.2} ms p90 {:.2} ms",
        percentile(&batch_ms, 0.5),
        percentile(&batch_ms, 0.9)
    );
    assert!(p90 < 40.0, "semantic click p90 {p90:.2} ms");
}

#[tokio::test(flavor = "multi_thread")]
async fn app_identity_does_not_depend_on_launch_services() {
    if skip_desktop_test() {
        return;
    }
    // A plain process (this test binary) is unknown to LaunchServices: its
    // identity comes from its executable instead.
    let me = std::process::id() as i32;
    let app = MacAccessibility::scoped_to(me).frontmost().await.unwrap();
    assert_eq!(app.pid, Some(me));
    let exe = std::env::current_exe().unwrap();
    assert_eq!(app.name, exe.file_name().unwrap().to_string_lossy());
    assert_eq!(app.bundle_id, None);

    // A bundled app reads the same through either path.
    let f = Fixture::launch(0.0, 30.0, &["--no-banner"]).unwrap();
    let app = MacAccessibility::scoped_to(f.pid)
        .frontmost()
        .await
        .unwrap();
    assert_eq!(app.name, "DeskmageFixture");
    assert_eq!(app.bundle_id.as_deref(), Some("dev.deskmage.fixture"));

    // A process that has exited is not found, not mistaken for another.
    let mut child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
    let pid = child.id() as i32;
    child.wait().unwrap();
    let gone = MacAccessibility::scoped_to(pid).frontmost().await;
    assert!(matches!(gone, Err(PlatformError::NotFound(_))), "{gone:?}");
}

/// Safari is no item of /Applications that is not hidden, and every Mac has it.
#[tokio::test(flavor = "multi_thread")]
async fn safari_is_among_the_installed_apps() {
    let names = MacAccessibility::new().installed().await.unwrap();
    for name in ["Calculator", "Finder", "Safari", "Terminal"] {
        let of_it = names.iter().filter(|n| *n == name).count();
        assert_eq!(of_it, 1, "{name}: {names:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_field_is_targeted_by_the_caption_it_shares_its_label_with() {
    if skip_desktop_test() {
        return;
    }
    let mut f = Fixture::launch(0.0, 30.0, &["--no-banner"]).unwrap();
    let (engine, _ax) = default_engine(f.pid);
    let snap = engine.observe().await.unwrap();
    // AppKit gives the field its caption's label: two elements say "Name".
    let named: Vec<_> = snap
        .elements
        .iter()
        .filter(|e| e.label == "Name")
        .map(|e| e.role.clone())
        .collect();
    assert!(
        named.contains(&Role::StaticText) && named.contains(&Role::TextField),
        "{named:?}"
    );
    let r = engine
        .run_batch(
            Batch {
                id: None,
                mode: ExecMode::Background,
                actions: vec![Action::SetValue {
                    target: Target::label("Name"),
                    value: "Grace Hopper".into(),
                }],
            },
            None,
            None,
        )
        .await;
    assert!(r.is_completed(), "{:?}", r.status);
    f.send("dump");
    let state = f.expect(|l| l.starts_with("state "), WAIT).unwrap();
    assert!(state.contains("name=Grace Hopper "), "{state}");
}

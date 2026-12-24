//! Real CGEvent posting and the real CGEventTap, confined to the fixture
//! process: nothing here moves the user's pointer or types into their apps.
//! "Physical" input is simulated by posting *untagged* events to the
//! fixture, which is exactly what the tap cannot tell apart from hardware.

#![cfg(target_os = "macos")]

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{engine_for, find, percentile, visible};
use deskmage_core::action::MouseButton;
use deskmage_core::geometry::Point;
use deskmage_core::keys::{Key, Modifier, Modifiers};
use deskmage_core::platform::{
    KeyDest, MouseEvent, MouseEventKind, PlatformAccessibility, PlatformInput, StreamHandle,
};
use deskmage_core::snapshot::Role;
use deskmage_core::sovereignty::{AbortCause, RawInputKind};
use deskmage_platform_macos::ax::MacAccessibility;
use deskmage_platform_macos::fixture::{Fixture, skip_desktop_test};
use deskmage_platform_macos::input::{ESCAPE, MacInput, post_untagged_key};

const WAIT: Duration = Duration::from_secs(5);

fn key_line(dir: &str, code: u16, synthetic: bool) -> String {
    format!(
        "event key {dir} code={code} synthetic={}",
        u8::from(synthetic)
    )
}

#[test]
fn posted_events_carry_the_tag_and_untagged_ones_do_not() {
    if skip_desktop_test() {
        return;
    }
    let mut f = Fixture::launch(40.0, 60.0, &["--no-banner"]).unwrap();
    let input = MacInput::scoped_to(f.pid);
    // 'a' is key code 0.
    input.post_key(Key::Char('a'), true, KeyDest::Hid).unwrap();
    input.post_key(Key::Char('a'), false, KeyDest::Hid).unwrap();
    assert!(f.expect(|l| l == key_line("down", 0, true), WAIT).is_some());
    assert!(f.expect(|l| l == key_line("up", 0, true), WAIT).is_some());

    post_untagged_key(Key::Char('a'), true, f.pid).unwrap();
    post_untagged_key(Key::Char('a'), false, f.pid).unwrap();
    assert!(
        f.expect(|l| l == key_line("down", 0, false), WAIT)
            .is_some()
    );
    assert!(f.expect(|l| l == key_line("up", 0, false), WAIT).is_some());

    // Modifiers travel as flags-changed events, also tagged.
    let alt = Key::Modifier(Modifier::Alt);
    input.post_key(alt, true, KeyDest::Hid).unwrap();
    input.post_key(alt, false, KeyDest::Hid).unwrap();
    assert!(
        f.expect(|l| l == "event flags 524288 synthetic=1", WAIT)
            .is_some()
    );
    assert!(
        f.expect(|l| l == "event flags 0 synthetic=1", WAIT)
            .is_some()
    );
    let rest = f.sync();
    assert!(rest.iter().all(|l| !l.contains("synthetic=0")), "{rest:?}");
}

/// A click posted to one app (never the system-wide stream) lands on the
/// control under the point: the event is addressed to that app's window.
/// Unaddressed, AppKit would hit-test the window's top-left corner.
#[tokio::test(flavor = "multi_thread")]
async fn a_click_posted_to_one_app_lands_on_the_control_under_the_point() {
    if skip_desktop_test() {
        return;
    }
    let mut f = Fixture::launch(80.0, 120.0, &["--no-banner"]).unwrap();
    let ax = MacAccessibility::scoped_to(f.pid);
    let s = &ax.snapshot(&visible()).await.unwrap()[0];
    let at = find(s, "Delete", Role::Button).frame.center();
    let input = MacInput::scoped_to(f.pid);
    let click = |kind| MouseEvent {
        kind,
        at,
        click_count: 1,
        modifiers: Modifiers::NONE,
    };
    input
        .post_mouse(click(MouseEventKind::Down(MouseButton::Left)))
        .unwrap();
    input
        .post_mouse(click(MouseEventKind::Up(MouseButton::Left)))
        .unwrap();
    let down = format!("event mouse down at={:.0},{:.0} synthetic=1", at.x, at.y);
    assert!(
        f.expect(|l| l == down, WAIT).is_some(),
        "the press landed where it was aimed"
    );
    assert!(f.expect(|l| l == "event pressed Delete", WAIT).is_some());
    // Where the app has no window, nothing is posted at all.
    let nowhere = Point::new(f.frame.x - 40.0, f.frame.y - 40.0);
    let err = input.post_mouse(MouseEvent {
        at: nowhere,
        ..click(MouseEventKind::Down(MouseButton::Left))
    });
    assert!(err.is_err(), "{err:?}");
    let rest = f.sync();
    assert!(
        !rest.iter().any(|l| l.starts_with("event mouse")),
        "{rest:?}"
    );
}

/// deskmage scrolls like the DOM: `dy > 0` is down, `dx > 0` is right.
/// AppKit counts the other way, so the app sees the deltas negated.
#[tokio::test(flavor = "multi_thread")]
async fn scroll_deltas_follow_the_dom_convention() {
    if skip_desktop_test() {
        return;
    }
    let f = Fixture::launch(120.0, 160.0, &["--no-banner"]).unwrap();
    let input = MacInput::scoped_to(f.pid);
    let inside = Point::new(f.frame.x + f.frame.w / 2.0, f.frame.y + f.frame.h / 2.0);
    input.post_scroll(inside, 0, 40).unwrap();
    assert!(
        f.expect(|l| l == "event scroll dx=0 dy=-40 synthetic=1", WAIT)
            .is_some(),
        "dy > 0 scrolls down"
    );
    input.post_scroll(inside, 25, -30).unwrap();
    assert!(
        f.expect(|l| l == "event scroll dx=-25 dy=30 synthetic=1", WAIT)
            .is_some(),
        "dx > 0 scrolls right, dy < 0 up"
    );
}

#[test]
fn the_tap_reports_physical_and_synthetic_events_apart() {
    if skip_desktop_test() {
        return;
    }
    let f = Fixture::launch(40.0, 60.0, &["--no-banner"]).unwrap();
    let input = MacInput::scoped_to(f.pid);
    let (tx, rx) = channel();
    let tap = input
        .watch_physical_input(Box::new(move |ev| {
            let _ = tx.send(*ev);
        }))
        .expect("Input Monitoring is granted");
    input.post_key(ESCAPE, true, KeyDest::Hid).unwrap();
    post_untagged_key(ESCAPE, true, f.pid).unwrap();
    let mut seen = Vec::new();
    let deadline = Instant::now() + WAIT;
    while seen.len() < 2 {
        let ev = rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("the tap delivered both events");
        if let RawInputKind::KeyDown { key, .. } = ev.kind {
            assert_eq!(key, ESCAPE);
            assert!(ev.at_ns > 0);
            seen.push(ev.synthetic);
        }
    }
    assert_eq!(seen, vec![true, false]);
    drop(tap);
}

/// A one-shot watcher: the handler drops its own tap on the first key.
/// That stops the tap there and then, from the tap's own thread, and the
/// handler (still running) is freed only once it has returned.
#[test]
fn a_tap_handler_can_stop_its_own_tap() {
    if skip_desktop_test() {
        return;
    }
    let f = Fixture::launch(40.0, 60.0, &["--no-banner"]).unwrap();
    let input = MacInput::scoped_to(f.pid);
    let slot: Arc<Mutex<Option<StreamHandle>>> = Arc::default();
    let calls = Arc::new(AtomicUsize::new(0));
    let (mine, counted, (tx, rx)) = (slot.clone(), calls.clone(), channel());
    let tap = input
        .watch_physical_input(Box::new(move |ev| {
            if !matches!(ev.kind, RawInputKind::KeyDown { .. }) {
                return;
            }
            counted.fetch_add(1, Ordering::SeqCst);
            let handle = mine.lock().unwrap().take();
            drop(handle);
            let _ = tx.send(());
        }))
        .expect("Input Monitoring is granted");
    *slot.lock().unwrap() = Some(tap);
    post_untagged_key(ESCAPE, true, f.pid).unwrap();
    rx.recv_timeout(WAIT).expect("the tap heard the first key");
    assert!(slot.lock().unwrap().is_none());
    // The tap is gone: the fixture gets the next key, the handler does not.
    post_untagged_key(ESCAPE, false, f.pid).unwrap();
    post_untagged_key(Key::Char('a'), true, f.pid).unwrap();
    post_untagged_key(Key::Char('a'), false, f.pid).unwrap();
    assert!(f.expect(|l| l == key_line("up", 0, false), WAIT).is_some());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

/// The production path: `Engine::guard_physical_input` over the real tap.
#[tokio::test(flavor = "multi_thread")]
async fn physical_double_escape_releases_held_keys_and_latches() {
    if skip_desktop_test() {
        return;
    }
    let mut f = Fixture::launch(40.0, 60.0, &["--no-banner"]).unwrap();
    let (engine, _ax) = engine_for(f.pid, Arc::new(MacInput::scoped_to(f.pid)));
    let _guard = engine.guard_physical_input().expect("Input Monitoring");

    // The agent holds ⌥ and ⇧ (as in an ⌥-drag).
    let alt = Key::Modifier(Modifier::Alt);
    let shift = Key::Modifier(Modifier::Shift);
    engine.input().key_down(alt, KeyDest::Hid).unwrap();
    engine.input().key_down(shift, KeyDest::Hid).unwrap();
    assert!(
        f.expect(|l| l == "event flags 655360 synthetic=1", WAIT)
            .is_some(),
        "the app sees ⌥⇧ held"
    );

    // The agent's own Escs never count.
    engine
        .input()
        .tap(&"escape".parse().unwrap(), KeyDest::Hid)
        .unwrap();
    engine
        .input()
        .tap(&"escape".parse().unwrap(), KeyDest::Hid)
        .unwrap();
    assert!(f.expect(|l| l == key_line("up", 53, true), WAIT).is_some());

    // The human presses Esc twice.
    let cancelled = engine.kill_switch().token();
    post_untagged_key(ESCAPE, true, f.pid).unwrap();
    post_untagged_key(ESCAPE, false, f.pid).unwrap();
    let t0 = Instant::now();
    post_untagged_key(ESCAPE, true, f.pid).unwrap();
    tokio::time::timeout(WAIT, cancelled.cancelled())
        .await
        .expect("the kill switch fired");
    let rec = engine.kill_switch().last_record().unwrap();
    assert_eq!(rec.cause, AbortCause::DoubleEscape);
    assert!(rec.latching && engine.kill_switch().is_latched());
    let mut released = rec.release.keys.clone();
    released.sort_by_key(|k| format!("{k}"));
    assert_eq!(released, vec![alt, shift]);
    assert!(engine.input().held_keys().is_empty());
    assert!(engine.input().is_fused());
    eprintln!(
        "physical Esc×2 → released in {:?} (posting the 2nd Esc → trigger {:?})",
        rec.release.elapsed,
        rec.triggered_at.saturating_duration_since(t0)
    );
    // The app itself saw the modifiers come up, from deskmage (tagged).
    assert!(
        f.expect(|l| l == "event flags 0 synthetic=1", WAIT)
            .is_some()
    );
    // Fused: nothing more is posted until a human re-arms.
    assert!(engine.input().key_down(alt, KeyDest::Hid).is_err());
    let rest = f.sync();
    assert!(
        rest.iter().all(|l| !l.starts_with("event flags 524288")),
        "{rest:?}"
    );
}

/// Real-device latency of the kill switch: the human's second Esc entering
/// the tap → every held key released at the OS.
#[tokio::test(flavor = "multi_thread")]
async fn kill_switch_latency_on_the_real_tap() {
    if skip_desktop_test() {
        return;
    }
    let mut f = Fixture::launch(40.0, 60.0, &["--no-banner"]).unwrap();
    let mut release_us = Vec::new();
    let mut tap_to_release_us = Vec::new();
    for _ in 0..20 {
        let (engine, _ax) = engine_for(f.pid, Arc::new(MacInput::scoped_to(f.pid)));
        let guard = engine.guard_physical_input().expect("Input Monitoring");
        for m in [
            Modifier::Command,
            Modifier::Alt,
            Modifier::Shift,
            Modifier::Control,
        ] {
            engine
                .input()
                .key_down(Key::Modifier(m), KeyDest::Hid)
                .unwrap();
        }
        let cancelled = engine.kill_switch().token();
        post_untagged_key(ESCAPE, true, f.pid).unwrap();
        let t0 = Instant::now();
        post_untagged_key(ESCAPE, true, f.pid).unwrap();
        tokio::time::timeout(WAIT, cancelled.cancelled())
            .await
            .expect("the kill switch fired");
        let rec = engine.kill_switch().last_record().unwrap();
        assert_eq!(rec.release.keys.len(), 4);
        assert!(rec.release.errors.is_empty(), "{:?}", rec.release.errors);
        release_us.push(rec.release.elapsed.as_secs_f64() * 1e6);
        let done = rec.triggered_at + rec.release.elapsed;
        tap_to_release_us.push(done.saturating_duration_since(t0).as_secs_f64() * 1e6);
        drop(guard);
        assert!(
            f.expect(|l| l == "event flags 0 synthetic=1", WAIT)
                .is_some()
        );
        f.sync();
    }
    release_us.sort_by(f64::total_cmp);
    tap_to_release_us.sort_by(f64::total_cmp);
    eprintln!(
        "kill switch on device: release p50 {:.1} µs p90 {:.1} µs; post→released p50 {:.1} µs p90 {:.1} µs (n=20)",
        percentile(&release_us, 0.5),
        percentile(&release_us, 0.9),
        percentile(&tap_to_release_us, 0.5),
        percentile(&tap_to_release_us, 0.9),
    );
    assert!(percentile(&tap_to_release_us, 0.9) < 50_000.0);
}

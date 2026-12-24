//! Real ScreenCaptureKit and Vision against the fixture. Capture is
//! confined to the fixture's window: no other window is ever captured.

#![cfg(target_os = "macos")]

mod common;

use std::time::{Duration, Instant};

use common::percentile;
use deskmage_core::events::{EventRouter, UiEventKind};
use deskmage_core::frame::FramePipeline;
use deskmage_core::geometry::{Point, Rect};
use deskmage_core::platform::PlatformError;
use deskmage_core::platform::{CaptureConfig, PlatformCapture};
use deskmage_core::privacy::SecureFieldMask;
use deskmage_core::snapshot::SnapshotRegistry;
use deskmage_platform_macos::ax::secure_field_rects;
use deskmage_platform_macos::capture::{MacCapture, OcrLevel, recognize};
use deskmage_platform_macos::fixture::{Fixture, skip_desktop_test};
use std::sync::{Arc, Mutex};

const WAIT: Duration = Duration::from_secs(5);

fn router() -> Arc<EventRouter> {
    EventRouter::new(
        Arc::new(Mutex::new(SnapshotRegistry::new())),
        FramePipeline::default(),
    )
}

/// Inset so window-edge shadows and rounding never matter.
fn inner(r: Rect, by: f64) -> Rect {
    Rect::new(r.x + by, r.y + by, r.w - 2.0 * by, r.h - 2.0 * by)
}

#[tokio::test(flavor = "multi_thread")]
async fn secure_field_pixels_are_black_even_with_an_empty_caller_mask() {
    if skip_desktop_test() {
        return;
    }
    let mut f = Fixture::launch(300.0, 80.0, &["--no-banner"]).unwrap();
    f.send("set-password hunter2-correct-horse");
    assert!(
        f.expect(|l| l.starts_with("event value Password"), WAIT)
            .is_some()
    );
    let cap = MacCapture::window_only(f.window_id);
    let frame = cap
        .screenshot(f.frame, &SecureFieldMask::new())
        .await
        .expect("Screen Recording is granted");
    let r = frame.region();
    let (sx, sy) = (
        f64::from(frame.width()) / r.w,
        f64::from(frame.height()) / r.h,
    );
    assert!(sx >= 1.0, "captured at {sx}× density");
    let px = |p: (f64, f64)| -> [u8; 4] {
        let x = ((p.0 - r.x) * sx) as u32;
        let y = ((p.1 - r.y) * sy) as u32;
        frame.pixel(x, y).try_into().unwrap()
    };
    // Every pixel of the secure field is opaque black.
    let s = inner(f.secure, 1.0);
    let mut y = s.y;
    while y < s.y + s.h {
        let mut x = s.x;
        while x < s.x + s.w {
            assert_eq!(px((x, y)), [0, 0, 0, 255], "secure field pixel at {x},{y}");
            x += 0.5;
        }
        y += 0.5;
    }
    // …while the rest of the window was really captured (not all black).
    let c = inner(f.caption, 2.0);
    let mut lit = 0;
    let mut y = c.y;
    while y < c.y + c.h {
        let mut x = c.x;
        while x < c.x + c.w {
            let p = px((x, y));
            if p[0] > 40 || p[1] > 40 || p[2] > 40 {
                lit += 1;
            }
            x += 2.0;
        }
        y += 2.0;
    }
    assert!(
        lit > 100,
        "the caption area is not blank ({lit} lit samples)"
    );
}

/// The pixels of `frame` every `step` points across `r` (global points).
fn samples(frame: &deskmage_core::privacy::MaskedFrame, r: Rect, step: f64) -> Vec<[u8; 4]> {
    let region = frame.region();
    let (sx, sy) = (
        f64::from(frame.width()) / region.w,
        f64::from(frame.height()) / region.h,
    );
    let mut out = Vec::new();
    let mut y = r.y;
    while y < r.y + r.h {
        let mut x = r.x;
        while x < r.x + r.w {
            let px = ((x - region.x) * sx) as u32;
            let py = ((y - region.y) * sy) as u32;
            out.push(frame.pixel(px, py).try_into().unwrap());
            x += step;
        }
        y += step;
    }
    out
}

/// More accessibility elements than the secure-field walk reads stand
/// between it and the password field (the walk is depth-first, and the
/// fixture's crowd comes after every other control). Unable to see the
/// whole window, it masks the window whole: the field never shows.
#[tokio::test(flavor = "multi_thread")]
async fn a_secure_field_beyond_the_walks_reach_is_still_black() {
    if skip_desktop_test() {
        return;
    }
    let mut f = Fixture::launch(300.0, 80.0, &["--no-banner", "--crowd", "6500"]).unwrap();
    f.send("set-password hunter2-correct-horse");
    assert!(
        f.expect(|l| l.starts_with("event value Password"), WAIT)
            .is_some()
    );
    let cap = MacCapture::window_only(f.window_id);
    let started = Instant::now();
    let frame = cap
        .screenshot(f.frame, &SecureFieldMask::new())
        .await
        .expect("Screen Recording is granted");
    eprintln!("walked the crowd in {:?}", started.elapsed());
    let black = |r: Rect| {
        samples(&frame, inner(r, 1.0), 1.0)
            .iter()
            .all(|p| *p == [0, 0, 0, 255])
    };
    assert!(black(f.secure), "the password field shows");
    // Masked as a whole: the caption too.
    assert!(black(f.caption), "the window was not masked whole");
}

/// A capture of one window shows that window alone, so only its own app's
/// secure fields are looked up, even when another app's secure field lies
/// in the same region. A window that is gone stops the capture.
#[tokio::test(flavor = "multi_thread")]
async fn a_window_capture_looks_up_only_its_own_apps_secure_fields() {
    if skip_desktop_test() {
        return;
    }
    let a = Fixture::launch(300.0, 80.0, &["--no-banner"]).unwrap();
    let b = Fixture::launch(340.0, 120.0, &["--no-banner"]).unwrap();
    assert!(
        a.frame.intersects(&b.secure),
        "the other fixture's secure field {:?} must lie in {:?}",
        b.secure,
        a.frame
    );
    let found = secure_field_rects(a.frame, Some(a.window_id)).unwrap();
    // What the mask uses covers the field as drawn (AX adds the bezel).
    let covers = |outer: Rect, inner: Rect| {
        outer.x <= inner.x
            && outer.y <= inner.y
            && outer.max_x() >= inner.max_x()
            && outer.max_y() >= inner.max_y()
    };
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        covers(found[0], a.secure) && covers(a.secure.outset(2.0), found[0]),
        "{:?} vs {:?}",
        found[0],
        a.secure
    );
    assert!(
        matches!(
            secure_field_rects(a.frame, Some(u32::MAX)),
            Err(PlatformError::NotFound(_))
        ),
        "no window, no list, no capture"
    );
    let _ = &b;
}

#[tokio::test(flavor = "multi_thread")]
async fn ocr_reads_the_caption_but_never_the_password() {
    if skip_desktop_test() {
        return;
    }
    let mut f = Fixture::launch(300.0, 80.0, &["--no-banner"]).unwrap();
    f.send("set-password Swordfish4242");
    assert!(
        f.expect(|l| l.starts_with("event value Password"), WAIT)
            .is_some()
    );
    let cap = MacCapture::window_only(f.window_id);
    let frame = cap
        .screenshot(f.frame, &SecureFieldMask::new())
        .await
        .unwrap();
    for level in [OcrLevel::Fast, OcrLevel::Accurate] {
        let found = recognize(&frame, level).unwrap();
        let texts: Vec<&str> = found.iter().map(|t| t.text.as_str()).collect();
        let caption = found
            .iter()
            .find(|t| t.text.contains("Quarterly Report 2026"))
            .unwrap_or_else(|| panic!("{level:?}: {texts:?}"));
        // The box is where the fixture drew the caption, in global points.
        assert!(
            f.caption.outset(4.0).contains(caption.frame.center()),
            "{level:?}: {:?} vs {:?}",
            caption.frame,
            f.caption
        );
        assert!(
            texts.iter().all(|t| !t.contains("Swordfish")),
            "{level:?}: {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t.contains("Save")),
            "{level:?}: {texts:?}"
        );
    }
    // Latency of each recognizer on the whole fixture window.
    for level in [OcrLevel::Fast, OcrLevel::Accurate] {
        let mut ms = Vec::new();
        for _ in 0..10 {
            let t = Instant::now();
            recognize(&frame, level).unwrap();
            ms.push(t.elapsed().as_secs_f64() * 1e3);
        }
        ms.sort_by(f64::total_cmp);
        eprintln!(
            "OCR {level:?} on {}×{} px: p50 {:.1} ms p90 {:.1} ms",
            frame.width(),
            frame.height(),
            percentile(&ms, 0.5),
            percentile(&ms, 0.9)
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_luma_stream_sees_changes_and_settles() {
    if skip_desktop_test() {
        return;
    }
    let mut f = Fixture::launch(300.0, 80.0, &["--no-banner"]).unwrap();
    let router = router();
    let mut rx = router.bus().subscribe();
    let cap = MacCapture::window_only(f.window_id);
    let stream = cap
        .start_frames(CaptureConfig::default(), router.clone())
        .expect("Screen Recording is granted");

    // Wait for the first real frame and then for a quiet stretch.
    let mut frames = 0;
    let mut unchanged_run = 0;
    let deadline = Instant::now() + WAIT;
    while unchanged_run < 6 {
        let left = deadline.saturating_duration_since(Instant::now());
        let ev = tokio::time::timeout(left, rx.recv())
            .await
            .expect("frames keep coming")
            .unwrap();
        if let UiEventKind::Frame(s) = ev.kind {
            frames += 1;
            if s.changed_tiles == 0 && !s.reset {
                unchanged_run += 1;
            } else {
                unchanged_run = 0;
            }
        }
    }
    eprintln!("settled after {frames} frames");

    // A visible change (the status text) shows up as changed tiles inside
    // the fixture's window.
    let t0 = Instant::now();
    f.send("set-status Something visibly different 1234567890");
    let deadline = Instant::now() + WAIT;
    let dirty = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let ev = tokio::time::timeout(left, rx.recv())
            .await
            .expect("a changed frame")
            .unwrap();
        if let UiEventKind::Frame(s) = ev.kind
            && s.changed_tiles > 0
        {
            break s.dirty.clone();
        }
    };
    eprintln!("change seen {:?} after the command", t0.elapsed());
    // The stream is cropped to the window: every dirty region lies inside it.
    assert!(
        dirty.iter().all(|r| {
            let w = f.frame.outset(1.0);
            r.x >= w.x && r.y >= w.y && r.max_x() <= w.max_x() && r.max_y() <= w.max_y()
        }),
        "{dirty:?} outside {:?}",
        f.frame
    );
    drop(stream);
}

/// The animated banner is learned as busy and suppressed: the screen
/// settles while it keeps moving, and a real change elsewhere still shows.
#[tokio::test(flavor = "multi_thread")]
async fn an_animated_banner_is_suppressed_and_real_changes_still_show() {
    if skip_desktop_test() {
        return;
    }
    let mut f = Fixture::launch(300.0, 80.0, &[]).unwrap();
    let router = router();
    let mut rx = router.bus().subscribe();
    let cap = MacCapture::window_only(f.window_id);
    let _stream = cap
        .start_frames(CaptureConfig::default(), router.clone())
        .expect("Screen Recording is granted");

    // Until learned, the banner shows as change; then frames go quiet even
    // though the banner is still animating underneath. Learned means the
    // busy region spans the stripe's whole track: quiet frames alone come
    // halfway through its first pass, and the stripe then jumps back to the
    // start of its track, to tiles this stream may never have seen move
    // (whether it has depends on where the stripe was when capture began).
    let spans_banner = |busy: &[Rect]| {
        let y = f.banner.center().y;
        let mut x = f.banner.x + 4.0;
        while x < f.banner.max_x() - 4.0 {
            if !busy.iter().any(|r| r.contains(Point::new(x, y))) {
                return false;
            }
            x += 8.0;
        }
        true
    };
    let t0 = Instant::now();
    let (mut frames, mut quiet_run, mut raw_while_quiet) = (0u32, 0u32, 0u32);
    let deadline = Instant::now() + Duration::from_secs(10);
    while quiet_run < 6 || !spans_banner(&router.busy_rects()) {
        let left = deadline.saturating_duration_since(Instant::now());
        let ev = tokio::time::timeout(left, rx.recv())
            .await
            .expect("the banner is learned")
            .unwrap();
        if let UiEventKind::Frame(s) = ev.kind {
            frames += 1;
            if !s.reset && s.changed_tiles == 0 && s.busy_tiles > 0 {
                quiet_run += 1;
                raw_while_quiet += u32::from(s.raw_changed_tiles > 0);
            } else {
                quiet_run = 0;
            }
        }
    }
    let learned = t0.elapsed();
    assert!(
        raw_while_quiet >= 3,
        "the banner kept moving while suppressed"
    );
    let fps = f64::from(frames) / learned.as_secs_f64();
    eprintln!("banner learned after {frames} frames / {learned:?} ({fps:.0} fps while animating)");

    // The busy region sits on the banner, not on the rest of the window.
    let mask_tiles = router.busy_rects();
    assert!(!mask_tiles.is_empty());
    assert!(
        mask_tiles
            .iter()
            .all(|r| r.intersects(&f.banner.outset(12.0))),
        "busy {mask_tiles:?} vs banner {:?}",
        f.banner
    );

    f.send("set-status A real change while the banner moves");
    let deadline = Instant::now() + WAIT;
    let dirty = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let ev = tokio::time::timeout(left, rx.recv())
            .await
            .expect("the change shows")
            .unwrap();
        if let UiEventKind::Frame(s) = ev.kind
            && s.changed_tiles > 0
        {
            break s.dirty.clone();
        }
    };
    assert!(
        dirty.iter().all(|r| !r.intersects(&inner(f.banner, 4.0))),
        "a banner tile leaked: {dirty:?}"
    );
}

/// ScreenCaptureKit keeps a still screen ticking (idle frames), which is
/// what lets "settled" be decided without a timer: once settled, a still
/// window keeps producing quiet frames at the stream's rate.
#[tokio::test(flavor = "multi_thread")]
async fn a_still_window_keeps_producing_quiet_frames() {
    if skip_desktop_test() {
        return;
    }
    let f = Fixture::launch(300.0, 80.0, &["--no-banner"]).unwrap();
    let router = router();
    let mut rx = router.bus().subscribe();
    let cap = MacCapture::window_only(f.window_id);
    let _stream = cap
        .start_frames(CaptureConfig::default(), router.clone())
        .expect("Screen Recording is granted");
    // Settle first (the first frames after a stream starts may still
    // differ while the window's own appearance settles).
    let mut run = 0u32;
    while run < 6 {
        let ev = tokio::time::timeout(WAIT, rx.recv())
            .await
            .expect("frames keep coming")
            .unwrap();
        if let UiEventKind::Frame(s) = ev.kind {
            run = if !s.reset && s.changed_tiles == 0 {
                run + 1
            } else {
                0
            };
        }
    }
    let t0 = Instant::now();
    for _ in 0..30 {
        let ev = tokio::time::timeout(WAIT, rx.recv())
            .await
            .expect("quiet frames keep coming")
            .unwrap();
        if let UiEventKind::Frame(s) = ev.kind {
            assert_eq!((s.reset, s.changed_tiles), (false, 0), "{:?}", s.dirty);
        }
    }
    let fps = 30.0 / t0.elapsed().as_secs_f64();
    eprintln!("still window: {fps:.1} quiet frames/s");
    assert!(fps > 10.0, "{fps}");
    let _ = &f;
}

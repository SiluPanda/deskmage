//! Capture: the pixel and geometry helpers, then X11 on the fake display
//! (with the fake accessibility desktop for password fields) and Wayland
//! on the fake portal.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use deskmage_core::events::{EventRouter, UiEventKind};
use deskmage_core::frame::FramePipeline;
use deskmage_core::snapshot::SnapshotRegistry;
use x11rb::rust_connection::DefaultStream;

use super::*;
use crate::a11y::fake::{Desktop, Node};
use crate::a11y::roles::role;
use crate::a11y::tests::{backend, desktop, p};
use crate::x11fake::{FakeX, ROOT, State};

#[test]
fn x11_pixels_become_opaque_bgra_in_either_byte_order() {
    let lsb = [1, 2, 3, 0, 4, 5, 6, 0];
    assert_eq!(
        bgra_from_zpixmap(&lsb, 2, 1, false).unwrap(),
        [1, 2, 3, 255, 4, 5, 6, 255]
    );
    let msb = [0, 3, 2, 1];
    assert_eq!(bgra_from_zpixmap(&msb, 1, 1, true).unwrap(), [1, 2, 3, 255]);
    assert!(bgra_from_zpixmap(&lsb, 3, 1, false).is_none());
    assert_eq!(
        luma(&[255, 255, 255, 255, 0, 0, 0, 255, 0, 255, 0, 255]),
        [255, 0, 149]
    );
}

#[test]
fn the_server_halves_until_near_the_analysis_size() {
    assert_eq!(
        scale_steps(1920, 1080, 256),
        [(960, 540), (480, 270), (256, 144)]
    );
    assert_eq!(
        scale_steps(3840, 2160, 256),
        [(1920, 1080), (960, 540), (480, 270), (256, 144)]
    );
    assert_eq!(scale_steps(512, 288, 256), [(256, 144)]);
    assert_eq!(
        scale_steps(1080, 1920, 256),
        [(540, 960), (270, 480), (144, 256)]
    );
    assert_eq!(scale_steps(200, 100, 256), [(200, 100)]);
    assert_eq!(fixed(1.5), 98304);
    let t = transform(2.0, 1.875, 1920.0, 0.0);
    assert_eq!(
        (t.matrix11, t.matrix22, t.matrix13, t.matrix33),
        (131072, 122880, 125829120, 65536)
    );
}

#[test]
fn regions_are_clipped_to_the_screen_and_rounded_outward() {
    assert_eq!(
        clip(Rect::new(10.5, 20.2, 100.0, 50.0), 1920, 1080),
        Some((10, 20, 101, 51))
    );
    assert_eq!(
        clip(Rect::new(-10.0, -10.0, 30.0, 30.0), 1920, 1080),
        Some((0, 0, 20, 20))
    );
    assert_eq!(
        clip(Rect::new(1900.0, 0.0, 100.0, 10.0), 1920, 1080),
        Some((1900, 0, 20, 10))
    );
    assert_eq!(clip(Rect::new(2000.0, 0.0, 10.0, 10.0), 1920, 1080), None);
}

#[test]
fn password_managers_are_known_by_process_or_window_class() {
    let list = exclusions(&["com.example.Vault".to_string()]);
    assert!(excluded(Some("keepassxc"), b"", &list));
    assert!(excluded(None, b"keepassxc\0KeePassXC\0", &list));
    assert!(excluded(None, b"vault\0com.example.Vault\0", &list));
    assert!(!excluded(Some("gedit"), b"gedit\0Gedit\0", &list));
    assert!(!excluded(None, b"\0\0", &list));
}

#[test]
fn a_desktop_picture_is_cropped_at_its_own_scale() {
    // 4×2 pixels for a 2×1-point desktop: scale 2.
    let bgra: Vec<u8> = (0..8u8).flat_map(|i| [i, i, i, 255]).collect();
    let img = Image {
        width: 4,
        height: 2,
        bgra,
    };
    let bounds = Rect::new(0.0, 0.0, 2.0, 1.0);
    let (px, w, h, covered) = crop(&img, bounds, Rect::new(1.0, 0.0, 5.0, 5.0)).unwrap();
    assert_eq!((w, h), (2, 2));
    assert_eq!(covered, Rect::new(1.0, 0.0, 1.0, 1.0));
    let firsts: Vec<u8> = px.chunks(4).map(|p| p[0]).collect();
    assert_eq!(firsts, [2, 3, 6, 7]);
    assert!(crop(&img, bounds, Rect::new(5.0, 5.0, 1.0, 1.0)).is_none());
    let displays = stream_displays(&[
        portal::Stream {
            node: 42,
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        },
        portal::Stream {
            node: 43,
            x: 1920,
            y: 0,
            w: 0,
            h: 0,
        },
    ]);
    assert_eq!(displays.len(), 1);
    assert_eq!(displays[0].frame, Rect::new(0.0, 0.0, 1920.0, 1080.0));
}

/// White everywhere; a password manager's window and an editor's.
fn screen() -> State {
    let mut st = State::default();
    st.pixel = |_, _| [255, 255, 255, 0];
    st.windows = vec![
        (0x60_0001, 1000, 500, 300, 200, true),
        (0x60_0002, 0, 0, 100, 100, true),
        (0x60_0003, 1500, 900, 100, 100, false),
    ];
    st.set_prop(
        ROOT,
        "_NET_CLIENT_LIST",
        33,
        vec![0x60_0001, 0x60_0002, 0x60_0003],
    );
    let class = |s: &str| {
        s.as_bytes()
            .chunks(4)
            .map(|c| {
                let mut w = [0u8; 4];
                w[..c.len()].copy_from_slice(c);
                u32::from_ne_bytes(w)
            })
            .collect::<Vec<u32>>()
    };
    st.set_prop(0x60_0001, "WM_CLASS", 31, class("keepassxc\0KeePassXC\0"));
    st.set_prop(0x60_0002, "WM_CLASS", 31, class("gedit\0Gedit\0"));
    st.set_prop(0x60_0003, "WM_CLASS", 31, class("keepassxc\0KeePassXC\0"));
    st.monitors = vec![(1920, 0, 1280, 1024), (0, 0, 1920, 1080)];
    st
}

fn black(f: &MaskedFrame, x: u32, y: u32) -> bool {
    f.pixel(x, y)[..3] == [0, 0, 0]
}

#[tokio::test]
async fn an_x11_screenshot_blacks_out_password_fields_and_password_managers() {
    let (fake, conn) = FakeX::start(screen());
    let conn = Mutex::new(Some(conn));
    let desk = desktop();
    let (ax, _server) = backend(&desk, None);
    let cap = X11Capture::with_connect(
        Arc::new(move || {
            conn.lock()
                .unwrap()
                .take()
                .map(|c| (c, 0))
                .ok_or_else(|| PlatformError::Unsupported("one connection".into()))
        }),
        Arc::new(ax),
    )
    .unwrap();
    let f = cap
        .screenshot(Rect::new(0.0, 0.0, 1400.0, 800.0), &SecureFieldMask::new())
        .await
        .unwrap();
    assert_eq!((f.width(), f.height()), (1400, 800));
    // The two password fields (one per app), and the password manager.
    assert!(black(&f, 190, 190) && black(&f, 630, 160) && black(&f, 1100, 600));
    // Everything else is as it was: the editor, the closed manager.
    assert!(!black(&f, 50, 50) && !black(&f, 900, 400) && !black(&f, 1399, 799));
    assert_eq!(f.masked_rects().len(), 3);
    assert!(
        fake.take_log()
            .contains(&"GetImage 0 0 1400x800".to_string())
    );
    // The primary monitor comes first.
    let displays = cap.displays().unwrap();
    assert_eq!(displays.len(), 2);
    assert_eq!(displays[0].frame, Rect::new(1920.0, 0.0, 1280.0, 1024.0));
}

#[tokio::test]
async fn a_password_field_that_cannot_be_found_means_no_screenshot() {
    let (fake, conn) = FakeX::start(screen());
    let conn = Mutex::new(Some(conn));
    let desk = desktop();
    let (ax, server) = backend(&desk, None);
    let cap = X11Capture::with_connect(
        Arc::new(move || Ok((conn.lock().unwrap().take().unwrap(), 0))),
        Arc::new(ax),
    )
    .unwrap();
    // The accessibility bus goes away.
    drop(server);
    assert!(
        cap.screenshot(Rect::new(0.0, 0.0, 100.0, 100.0), &SecureFieldMask::new())
            .await
            .is_err()
    );
    assert!(!fake.take_log().iter().any(|l| l.starts_with("GetImage")));
}

fn router() -> Arc<EventRouter> {
    EventRouter::new(
        Arc::new(Mutex::new(SnapshotRegistry::new())),
        FramePipeline::default(),
    )
}

#[tokio::test]
async fn x11_frames_come_scaled_by_the_server_and_quiet_when_nothing_changed() {
    let (fake, conn) = FakeX::start(screen());
    let fake = Arc::new(fake);
    let first = Mutex::new(Some(conn));
    let more = fake.clone();
    let desk = desktop();
    let (ax, _server) = backend(&desk, None);
    let cap = X11Capture::with_connect(
        Arc::new(move || match first.lock().unwrap().take() {
            Some(c) => Ok((c, 0)),
            None => Ok((more.connect(), 0)),
        }),
        Arc::new(ax),
    )
    .unwrap()
    .with_keyframe(Duration::from_millis(30));
    let router = router();
    let mut events = router.bus().subscribe();
    let cfg = CaptureConfig {
        display_id: Some(1),
        max_fps: 120,
        ..CaptureConfig::default()
    };
    let handle = cap.start_frames(cfg, router.clone()).unwrap();
    async fn frame(
        events: &mut tokio::sync::broadcast::Receiver<deskmage_core::events::UiEvent>,
    ) -> deskmage_core::frame::FrameSummary {
        loop {
            let e = tokio::time::timeout(Duration::from_secs(10), events.recv())
                .await
                .expect("a frame")
                .unwrap();
            if let UiEventKind::Frame(s) = e.kind {
                return s;
            }
        }
    }
    // The first frame, then quiet ones while the screen stays white.
    frame(&mut events).await;
    let quiet = frame(&mut events).await;
    assert_eq!(quiet.changed_tiles, 0);
    // The screen changes: a later frame says so.
    fake.state.lock().unwrap().pixel = |x, _| {
        if x < 960 {
            [0, 0, 0, 0]
        } else {
            [255, 255, 255, 0]
        }
    };
    let mut changed = false;
    for _ in 0..50 {
        if frame(&mut events).await.changed_tiles > 0 {
            changed = true;
            break;
        }
    }
    assert!(changed, "no change seen");
    drop(handle);
    let log = fake.take_log();
    for want in [
        "Transform 2 2 0 0",
        "Filter bilinear",
        "Composite 960x540",
        "Composite 480x270",
        "Composite 256x144",
    ] {
        assert!(log.iter().any(|l| l == want), "{want} not in {log:?}");
    }
    assert!(log.iter().any(|l| l == "GetImage 0 0 256x144"), "{log:?}");
}

#[test]
fn what_the_overlay_draws_is_held_at_its_last_pixels() {
    // An 8×4 frame of a 80×40 region: 10 points a pixel.
    let covered = Rect::new(100.0, 0.0, 80.0, 40.0);
    let prev = vec![1u8; 32];
    let mut frame = vec![9u8; 32];
    // 20..30 points across, 10..20 down: pixels 2..3 and 1..2, with a
    // pixel's margin each way.
    hold_under(
        &mut frame,
        &prev,
        8,
        4,
        covered,
        &[Rect::new(120.0, 10.0, 10.0, 10.0)],
    );
    let rows: Vec<&[u8]> = frame.chunks(8).collect();
    assert_eq!(rows[0], [9, 1, 1, 1, 9, 9, 9, 9]);
    assert_eq!(rows[1], [9, 1, 1, 1, 9, 9, 9, 9]);
    assert_eq!(rows[2], [9, 1, 1, 1, 9, 9, 9, 9]);
    assert_eq!(rows[3], [9, 9, 9, 9, 9, 9, 9, 9]);
    // Off the region, or of another size: nothing.
    let mut f = vec![9u8; 32];
    hold_under(
        &mut f,
        &prev,
        8,
        4,
        covered,
        &[Rect::new(0.0, 0.0, 50.0, 50.0)],
    );
    hold_under(&mut f, &prev[..8], 8, 4, covered, &[covered]);
    assert_eq!(f, [9u8; 32]);
}

/// deskmage's overlay drawing over the desktop (the cursor gliding from
/// one place to another) is not the desktop changing, even in the grab
/// taken as it moved but before it painted; the desktop changing
/// elsewhere still is.
#[tokio::test]
async fn x11_frames_do_not_take_the_overlays_drawing_for_a_change() {
    let (fake, conn) = FakeX::start(screen());
    let fake = Arc::new(fake);
    let first = Mutex::new(Some(conn));
    let more = fake.clone();
    let desk = desktop();
    let (ax, _server) = backend(&desk, None);
    let cap = X11Capture::with_connect(
        Arc::new(move || match first.lock().unwrap().take() {
            Some(c) => Ok((c, 0)),
            None => Ok((more.connect(), 0)),
        }),
        Arc::new(ax),
    )
    .unwrap()
    // Frames are grabbed on damage only: one a damage.
    .with_keyframe(Duration::from_secs(3600));
    let drawn: Arc<Mutex<Vec<Rect>>> = Arc::default();
    let now = drawn.clone();
    cap.ignore_overlay(Arc::new(move || now.lock().unwrap().clone()));
    let router = router();
    let mut events = router.bus().subscribe();
    let cfg = CaptureConfig {
        display_id: Some(1),
        max_fps: 120,
        ..CaptureConfig::default()
    };
    let handle = cap.start_frames(cfg, router.clone()).unwrap();
    async fn frame(
        events: &mut tokio::sync::broadcast::Receiver<deskmage_core::events::UiEvent>,
    ) -> deskmage_core::frame::FrameSummary {
        loop {
            let e = tokio::time::timeout(Duration::from_secs(10), events.recv())
                .await
                .expect("a frame")
                .unwrap();
            if let UiEventKind::Frame(s) = e.kind {
                return s;
            }
        }
    }
    let grabs = |fake: &FakeX| {
        let st = fake.state.lock().unwrap();
        st.log.iter().filter(|l| l.starts_with("GetImage")).count()
    };
    // One grab, on damage; whether any frame until it saw a change.
    let grab = async |events: &mut tokio::sync::broadcast::Receiver<_>, fake: &FakeX| {
        let from = grabs(fake);
        fake.damage(ROOT);
        let mut changed = false;
        while grabs(fake) == from {
            changed |= frame(events).await.changed_tiles > 0;
        }
        // The grab's own frame.
        changed | (frame(events).await.changed_tiles > 0)
    };
    let pixels = |pixel: fn(u32, u32) -> [u8; 4]| fake.state.lock().unwrap().pixel = pixel;
    let at = |r: Option<Rect>| *drawn.lock().unwrap() = r.into_iter().collect();
    // The fake reads pixels at the 256×144 frame's own coordinates: a
    // frame pixel is 7.5 points.
    fn top_left(x: u32, y: u32) -> [u8; 4] {
        if x < 20 && y < 20 {
            [0, 0, 0, 0]
        } else {
            [255, 255, 255, 0]
        }
    }
    fn top_middle(x: u32, y: u32) -> [u8; 4] {
        if (100..120).contains(&x) && y < 20 {
            [0, 0, 0, 0]
        } else {
            [255, 255, 255, 0]
        }
    }
    frame(&mut events).await;
    assert!(!grab(&mut events, &fake).await);
    // The overlay draws at the top left.
    at(Some(Rect::new(0.0, 0.0, 150.0, 150.0)));
    pixels(top_left);
    assert!(!grab(&mut events, &fake).await, "drawn");
    // It moves on: a grab comes before it paints there.
    at(Some(Rect::new(750.0, 0.0, 150.0, 150.0)));
    assert!(!grab(&mut events, &fake).await, "moved, not yet painted");
    pixels(top_middle);
    assert!(!grab(&mut events, &fake).await, "painted where it moved");
    assert!(!grab(&mut events, &fake).await, "still");
    // The desktop changes away from it: the next frame says so.
    pixels(|x, y| {
        if (100..120).contains(&x) && y < 20 || x >= 200 {
            [0, 0, 0, 0]
        } else {
            [255, 255, 255, 0]
        }
    });
    assert!(grab(&mut events, &fake).await, "no change seen");
    drop(handle);
}

#[tokio::test]
async fn between_keyframes_a_frame_is_taken_when_damage_says_the_screen_changed() {
    let (fake, conn) = FakeX::start(screen());
    let fake = Arc::new(fake);
    let desk = desktop();
    let (ax, _server) = backend(&desk, None);
    // Screenshots keep the first connection; frames get one of their own.
    let first = Mutex::new(Some(conn));
    let more = fake.clone();
    let cap = X11Capture::with_connect(
        Arc::new(move || match first.lock().unwrap().take() {
            Some(c) => Ok((c, 0)),
            None => Ok((more.connect(), 0)),
        }),
        Arc::new(ax),
    )
    .unwrap()
    // No keyframe falls within this test.
    .with_keyframe(Duration::from_secs(3600));
    let router = router();
    let mut events = router.bus().subscribe();
    let cfg = CaptureConfig {
        display_id: Some(1),
        max_fps: 120,
        ..CaptureConfig::default()
    };
    let handle = cap.start_frames(cfg, router.clone()).unwrap();
    async fn frame(
        events: &mut tokio::sync::broadcast::Receiver<deskmage_core::events::UiEvent>,
    ) -> deskmage_core::frame::FrameSummary {
        loop {
            let e = tokio::time::timeout(Duration::from_secs(10), events.recv())
                .await
                .expect("a frame")
                .unwrap();
            if let UiEventKind::Frame(s) = e.kind {
                return s;
            }
        }
    }
    let grabs = |fake: &FakeX| {
        let st = fake.state.lock().unwrap();
        st.log.iter().filter(|l| l.starts_with("GetImage")).count()
    };
    frame(&mut events).await;
    assert_eq!(grabs(&fake), 1);
    // The screen changes, unreported: frames stay quiet, and no pixels
    // are read for them.
    fake.state.lock().unwrap().pixel = |x, _| {
        if x < 960 {
            [0, 0, 0, 0]
        } else {
            [255, 255, 255, 0]
        }
    };
    for _ in 0..3 {
        assert_eq!(frame(&mut events).await.changed_tiles, 0);
    }
    assert_eq!(grabs(&fake), 1);
    // Reported, the change is in a later frame.
    fake.damage(ROOT);
    let mut changed = false;
    for _ in 0..50 {
        if frame(&mut events).await.changed_tiles > 0 {
            changed = true;
            break;
        }
    }
    assert!(changed, "no change seen");
    drop(handle);
    let log = fake.take_log();
    assert!(log.contains(&format!("DamageCreate {ROOT:#x}")), "{log:?}");
    // What changed after a grab is reported again: the damage is cleared
    // before each grab, never after.
    let order: Vec<&str> = log
        .iter()
        .filter(|l| *l == "DamageSubtract" || l.starts_with("GetImage"))
        .map(|l| {
            if l.starts_with("GetImage") {
                "grab"
            } else {
                "clear"
            }
        })
        .collect();
    assert_eq!(order, ["clear", "grab", "clear", "grab"], "{log:?}");
}

fn plain_desktop(app_name: &str) -> crate::a11y::fake::Shared {
    let mut d = Desktop::new();
    d.app(":1.20", std::process::id(), app_name);
    d.add(
        ":1.20",
        &p(1),
        crate::a11y::ROOT_PATH,
        Node::new(role::FRAME, app_name).at(0, 0, 200, 100),
    );
    d.shared()
}

fn png(path: &PathBuf) {
    let mut bytes = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut bytes, 4, 2);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        let data: Vec<u8> = (0..8u8).flat_map(|i| [i, i, i]).collect();
        enc.write_header().unwrap().write_image_data(&data).unwrap();
    }
    std::fs::write(path, bytes).unwrap();
}

fn portal_capture(
    desk: &crate::a11y::fake::Shared,
    file: PathBuf,
) -> (PortalCapture, zbus::Connection) {
    capture_over(
        desk,
        |bus| {
            bus.block(async move { Ok(crate::portal::tests::portal(file, 0).await) })
                .unwrap()
        },
        || panic!("the desktop asked nobody"),
    )
}

fn capture_over(
    desk: &crate::a11y::fake::Shared,
    portal: impl FnOnce(
        &BusThread,
    ) -> (
        zbus::Connection,
        zbus::Connection,
        crate::portal::tests::Log,
    ),
    asking: impl Fn() + Send + Sync + 'static,
) -> (PortalCapture, zbus::Connection) {
    let bus = BusThread::start("test-screenshot").unwrap();
    let (client, server, _log) = portal(&bus);
    let (ax, ax_server) = backend(desk, None);
    std::mem::forget(ax_server);
    let displays = vec![DisplayInfo {
        id: 0,
        frame: Rect::new(0.0, 0.0, 2.0, 1.0),
        scale: 2.0,
        max_fps: 60,
    }];
    (
        PortalCapture::over(bus, Some(client), Arc::new(ax), displays, Arc::new(asking)),
        server,
    )
}

#[tokio::test]
async fn the_user_is_told_once_why_the_desktop_asks_about_screenshots() {
    let dir = std::env::temp_dir().join(format!("deskmage-ask-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("shot.png");
    let (allowed, told) = (
        Arc::new(tokio::sync::Notify::new()),
        Arc::new(Mutex::new(0)),
    );
    let (f, a) = (file.clone(), allowed.clone());
    let portal = |bus: &BusThread| {
        bus.block(async move { Ok(crate::portal::tests::portal_that_asks(f, a).await) })
            .unwrap()
    };
    let (n, a) = (told.clone(), allowed.clone());
    // The user reads it, and then allows it.
    let (cap, _server) = capture_over(&plain_desktop("Text Editor"), portal, move || {
        *n.lock().unwrap() += 1;
        a.notify_one();
    });
    let whole = Rect::new(0.0, 0.0, 2.0, 1.0);
    png(&file);
    cap.screenshot(whole, &SecureFieldMask::new())
        .await
        .unwrap();
    assert_eq!(*told.lock().unwrap(), 1);
    // It asks again, and nobody answers. The user has been told already.
    png(&file);
    let nothing = SecureFieldMask::new();
    let again = cap.screenshot(whole, &nothing);
    let end = Duration::from_millis(500);
    assert!(tokio::time::timeout(end, again).await.is_err());
    assert_eq!(*told.lock().unwrap(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn on_wayland_a_screenshot_is_taken_only_when_nothing_secret_shows() {
    let dir = std::env::temp_dir().join(format!("deskmage-cap-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    // Nothing secret: the portal's picture, cropped at its scale.
    let file = dir.join("shot.png");
    png(&file);
    let (cap, _server) = portal_capture(&plain_desktop("Text Editor"), file.clone());
    let f = cap
        .screenshot(Rect::new(1.0, 0.0, 1.0, 1.0), &SecureFieldMask::new())
        .await
        .unwrap();
    assert_eq!((f.width(), f.height()), (2, 2));
    assert_eq!(f.pixel(0, 0)[..3], [2, 2, 2]);
    assert!(!file.exists());
    assert!(matches!(
        cap.start_frames(CaptureConfig::default(), router()),
        Err(PlatformError::Unsupported(_))
    ));

    // A secure field the caller knows of: refused before any picture.
    let mut mask = SecureFieldMask::new();
    mask.add(Rect::new(0.0, 0.0, 1.0, 1.0));
    let file = dir.join("never.png");
    png(&file);
    let (cap, _server) = portal_capture(&plain_desktop("Text Editor"), file.clone());
    assert!(matches!(
        cap.screenshot(Rect::new(0.0, 0.0, 2.0, 1.0), &mask).await,
        Err(PlatformError::PermissionDenied(_))
    ));
    // A password field on screen, or a password manager open: refused.
    let (cap, _server) = portal_capture(&desktop(), file.clone());
    assert!(matches!(
        cap.screenshot(Rect::new(0.0, 0.0, 2.0, 1.0), &SecureFieldMask::new())
            .await,
        Err(PlatformError::PermissionDenied(_))
    ));
    let (cap, _server) = portal_capture(&plain_desktop("KeePassXC"), file.clone());
    match cap
        .screenshot(Rect::new(0.0, 0.0, 2.0, 1.0), &SecureFieldMask::new())
        .await
    {
        Err(PlatformError::PermissionDenied(m)) => assert!(m.contains("KeePassXC"), "{m}"),
        other => panic!("{other:?}"),
    }
    // No portal call was made for any refusal: the picture is still there.
    assert!(file.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// XWayland whose desktop never got to run it takes the call, and that is
/// all. Without a limit, deskmage would hang there without a word.
#[test]
fn an_x_server_that_takes_the_call_and_says_nothing_is_given_up() {
    let (here, _server) = std::os::unix::net::UnixStream::pair().unwrap();
    let connect = move || {
        let (stream, _) = DefaultStream::from_unix_stream(here).unwrap();
        RustConnection::connect_to_stream(stream, 0).map(|c| (c, 0))
    };
    let given_up = connect_within(Duration::from_millis(50), connect);
    let Err(PlatformError::Timeout(why)) = given_up else {
        panic!("it did not give up");
    };
    assert!(why.starts_with("the X server at"), "{why}");
}

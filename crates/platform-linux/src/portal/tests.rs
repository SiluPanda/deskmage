//! The portal clients against a fake xdg-desktop-portal over a socket
//! pair. The fake answers as a fast portal can: its Response signal goes
//! out before the call's reply, so a client that subscribed late would
//! miss it.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use zbus::{Connection, OwnedObjectPath, OwnedVariant, Variant, fdo};

use super::*;
use crate::dbus::testing::pair;

pub(crate) type Log = Arc<Mutex<Vec<String>>>;

fn opt_str(o: &HashMap<String, OwnedVariant>, k: &str) -> String {
    o.get(k)
        .and_then(|v| String::try_from(v.clone()).ok())
        .unwrap_or_default()
}

async fn answer(
    conn: &Connection,
    options: &HashMap<String, OwnedVariant>,
    code: u32,
    results: HashMap<String, OwnedVariant>,
) -> fdo::Result<OwnedObjectPath> {
    let path = request_path("p2p", &opt_str(options, "handle_token"));
    conn.emit_signal(
        None::<&str>,
        path.as_str(),
        "org.freedesktop.portal.Request",
        "Response",
        &(code, results),
    )
    .await
    .map_err(|e| fdo::Error::Failed(e.to_string()))?;
    Ok(OwnedObjectPath::try_from(path).unwrap())
}

fn owned(v: Variant<'_>) -> OwnedVariant {
    OwnedVariant::try_from(v).unwrap()
}

struct Screenshot {
    file: PathBuf,
    log: Log,
    /// The desktop asks whether apps may take one, until then.
    answered: Option<Arc<tokio::sync::Notify>>,
}

#[zbus::interface(name = "org.freedesktop.portal.Screenshot")]
impl Screenshot {
    async fn screenshot(
        &self,
        _parent_window: String,
        options: HashMap<String, OwnedVariant>,
        #[zbus(connection)] conn: &Connection,
    ) -> fdo::Result<OwnedObjectPath> {
        let interactive = options
            .get("interactive")
            .and_then(|v| bool::try_from(v.clone()).ok());
        self.log
            .lock()
            .unwrap()
            .push(format!("Screenshot interactive={interactive:?}"));
        if let Some(a) = &self.answered {
            a.notified().await;
        }
        // A space in the name, as GNOME's "Screenshot from …" has.
        let uri = format!(
            "file://{}",
            self.file.display().to_string().replace(' ', "%20")
        );
        let results = HashMap::from([("uri".to_string(), owned(Variant::from(uri)))]);
        answer(conn, &options, 0, results).await
    }
}

/// What the fake remembers its first answer by, and its second.
const FIRST: &str = "0b7e5a4c-54a1-4b5e-9d4b-6f1f0f6d2a11";
const SECOND: &str = "0b7e5a4c-54a1-4b5e-9d4b-6f1f0f6d2a12";

struct Remote {
    log: Log,
    start_code: u32,
    /// The user turned on nothing in the dialog.
    nothing_allowed: bool,
    /// The dialog is open until then.
    answered: Option<Arc<tokio::sync::Notify>>,
    /// The same for the question about screenshots.
    pictures_allowed: Option<Arc<tokio::sync::Notify>>,
    /// The next session starts with this token.
    next: Mutex<Option<&'static str>>,
    screens: Screens,
    /// It is KDE's portal, with this KWin.
    kwin: Option<crate::kwin::tests::Fake>,
}

fn session_of(options: &HashMap<String, OwnedVariant>) -> String {
    session_path("p2p", &opt_str(options, "session_handle_token"))
}

#[zbus::interface(name = "org.freedesktop.portal.RemoteDesktop")]
impl Remote {
    async fn create_session(
        &self,
        options: HashMap<String, OwnedVariant>,
        #[zbus(connection)] conn: &Connection,
    ) -> fdo::Result<OwnedObjectPath> {
        let session = session_of(&options);
        self.log.lock().unwrap().push("CreateSession".into());
        let results =
            HashMap::from([("session_handle".to_string(), owned(Variant::from(session)))]);
        answer(conn, &options, 0, results).await
    }

    async fn select_devices(
        &self,
        session: OwnedObjectPath,
        options: HashMap<String, OwnedVariant>,
        #[zbus(connection)] conn: &Connection,
    ) -> fdo::Result<OwnedObjectPath> {
        let number = |k: &str| options.get(k).and_then(|v| u32::try_from(v.clone()).ok());
        self.log.lock().unwrap().push(format!(
            "SelectDevices {} {:?} persist={:?} restore={}",
            session.as_str().rsplit('/').nth(1).unwrap(),
            number("types"),
            number("persist_mode"),
            opt_str(&options, "restore_token"),
        ));
        *self.next.lock().unwrap() = match opt_str(&options, "restore_token").as_str() {
            "" => Some(FIRST),
            FIRST => Some(SECOND),
            _ => None,
        };
        answer(conn, &options, 0, HashMap::new()).await
    }

    async fn start(
        &self,
        _session: OwnedObjectPath,
        _parent: String,
        options: HashMap<String, OwnedVariant>,
        #[zbus(connection)] conn: &Connection,
    ) -> fdo::Result<OwnedObjectPath> {
        self.log.lock().unwrap().push("Start".into());
        if let Some(a) = &self.answered {
            a.notified().await;
        }
        let stream = |node: u32, x: i32, y: i32, w: i32, h: i32| {
            (
                node,
                HashMap::from([
                    ("position".to_string(), owned(Variant::from((x, y)))),
                    ("size".to_string(), owned(Variant::from((w, h)))),
                ]),
            )
        };
        let streams = vec![
            stream(42, 0, 0, 1920, 1080),
            stream(43, 1920, 0, 1280, 1024),
        ];
        let devices = if self.nothing_allowed {
            0
        } else {
            KEYBOARD | POINTER
        };
        let mut results = HashMap::from([
            ("devices".to_string(), owned(Variant::from(devices))),
            ("streams".to_string(), owned(Variant::from(streams))),
        ]);
        if let Some(t) = *self.next.lock().unwrap() {
            results.insert("restore_token".into(), owned(Variant::from(t)));
        }
        answer(conn, &options, self.start_code, results).await
    }

    fn notify_keyboard_keysym(
        &self,
        _session: OwnedObjectPath,
        _options: HashMap<String, OwnedVariant>,
        keysym: i32,
        state: u32,
    ) {
        self.log
            .lock()
            .unwrap()
            .push(format!("Keysym {keysym:#x} {state}"));
    }

    fn notify_keyboard_keycode(
        &self,
        _session: OwnedObjectPath,
        _options: HashMap<String, OwnedVariant>,
        keycode: i32,
        state: u32,
    ) {
        let line = format!("Keycode {keycode} {state}");
        self.log.lock().unwrap().push(line);
    }

    fn notify_pointer_motion_absolute(
        &self,
        _session: OwnedObjectPath,
        _options: HashMap<String, OwnedVariant>,
        stream: u32,
        x: f64,
        y: f64,
    ) {
        self.log
            .lock()
            .unwrap()
            .push(format!("MotionAbsolute {stream} {x} {y}"));
    }

    fn notify_pointer_motion(
        &self,
        _session: OwnedObjectPath,
        _options: HashMap<String, OwnedVariant>,
        dx: f64,
        dy: f64,
    ) {
        self.log.lock().unwrap().push(format!("Motion {dx} {dy}"));
        if let Some(kwin) = &self.kwin {
            let mut k = kwin.0.lock().unwrap();
            let pushed = k.pushed.pop().unwrap_or_default();
            k.at = (k.at.0 + dx + pushed.0, k.at.1 + dy + pushed.1);
        }
    }

    fn notify_pointer_button(
        &self,
        _session: OwnedObjectPath,
        _options: HashMap<String, OwnedVariant>,
        button: i32,
        state: u32,
    ) {
        self.log
            .lock()
            .unwrap()
            .push(format!("Button {button:#x} {state}"));
    }

    fn notify_pointer_axis_discrete(
        &self,
        _session: OwnedObjectPath,
        _options: HashMap<String, OwnedVariant>,
        axis: u32,
        steps: i32,
    ) {
        let step = format!("Wheel {axis} {steps}");
        self.log.lock().unwrap().push(step);
    }
}

struct Cast {
    log: Log,
}

#[zbus::interface(name = "org.freedesktop.portal.ScreenCast")]
impl Cast {
    async fn select_sources(
        &self,
        _session: OwnedObjectPath,
        options: HashMap<String, OwnedVariant>,
        #[zbus(connection)] conn: &Connection,
    ) -> fdo::Result<OwnedObjectPath> {
        let types = options
            .get("types")
            .and_then(|v| u32::try_from(v.clone()).ok());
        self.log
            .lock()
            .unwrap()
            .push(format!("SelectSources {types:?}"));
        answer(conn, &options, 0, HashMap::new()).await
    }
}

/// GNOME's screens: their corner and scale. `None`: another desktop.
type Screens = Arc<Mutex<Option<(u32, Vec<(i32, i32, f64)>)>>>;

struct Displays(Screens);

#[zbus::interface(name = "org.gnome.Mutter.DisplayConfig")]
impl Displays {
    fn get_current_state(&self) -> fdo::Result<super::Displays> {
        let screens = self.0.lock().unwrap().clone();
        let (layout, all) =
            screens.ok_or_else(|| fdo::Error::ServiceUnknown("no such name".into()))?;
        let monitor = |i: usize| (format!("DP-{i}"), String::new(), String::new(), "0".into());
        let mode = (
            "2880x1800@60".to_string(),
            2880,
            1800,
            60.0,
            2.0,
            vec![1.0, 1.5, 2.0],
            HashMap::from([("is-current".to_string(), owned(Variant::from(true)))]),
        );
        let connected = (0..all.len()).map(|i| (monitor(i), vec![mode.clone()], HashMap::new()));
        let laid_out = all
            .iter()
            .enumerate()
            .map(|(i, &(x, y, scale))| (x, y, scale, 0, i == 0, vec![monitor(i)], HashMap::new()));
        let about = HashMap::from([("layout-mode".to_string(), owned(Variant::from(layout)))]);
        Ok((7, connected.collect(), laid_out.collect(), about))
    }
}

struct Session {
    log: Log,
}

#[zbus::interface(name = "org.freedesktop.portal.Session")]
impl Session {
    fn close(&self) {
        self.log.lock().unwrap().push("Close".into());
    }
}

pub(crate) async fn portal(file: PathBuf, start_code: u32) -> (Connection, Connection, Log) {
    portal_with(file, start_code, |_| {}).await
}

/// One that asks the user about each screenshot, until it is notified.
pub(crate) async fn portal_that_asks(
    file: PathBuf,
    allowed: Arc<tokio::sync::Notify>,
) -> (Connection, Connection, Log) {
    portal_with(file, 0, |r| r.pictures_allowed = Some(allowed)).await
}

async fn portal_with(
    file: PathBuf,
    start_code: u32,
    set: impl FnOnce(&mut Remote),
) -> (Connection, Connection, Log) {
    let log: Log = Arc::default();
    let mut remote = Remote {
        log: log.clone(),
        start_code,
        nothing_allowed: false,
        answered: None,
        pictures_allowed: None,
        next: Mutex::new(None),
        screens: Arc::default(),
        kwin: None,
    };
    set(&mut remote);
    let kwin = remote.kwin.clone();
    let screens = Displays(remote.screens.clone());
    let l = log.clone();
    let (client, server) = pair(move |b| {
        let b = match &kwin {
            Some(k) => crate::kwin::tests::serve(b, k),
            None => b,
        };
        b.serve_at(
            PATH,
            Screenshot {
                file,
                log: l.clone(),
                answered: remote.pictures_allowed.clone(),
            },
        )
        .serve_at(PATH, remote)
        .serve_at(PATH, Cast { log: l.clone() })
        .serve_at_fallback(format!("{PATH}/session"), Session { log: l })
        .serve_at(DISPLAYS_PATH, screens)
    })
    .await;
    (client, server, log)
}

fn png_file(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("deskmage-portal-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    let mut bytes = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut bytes, 2, 1);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().unwrap();
        // Red, then half-transparent blue.
        w.write_image_data(&[255, 0, 0, 255, 0, 0, 255, 128])
            .unwrap();
    }
    std::fs::write(&path, bytes).unwrap();
    path
}

#[tokio::test]
async fn a_screenshot_is_read_as_bgra_and_its_file_deleted() {
    let file = png_file("Screenshot from today.png");
    let (client, _server, log) = portal(file.clone(), 0).await;
    let img = screenshot(&client, || panic!("nobody was asked"))
        .await
        .unwrap();
    assert_eq!((img.width, img.height), (2, 1));
    assert_eq!(img.bgra, [0, 0, 255, 255, 255, 0, 0, 128]);
    assert!(!file.exists(), "the unmasked picture stays on disk");
    assert_eq!(*log.lock().unwrap(), ["Screenshot interactive=Some(false)"]);
    // Its folder, empty now, is the test's own.
    std::fs::remove_dir(file.parent().unwrap()).unwrap();
}

#[tokio::test]
async fn a_remote_desktop_session_places_the_pointer_on_the_right_screen() {
    let (client, _server, log) = portal(PathBuf::new(), 0).await;
    let mut s = RemoteSession::start(&client, None, || {}).await.unwrap();
    assert_eq!(s.devices, KEYBOARD | POINTER);
    assert_eq!(s.streams.len(), 2);
    s.move_to(100.0, 200.0).await.unwrap();
    s.move_to(2000.0, 10.5).await.unwrap();
    s.button(BTN_LEFT, true).await.unwrap();
    s.button(BTN_LEFT, false).await.unwrap();
    s.key(0xff0d, true).await.unwrap();
    s.key(0xff0d, false).await.unwrap();
    s.scroll(-1, 3).await.unwrap();
    // On none that the user chose: refused, not sent somewhere else. The way
    // to choose again is said.
    let off = s.move_to(-5.0, 5.0).await;
    assert!(
        matches!(&off, Err(PlatformError::Unsupported(m)) if m.ends_with("not shared with deskmage")),
        "{off:?}"
    );
    s.kept = Some("/data/remote-desktop".into());
    let off = s.move_to(-5.0, 5.0).await;
    assert!(
        matches!(&off, Err(PlatformError::Unsupported(m)) if m.contains("delete /data/remote-desktop,")),
        "{off:?}"
    );
    s.close().await.unwrap();
    let log = log.lock().unwrap().clone();
    let session_token = log[1].split(' ').nth(1).unwrap().to_string();
    assert!(session_token.starts_with("p2p"), "{log:?}");
    assert_eq!(
        log,
        [
            "CreateSession".to_string(),
            format!("SelectDevices {session_token} Some(3) persist=Some(2) restore="),
            "SelectSources Some(1)".into(),
            "Start".into(),
            "MotionAbsolute 42 100 200".into(),
            "MotionAbsolute 43 80 10.5".into(),
            "Button 0x110 1".into(),
            "Button 0x110 0".into(),
            "Keysym 0xff0d 1".into(),
            "Keysym 0xff0d 0".into(),
            "Wheel 0 3".into(),
            "Wheel 1 -1".into(),
            "Close".into(),
        ]
    );
}

/// KDE lets the pointer move without a screen being shared, and KWin tells
/// where it is.
#[tokio::test]
async fn on_kde_the_pointer_goes_the_way_from_where_it_is() {
    let kwin = crate::kwin::tests::Fake::default();
    {
        let mut k = kwin.0.lock().unwrap();
        k.at = (720.0, 450.0);
        k.screens = vec![
            Rect::new(0.0, 0.0, 1440.0, 900.0),
            Rect::new(1440.0, 0.0, 1280.0, 720.0),
        ];
        k.about = "KWin version: 6.6.7".into();
    }
    let theirs = kwin.clone();
    let (client, _server, log) =
        portal_with(PathBuf::new(), 0, move |r| r.kwin = Some(theirs)).await;
    let take = || std::mem::take(&mut *log.lock().unwrap());
    let s = RemoteSession::start(&client, None, || {}).await.unwrap();
    let asked = take();
    assert!(
        !asked.iter().any(|l| l.contains("SelectSources")),
        "{asked:?}"
    );
    let screens: Vec<_> = s.streams.iter().map(|s| (s.x, s.y, s.w, s.h)).collect();
    assert_eq!(screens, [(0, 0, 1440, 900), (1440, 0, 1280, 720)]);
    s.move_to(700.0, 400.0).await.unwrap();
    assert_eq!(take(), ["Motion -20 -50"]);
    // It is there: nothing jumps between the move and the button.
    s.move_to(700.0, 400.0).await.unwrap();
    s.move_to(1500.5, 10.25).await.unwrap();
    assert_eq!(take(), ["Motion 800.5 -389.75"]);
    let at = s.pointer_at().await.unwrap().unwrap();
    assert_eq!((at.x, at.y), (1501.0, 10.0));
    // The user moves it in between.
    kwin.0.lock().unwrap().pushed = vec![(30.0, -7.0)];
    s.move_to(100.0, 100.0).await.unwrap();
    assert_eq!(take().len(), 2);
    assert_eq!(
        s.pointer_at().await.unwrap(),
        Some(Point::new(100.0, 100.0))
    );
    // It is held elsewhere: no click then.
    kwin.0.lock().unwrap().pushed = vec![(30.0, 0.0); 9];
    assert!(s.move_to(200.0, 100.0).await.is_err());
    kwin.0.lock().unwrap().pushed.clear();
    take();
    // The second screen is lower than the first.
    for (x, y) in [(1500.0, 800.0), (-5.0, 5.0)] {
        let off = s.move_to(x, y).await;
        assert!(
            matches!(off, Err(PlatformError::OffScreen { .. })),
            "{off:?}"
        );
        assert_eq!(s.reaches(x, y).await, off);
    }
    s.reaches(1500.0, 700.0).await.unwrap();
    // A click of the wheel is 15 pixels there.
    s.scroll(-1, 3).await.unwrap();
    assert_eq!(take(), ["Wheel 0 45", "Wheel 1 -15"]);
}

/// GNOME divides the position by the scale, so it is not told one there.
#[tokio::test]
async fn on_a_scaled_screen_the_pointer_goes_the_way_from_the_corner() {
    let screens: Screens = Arc::default();
    let set = |layout, first| {
        *screens.lock().unwrap() = Some((layout, vec![(0, 0, first), (1920, 0, 2.0)]));
    };
    set(1, 1.0);
    let theirs = screens.clone();
    let (client, _server, log) = portal_with(PathBuf::new(), 0, move |r| r.screens = theirs).await;
    let take = || std::mem::take(&mut *log.lock().unwrap());
    let s = RemoteSession::start(&client, None, || {}).await.unwrap();
    take();
    // The first one is not scaled.
    s.move_to(100.0, 200.0).await.unwrap();
    assert_eq!(take(), ["MotionAbsolute 42 100 200"]);
    // The other is. A click does not move with the button down, and a drag
    // goes straight on.
    s.move_to(2000.0, 10.5).await.unwrap();
    s.button(BTN_LEFT, true).await.unwrap();
    s.move_to(2000.0, 10.5).await.unwrap();
    s.button(BTN_LEFT, false).await.unwrap();
    let there = ["MotionAbsolute 43 1 1", "Motion 79.5 10"];
    let click = [there[0], there[1], "Button 0x110 1", "Button 0x110 0"];
    assert_eq!(take(), click);
    s.move_to(2000.0, 10.5).await.unwrap();
    s.button(BTN_LEFT, true).await.unwrap();
    s.move_to(2100.0, 50.0).await.unwrap();
    s.move_to(2110.0, 50.0).await.unwrap();
    s.button(BTN_LEFT, false).await.unwrap();
    let drag = ["Motion 100 39.5", "Motion 10 0"];
    let drag = [click[0], click[1], click[2], drag[0], drag[1], click[3]];
    assert_eq!(take(), drag);

    // Another scale: what is known of the screens is not right any more.
    set(1, 1.5);
    let changed = s.move_to(100.0, 200.0).await;
    assert!(
        matches!(&changed, Err(PlatformError::Unsupported(m)) if m.contains("changed")),
        "{changed:?}"
    );
    assert_eq!(take(), [""; 0]);

    // Laid out in pixels, there is nothing to divide by.
    set(PHYSICAL, 1.0);
    let s = RemoteSession::start(&client, None, || {}).await.unwrap();
    take();
    s.move_to(2000.0, 10.5).await.unwrap();
    assert_eq!(take(), ["MotionAbsolute 43 80 10.5"]);
}

#[tokio::test]
async fn a_cancelled_dialog_is_a_refusal() {
    let (client, _server, _log) = portal(PathBuf::new(), 1).await;
    match RemoteSession::start(&client, None, || {}).await {
        Err(PlatformError::PermissionDenied(m)) => assert!(m.contains("cancelled"), "{m}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn request_paths_follow_the_portal_spec() {
    assert_eq!(sender_part(":1.42"), "1_42");
    assert_eq!(
        request_path("1_42", "t1"),
        "/org/freedesktop/portal/desktop/request/1_42/t1"
    );
    assert_eq!(
        session_path("1_42", "s1"),
        "/org/freedesktop/portal/desktop/session/1_42/s1"
    );
    let (a, b) = (token("req"), token("req"));
    assert_ne!(a, b);
    for t in [a, b] {
        assert!(
            t.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
            "{t}"
        );
        assert!(OwnedObjectPath::try_from(request_path("1_42", &t)).is_ok());
    }
}

#[test]
fn response_codes_are_success_cancelled_or_failed() {
    assert!(outcome("Start", 0, HashMap::new()).is_ok());
    assert!(matches!(
        outcome("Start", 1, HashMap::new()),
        Err(PlatformError::PermissionDenied(_))
    ));
    assert!(matches!(
        outcome("Start", 2, HashMap::new()),
        Err(PlatformError::Backend(_))
    ));
}

#[test]
fn file_addresses_are_decoded_and_others_refused() {
    assert_eq!(
        file_uri_path("file:///home/u/Pictures/Screenshot%20from%202026.png").unwrap(),
        PathBuf::from("/home/u/Pictures/Screenshot from 2026.png")
    );
    assert_eq!(
        file_uri_path("file://localhost/tmp/a%2Fb").unwrap(),
        PathBuf::from("/tmp/a/b")
    );
    assert!(file_uri_path("https://example.com/x.png").is_err());
    assert!(file_uri_path("file://server/share/x.png").is_err());
}

#[test]
fn every_png_kind_decodes_to_bgra() {
    let encode = |color: png::ColorType, data: &[u8]| {
        let mut bytes = Vec::new();
        let mut enc = png::Encoder::new(&mut bytes, 1, 1);
        enc.set_color(color);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().unwrap().write_image_data(data).unwrap();
        bytes
    };
    let px = |c, d: &[u8]| decode_png(&encode(c, d)).unwrap().bgra;
    assert_eq!(px(png::ColorType::Rgb, &[10, 20, 30]), [30, 20, 10, 255]);
    assert_eq!(px(png::ColorType::Grayscale, &[7]), [7, 7, 7, 255]);
    assert_eq!(px(png::ColorType::GrayscaleAlpha, &[7, 9]), [7, 7, 7, 9]);
    assert!(decode_png(b"not a png").is_err());
}

/// The desktop asks once. Its answer stands for one more session, which
/// gives the next: each token is good for one.
#[tokio::test]
async fn the_answer_to_the_dialog_is_remembered_from_session_to_session() {
    let dir = std::env::temp_dir().join(format!("deskmage-remembered-{}", std::process::id()));
    let file = dir.join("deskmage/remote-desktop");
    let remembered = Remembered::at(file.clone());
    assert_eq!(remembered.read(), None);
    let (client, _server, log) = portal(PathBuf::new(), 0).await;
    let start = async |restore| {
        let s = RemoteSession::start(&client, restore, || {}).await.unwrap();
        let asked = log.lock().unwrap().drain(..).nth(1).unwrap();
        (s.restore, asked.rsplit_once(' ').unwrap().1.to_string())
    };
    let (next, sent) = start(remembered.read()).await;
    assert_eq!((next.as_deref(), sent.as_str()), (Some(FIRST), "restore="));
    remembered.keep(next.as_deref()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let (next, sent) = start(remembered.read()).await;
    assert_eq!(next.as_deref(), Some(SECOND));
    assert_eq!(sent, format!("restore={FIRST}"));
    remembered.keep(next.as_deref()).unwrap();
    assert_eq!(remembered.read().as_deref(), Some(SECOND));
    // The desktop did not remember it this time: the file goes.
    let (next, _) = start(remembered.read()).await;
    assert_eq!(next, None);
    remembered.keep(None).unwrap();
    assert!(!file.exists());
    remembered.keep(None).unwrap();
    // What is no token would fail the call.
    let (_, sent) = start(Some("not a token".into())).await;
    assert_eq!(sent, "restore=");
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn an_open_dialog_is_explained_and_one_without_the_switch_says_which() {
    let answered = Arc::new(tokio::sync::Notify::new());
    let gate = answered.clone();
    let (client, _server, _log) = portal_with(PathBuf::new(), 0, move |r| {
        r.answered = Some(gate);
        r.nothing_allowed = true;
    })
    .await;
    // The user reads the explanation, then answers.
    let s = RemoteSession::start(&client, None, move || answered.notify_one()).await;
    match s {
        Err(PlatformError::PermissionDenied(m)) => {
            assert!(m.contains("Allow Remote Interaction"), "{m}");
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_desktop_that_is_busy_with_a_question_of_its_own_is_told_of() {
    // KDE's portal answers no call while one of its own dialogs is open.
    let never = Arc::new(tokio::sync::Notify::new());
    let (client, _server, _log) = portal_that_asks(PathBuf::new(), never).await;
    match screenshot(&client, || {}).await {
        Err(PlatformError::Timeout(m)) => assert!(m.contains("another question"), "{m}"),
        other => panic!("{:?}", other.map(drop)),
    }
}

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
    /// The next session starts with this token.
    next: Mutex<Option<&'static str>>,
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

    fn notify_pointer_axis(
        &self,
        _session: OwnedObjectPath,
        options: HashMap<String, OwnedVariant>,
        dx: f64,
        dy: f64,
    ) {
        let finish = options
            .get("finish")
            .and_then(|v| bool::try_from(v.clone()).ok());
        self.log
            .lock()
            .unwrap()
            .push(format!("Axis {dx} {dy} finish={finish:?}"));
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
        next: Mutex::new(None),
    };
    set(&mut remote);
    let l = log.clone();
    let (client, server) = pair(move |b| {
        b.serve_at(
            PATH,
            Screenshot {
                file,
                log: l.clone(),
            },
        )
        .serve_at(PATH, remote)
        .serve_at(PATH, Cast { log: l.clone() })
        .serve_at_fallback(format!("{PATH}/session"), Session { log: l })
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
    let img = screenshot(&client).await.unwrap();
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
    let s = RemoteSession::start(&client, None, || {}).await.unwrap();
    assert_eq!(s.devices, KEYBOARD | POINTER);
    assert_eq!(s.streams.len(), 2);
    s.move_to(100.0, 200.0).await.unwrap();
    s.move_to(2000.0, 10.5).await.unwrap();
    s.button(BTN_LEFT, true).await.unwrap();
    s.button(BTN_LEFT, false).await.unwrap();
    s.key(0xff0d, true).await.unwrap();
    s.key(0xff0d, false).await.unwrap();
    s.scroll(0.0, 120.0).await.unwrap();
    // Off every screen: refused, not sent somewhere else.
    assert!(matches!(
        s.move_to(-5.0, 5.0).await,
        Err(PlatformError::Unsupported(_))
    ));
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
            "Axis 0 120 finish=Some(true)".into(),
            "Close".into(),
        ]
    );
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

//! xdg-desktop-portal, the Wayland way in: the Screenshot portal for
//! pictures, and a RemoteDesktop session for input. The session also
//! selects a screen-cast source of every monitor, so the pointer can be
//! placed at a position on screen (`NotifyPointerMotionAbsolute` needs a
//! stream); its video is never read.
//!
//! A portal call returns a Request object at once and answers later with
//! its `Response` signal, after any dialog. deskmage subscribes to the
//! path the answer will come on before calling (the path is the caller's
//! unique name and a token it chose), so no answer is missed.

use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use deskmage_core::platform::{PlatformError, PlatformResult};
use zbus::{Connection, OwnedObjectPath, OwnedVariant, Variant};

use crate::dbus::{call, from_zbus, next_message};

pub const BUS: &str = "org.freedesktop.portal.Desktop";
pub const PATH: &str = "/org/freedesktop/portal/desktop";
const REQUEST: &str = "org.freedesktop.portal.Request";
const SESSION: &str = "org.freedesktop.portal.Session";
pub const SCREENSHOT: &str = "org.freedesktop.portal.Screenshot";
pub const REMOTE_DESKTOP: &str = "org.freedesktop.portal.RemoteDesktop";
pub const SCREEN_CAST: &str = "org.freedesktop.portal.ScreenCast";

/// Device types (`SelectDevices`).
pub const KEYBOARD: u32 = 1;
pub const POINTER: u32 = 2;
/// Source type (`SelectSources`).
pub const MONITOR: u32 = 1;
/// `BTN_LEFT` and friends: buttons are evdev codes.
pub const BTN_LEFT: i32 = 0x110;
pub const BTN_RIGHT: i32 = 0x111;
pub const BTN_MIDDLE: i32 = 0x112;

/// How long a request may wait on the user (a permission dialog).
pub const USER_TIMEOUT: Duration = Duration::from_secs(120);
/// The desktop answers sooner than this when it asks nobody.
const UNASKED: Duration = Duration::from_millis(700);
/// The permission holds until the user takes it back (`SelectDevices`).
const UNTIL_REVOKED: u32 = 2;

/// A request's results.
pub type Results = HashMap<String, OwnedVariant>;

/// A unique name as a path element: `:1.42` → `1_42`.
pub fn sender_part(unique: &str) -> String {
    unique.trim_start_matches(':').replace('.', "_")
}

pub fn request_path(sender: &str, token: &str) -> String {
    format!("{PATH}/request/{sender}/{token}")
}

pub fn session_path(sender: &str, token: &str) -> String {
    format!("{PATH}/session/{sender}/{token}")
}

/// A fresh token: an object-path element, unique in this process and not
/// guessable from outside it.
pub fn token(kind: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(n);
    format!("deskmage_{kind}_{n}_{:016x}", h.finish())
}

/// The path element this connection's requests use. A peer-to-peer
/// connection (tests) has no unique name.
fn sender(conn: &Connection) -> String {
    conn.unique_name()
        .map(|n| sender_part(n.as_str()))
        .unwrap_or_else(|| "p2p".into())
}

async fn responses(conn: &Connection, path: &str) -> PlatformResult<zbus::MessageStream> {
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface(REQUEST)
        .member("Response")
        .path(path)
        .build()
        .map_err(|e| PlatformError::Backend(format!("match rule: {e}")))?;
    zbus::MessageStream::for_match_rule(rule, conn, None)
        .await
        .map_err(|e| from_zbus(e, "AddMatch"))
}

/// What a `Response` code means.
pub fn outcome(method: &str, code: u32, results: Results) -> PlatformResult<Results> {
    match code {
        0 => Ok(results),
        1 => Err(PlatformError::PermissionDenied(format!(
            "{method} was cancelled in the desktop's dialog"
        ))),
        _ => Err(PlatformError::Backend(format!(
            "the desktop portal could not {method}"
        ))),
    }
}

/// Call `iface.method` with the body `make(token)` (which puts the token
/// in its options as `handle_token`) and wait for the answer.
pub async fn request<B>(
    conn: &Connection,
    iface: &str,
    method: &str,
    make: impl FnOnce(String) -> B,
) -> PlatformResult<Results>
where
    B: serde::Serialize + zbus::DynamicType,
{
    let tok = token("req");
    let expected = request_path(&sender(conn), &tok);
    let mut answers = responses(conn, &expected).await?;
    let handle: OwnedObjectPath = call(conn, BUS, PATH, iface, method, &make(tok))
        .await
        .map_err(|e| match e {
            PlatformError::ElementGone => PlatformError::Unsupported(
                "no desktop portal is running (install xdg-desktop-portal and your \
                     desktop's backend for it)"
                    .into(),
            ),
            e => e,
        })?;
    if handle.as_str() != expected {
        // A portal before 0.9 chooses its own path: listen there.
        answers = responses(conn, handle.as_str()).await?;
    }
    let msg = match tokio::time::timeout(USER_TIMEOUT, next_message(&mut answers)).await {
        Ok(Some(Ok(m))) => m,
        Ok(_) => {
            return Err(PlatformError::Backend(
                "the desktop portal went away".into(),
            ));
        }
        Err(_) => {
            let _: PlatformResult<()> =
                call(conn, BUS, handle.as_str(), REQUEST, "Close", &()).await;
            return Err(PlatformError::Timeout(format!(
                "{method}: the desktop's dialog was not answered"
            )));
        }
    };
    let (code, results): (u32, Results) = msg
        .body()
        .deserialize()
        .map_err(|e| PlatformError::Backend(format!("{method} response: {e}")))?;
    outcome(method, code, results)
}

fn options(token: String) -> HashMap<&'static str, Variant<'static>> {
    HashMap::from([("handle_token", Variant::from(token))])
}

fn get<T>(r: &Results, key: &str) -> Option<T>
where
    T: TryFrom<OwnedVariant>,
{
    r.get(key).and_then(|v| T::try_from(v.clone()).ok())
}

/// A decoded picture, top row first, 4 bytes a pixel (B, G, R, A).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// Decode a PNG to BGRA.
pub fn decode_png(bytes: &[u8]) -> PlatformResult<Image> {
    let bad = |e: &dyn std::fmt::Display| PlatformError::Backend(format!("screenshot image: {e}"));
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(|e| bad(&e))?;
    let size = reader
        .output_buffer_size()
        .ok_or_else(|| bad(&"too large"))?;
    let mut buf = vec![0; size];
    let info = reader.next_frame(&mut buf).map_err(|e| bad(&e))?;
    let (w, h) = (info.width as usize, info.height as usize);
    let channels = match info.color_type {
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Indexed => return Err(bad(&"an indexed image was not expanded")),
    };
    let mut bgra = Vec::with_capacity(w * h * 4);
    for row in buf.chunks(info.line_size).take(h) {
        for px in row.chunks(channels).take(w) {
            let (r, g, b, a) = match *px {
                [v] => (v, v, v, 255),
                [v, a] => (v, v, v, a),
                [r, g, b] => (r, g, b, 255),
                [r, g, b, a] => (r, g, b, a),
                _ => unreachable!(),
            };
            bgra.extend_from_slice(&[b, g, r, a]);
        }
    }
    Ok(Image {
        width: info.width,
        height: info.height,
        bgra,
    })
}

fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// What stands for the answer that the desktop remembers, in a file that
/// only the user can read. It is good for one session, which gives the next.
#[derive(Clone, Debug)]
pub struct Remembered(PathBuf);

impl Remembered {
    pub fn at(path: PathBuf) -> Self {
        Remembered(path)
    }

    pub fn read(&self) -> Option<String> {
        let s = std::fs::read_to_string(&self.0).ok()?;
        Some(s.trim().to_string())
    }

    /// Keep `token` for the next session, or forget the last one.
    pub fn keep(&self, token: Option<&str>) -> std::io::Result<()> {
        if let Err(e) = std::fs::remove_file(&self.0)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(e);
        }
        let Some(token) = token else {
            return Ok(());
        };
        if let Some(dir) = self.0.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut how = std::fs::OpenOptions::new();
        how.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut how, 0o600);
        std::io::Write::write_all(&mut how.open(&self.0)?, token.as_bytes())
    }
}

/// The local path of a `file://` URI, percent-decoded.
pub fn file_uri_path(uri: &str) -> PlatformResult<PathBuf> {
    let rest = uri
        .strip_prefix("file://")
        .ok_or_else(|| PlatformError::Backend(format!("not a file address: {uri}")))?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    if !rest.starts_with('/') {
        return Err(PlatformError::Backend(format!("not a local file: {uri}")));
    }
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(v) = bytes
                .get(i + 1..i + 3)
                .and_then(|h| std::str::from_utf8(h).ok())
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Ok(PathBuf::from(std::ffi::OsString::from_vec(out)))
    }
    #[cfg(not(unix))]
    Ok(PathBuf::from(String::from_utf8_lossy(&out).into_owned()))
}

/// Take a screenshot of the whole desktop without a dialog
/// (`interactive` off). The desktop writes it to a file; deskmage reads
/// it and deletes it, so the unmasked picture does not stay on disk.
pub async fn screenshot(conn: &Connection) -> PlatformResult<Image> {
    let results = request(conn, SCREENSHOT, "Screenshot", |t| {
        let mut o = options(t);
        o.insert("modal", Variant::from(false));
        o.insert("interactive", Variant::from(false));
        ("", o)
    })
    .await?;
    let uri: String = get(&results, "uri")
        .ok_or_else(|| PlatformError::Backend("the screenshot portal gave no file".into()))?;
    let path = file_uri_path(&uri)?;
    let bytes = std::fs::read(&path);
    let _ = std::fs::remove_file(&path);
    decode_png(&bytes.map_err(|e| PlatformError::Backend(format!("{}: {e}", path.display())))?)
}

/// One monitor of a screen-cast session: its stream and where it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stream {
    pub node: u32,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Stream {
    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= f64::from(self.x)
            && y >= f64::from(self.y)
            && x < f64::from(self.x + self.w)
            && y < f64::from(self.y + self.h)
    }
}

/// `streams` (`a(ua{sv})`) from a Start response.
pub fn streams(r: &Results) -> Vec<Stream> {
    let Some(v) = r.get("streams") else {
        return Vec::new();
    };
    let Ok(list) = Vec::<(u32, HashMap<String, OwnedVariant>)>::try_from(v.clone()) else {
        return Vec::new();
    };
    list.into_iter()
        .map(|(node, props)| {
            let (x, y) = get::<(i32, i32)>(&props, "position").unwrap_or((0, 0));
            let (w, h) = get::<(i32, i32)>(&props, "size").unwrap_or((0, 0));
            Stream { node, x, y, w, h }
        })
        .collect()
}

/// A RemoteDesktop session: input the user allowed in the desktop's
/// dialog, until it is closed.
pub struct RemoteSession {
    conn: Connection,
    session: OwnedObjectPath,
    pub devices: u32,
    pub streams: Vec<Stream>,
    /// Starts the next session without a dialog, once.
    pub restore: Option<String>,
}

impl std::fmt::Debug for RemoteSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteSession")
            .field("session", &self.session.as_str())
            .field("devices", &self.devices)
            .field("streams", &self.streams)
            .finish()
    }
}

impl RemoteSession {
    /// Ask for keyboard and pointer. The desktop shows its dialog, unless
    /// `restore` stands for an answer that it remembers; `asking` is called
    /// when it does.
    pub async fn start(
        conn: &Connection,
        restore: Option<String>,
        asking: impl FnOnce(),
    ) -> PlatformResult<RemoteSession> {
        let session_token = token("session");
        let r = request(conn, REMOTE_DESKTOP, "CreateSession", |t| {
            let mut o = options(t);
            o.insert("session_handle_token", Variant::from(session_token));
            (o,)
        })
        .await?;
        let session = get::<String>(&r, "session_handle")
            .and_then(|s| OwnedObjectPath::try_from(s).ok())
            .or_else(|| get::<OwnedObjectPath>(&r, "session_handle"))
            .ok_or_else(|| PlatformError::Backend("the portal gave no session".into()))?;
        request(conn, REMOTE_DESKTOP, "SelectDevices", |t| {
            let mut o = options(t);
            o.insert("types", Variant::from(KEYBOARD | POINTER));
            // A portal older than version 2 knows neither, and asks each time.
            o.insert("persist_mode", Variant::from(UNTIL_REVOKED));
            // Anything else than a UUID would fail the call.
            if let Some(r) = restore.filter(|r| is_uuid(r)) {
                o.insert("restore_token", Variant::from(r));
            }
            (&session, o)
        })
        .await?;
        // Monitors, for absolute pointer positions. A desktop without
        // screen casting still allows keys and relative motion.
        let _ = request(conn, SCREEN_CAST, "SelectSources", |t| {
            let mut o = options(t);
            o.insert("types", Variant::from(MONITOR));
            o.insert("multiple", Variant::from(true));
            (&session, o)
        })
        .await;
        let r = {
            let mut start = std::pin::pin!(request(conn, REMOTE_DESKTOP, "Start", |t| {
                (&session, "", options(t))
            }));
            tokio::select! {
                r = &mut start => r,
                () = tokio::time::sleep_until(tokio::time::Instant::now() + UNASKED) => {
                    asking();
                    start.await
                }
            }?
        };
        let devices = get::<u32>(&r, "devices").unwrap_or(0);
        if devices & (KEYBOARD | POINTER) == 0 {
            return Err(PlatformError::PermissionDenied(
                "the desktop's dialog allowed no keyboard or mouse. Try again, and turn on \
                 “Allow Remote Interaction” there"
                    .into(),
            ));
        }
        Ok(RemoteSession {
            conn: conn.clone(),
            session,
            devices,
            streams: streams(&r),
            restore: get(&r, "restore_token"),
        })
    }

    async fn notify<B>(&self, method: &str, body: &B) -> PlatformResult<()>
    where
        B: serde::Serialize + zbus::DynamicType,
    {
        call(&self.conn, BUS, PATH, REMOTE_DESKTOP, method, body).await
    }

    fn no_options() -> HashMap<&'static str, Variant<'static>> {
        HashMap::new()
    }

    pub async fn key(&self, keysym: u32, down: bool) -> PlatformResult<()> {
        if self.devices & KEYBOARD == 0 {
            return Err(PlatformError::PermissionDenied(
                "keyboard control was not allowed".into(),
            ));
        }
        self.notify(
            "NotifyKeyboardKeysym",
            &(
                &self.session,
                Self::no_options(),
                keysym as i32,
                u32::from(down),
            ),
        )
        .await
    }

    /// Put the pointer at a desktop position.
    pub async fn move_to(&self, x: f64, y: f64) -> PlatformResult<()> {
        self.pointer()?;
        let s = self
            .streams
            .iter()
            .find(|s| s.contains(x, y))
            .ok_or_else(|| {
                PlatformError::Unsupported(if self.streams.is_empty() {
                    "the desktop shares no screen with deskmage, so the pointer can only move \
                     relatively"
                        .to_string()
                } else {
                    format!("({x}, {y}) is on no screen the desktop shared")
                })
            })?;
        self.notify(
            "NotifyPointerMotionAbsolute",
            &(
                &self.session,
                Self::no_options(),
                s.node,
                x - f64::from(s.x),
                y - f64::from(s.y),
            ),
        )
        .await
    }

    pub async fn button(&self, button: i32, down: bool) -> PlatformResult<()> {
        self.pointer()?;
        self.notify(
            "NotifyPointerButton",
            &(&self.session, Self::no_options(), button, u32::from(down)),
        )
        .await
    }

    /// Smooth scrolling, in pixels (`dy > 0` down).
    pub async fn scroll(&self, dx: f64, dy: f64) -> PlatformResult<()> {
        self.pointer()?;
        let mut o = Self::no_options();
        o.insert("finish", Variant::from(true));
        self.notify("NotifyPointerAxis", &(&self.session, o, dx, dy))
            .await
    }

    fn pointer(&self) -> PlatformResult<()> {
        if self.devices & POINTER == 0 {
            return Err(PlatformError::PermissionDenied(
                "pointer control was not allowed".into(),
            ));
        }
        Ok(())
    }

    pub async fn close(&self) -> PlatformResult<()> {
        call(
            &self.conn,
            BUS,
            self.session.as_str(),
            SESSION,
            "Close",
            &(),
        )
        .await
    }
}

#[cfg(test)]
pub(crate) mod tests;

//! Telling the desktop that the user asks for an app, and when.
//!
//! On Wayland an app does not come to the front because another program asks
//! it to. GNOME leaves its window where it is and shows "… is ready": the
//! app may have thought of it by itself. It does come when the user clicks
//! on it in the dock, for the dock tells the desktop of that first, under a
//! name that it makes up. It gives the app this name, and the app shows it.
//!
//! Programs on X11 tell the desktop with messages to the root window (the
//! startup notification of freedesktop.org). GNOME heeds them for the
//! windows of Wayland, too, by way of XWayland, unless the user has pressed
//! a key or a button since the time that is in the message.

use std::time::Duration;

use deskmage_core::platform::PlatformResult;
use tokio::sync::oneshot;
use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ConnectionExt as _, CreateWindowAux, EventMask, PropMode,
    WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::capture::{Connect, x_err};

/// How long all of it may take. An app that is asked without it still opens.
pub const TOLD_WITHIN: Duration = Duration::from_secs(2);

/// As much of a message as goes into one event.
const PART: usize = 20;

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        _NET_STARTUP_INFO_BEGIN,
        _NET_STARTUP_INFO,
    }
}

/// An app that the desktop has been told of. It waits for it until this is
/// dropped.
pub struct Announced {
    conn: RustConnection,
    atoms: Atoms,
    root: u32,
    /// Ours. The parts of a message are known by the window they are from.
    window: u32,
    id: String,
}

impl Announced {
    fn new(connect: &Connect, app: &str) -> PlatformResult<Announced> {
        let (conn, screen) = connect()?;
        let root = conn.setup().roots[screen].root;
        let atoms = Atoms::new(&conn).map_err(x_err)?.reply().map_err(x_err)?;
        let window = conn.generate_id().map_err(x_err)?;
        let unseen = CreateWindowAux::new()
            .override_redirect(1)
            .event_mask(EventMask::PROPERTY_CHANGE);
        let kind = WindowClass::INPUT_ONLY;
        conn.create_window(0, window, root, -1, -1, 1, 1, 0, kind, 0, &unseen)
            .map_err(x_err)?
            .check()
            .map_err(x_err)?;
        let now = time(&conn, window)?;
        let told = Announced {
            id: format!("deskmage-{}-{window:x}_TIME{now}", std::process::id()),
            conn,
            atoms,
            root,
            window,
        };
        let (id, name) = (quoted(&told.id), quoted(app));
        told.say(&format!(
            "new: ID={id} NAME={name} SCREEN={screen} TIMESTAMP={now}"
        ))?;
        // The app may show the name at once: the desktop has to know it then.
        told.conn.sync().map_err(x_err)?;
        Ok(told)
    }

    /// The name that the app has to show.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Send `text` to whoever listens on the root window.
    fn say(&self, text: &str) -> PlatformResult<()> {
        let mut kind = self.atoms._NET_STARTUP_INFO_BEGIN;
        for part in [text.as_bytes(), b"\0"].concat().chunks(PART) {
            let mut data = [0; PART];
            data[..part.len()].copy_from_slice(part);
            let event = ClientMessageEvent::new(8, self.window, kind, data);
            self.conn
                .send_event(false, self.root, EventMask::PROPERTY_CHANGE, event)
                .map_err(x_err)?;
            kind = self.atoms._NET_STARTUP_INFO;
        }
        self.conn.flush().map_err(x_err)
    }
}

impl Drop for Announced {
    fn drop(&mut self) {
        let _ = self.say(&format!("remove: ID={}", quoted(&self.id)));
    }
}

/// What the time is by the X server's clock: it says so with each change of
/// a property of `window`.
fn time(conn: &RustConnection, window: u32) -> PlatformResult<u32> {
    let (name, kind) = (AtomEnum::WM_NAME, AtomEnum::STRING);
    conn.change_property8(PropMode::REPLACE, window, name, kind, b"deskmage")
        .map_err(x_err)?;
    conn.flush().map_err(x_err)?;
    loop {
        match conn.wait_for_event().map_err(x_err)? {
            Event::PropertyNotify(e) if e.window == window => return Ok(e.time),
            Event::Error(e) => return Err(x_err(format!("asking for the time: {e:?}"))),
            _ => {}
        }
    }
}

/// `text` as a value in a message.
fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        if matches!(c, '"' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out + "\""
}

/// Tell the desktop that the user asks for the app called `app`, now.
/// `None`: it cannot be told within `limit`.
pub async fn announce(connect: Connect, app: &str, limit: Duration) -> Option<Announced> {
    let app = app.to_string();
    let (tell, told) = oneshot::channel();
    // Not one of the runtime's threads: it would wait at its end for an X
    // server that hangs.
    std::thread::Builder::new()
        .name("deskmage-startup".into())
        .spawn(move || {
            let _ = tell.send(Announced::new(&connect, &app));
        })
        .ok()?;
    tokio::time::timeout(limit, told).await.ok()?.ok()?.ok()
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, mpsc};

    use super::*;
    use crate::x11fake::{FakeX, State};

    #[tokio::test]
    async fn the_desktop_hears_which_app_the_user_asks_for_and_when() {
        let fake = Arc::new(FakeX::start(State::default()).0);
        fake.state.lock().unwrap().time = 4_000_000_123;
        let x = fake.clone();
        let connect: Connect = Arc::new(move || Ok((x.connect(), 0)));
        let told = announce(connect, r#"Kate "2" \"#, Duration::from_secs(10)).await;
        let told = told.expect("it was not told");
        let id = told.id().to_string();
        assert!(id.starts_with("deskmage-") && id.ends_with("_TIME4000000123"));
        let new = format!(r#"new: ID="{id}" NAME="Kate \"2\" \\" SCREEN=0 TIMESTAMP=4000000123"#);
        assert_eq!(fake.state.lock().unwrap().announced, [new]);
        drop(told);
        fake.wait_for("the end of it", |s| s.announced.len() == 2);
        let last = fake.state.lock().unwrap().announced[1].clone();
        assert_eq!(last, format!(r#"remove: ID="{id}""#));
    }

    #[tokio::test]
    async fn an_x_server_that_does_not_answer_is_not_waited_for() {
        let (_server, hung) = mpsc::channel::<()>();
        let hung = std::sync::Mutex::new(hung);
        let connect: Connect = Arc::new(move || {
            let _ = hung.lock().unwrap().recv();
            Err(x_err("gone"))
        });
        let told = announce(connect, "Files", Duration::from_millis(50)).await;
        assert!(told.is_none());
    }
}

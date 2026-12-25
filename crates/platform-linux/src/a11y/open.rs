//! Opening apps and pages, and waiting until they are in front.

use std::collections::HashSet;
use std::ffi::OsString;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use deskmage_core::platform::{PlatformError, PlatformResult, StreamHandle};
use deskmage_core::snapshot::AppContext;
use tokio::sync::Notify;
use tokio::task::JoinSet;
use tokio::time::Instant;
use zbus::Connection;

use super::apps::{self, DesktopApp, Installed};
use super::{Inner, ROOT_PATH};
use crate::dbus::{from_zbus, next_message};
use crate::windows::Window;

/// How long an app gets to come to the front: one that runs, and one that
/// has to start.
const RAISED_WITHIN: Duration = Duration::from_secs(5);
const STARTED_WITHIN: Duration = Duration::from_secs(20);
/// How long an app whose window is in front gets to say so on the
/// accessibility bus.
const TOLD_WITHIN: Duration = Duration::from_secs(2);
/// How long a launcher gets. Some end only when what they opened does.
const LAUNCHED_WITHIN: Duration = Duration::from_secs(5);

/// Open the app called `name`, or bring it to the front if it runs, and
/// wait until it is there.
pub(super) async fn open_app(inner: &Inner, name: &str) -> PlatformResult<AppContext> {
    let wanted = name.to_string();
    let app = tokio::task::spawn_blocking(move || Installed::here().find(&wanted).cloned())
        .await
        .map_err(|e| PlatformError::Backend(format!("looking for the app: {e}")))?
        .ok_or_else(|| {
            PlatformError::NotFound(format!("no installed application is called {name:?}"))
        })?;
    open(inner, &app, async || launch(&app).await).await
}

/// Bring `app` to the front, with `launch` if it has no window yet.
pub(super) async fn open(
    inner: &Inner,
    app: &DesktopApp,
    launch: impl AsyncFnOnce() -> PlatformResult<()>,
) -> PlatformResult<AppContext> {
    let conn = inner.conn().await?;
    let news = News::of(inner, &conn).await?;
    let mut opening = Opening {
        inner,
        conn: &conn,
        app,
        before: None,
    };
    if let Front::App(there) = opening.front().await {
        return Ok(there);
    }
    let windows = inner.windows().await.unwrap_or_default();
    let mine = |w: &&Window| !w.popup && opening.owns(w);
    // The topmost of its windows; a minimized one if there is no other.
    let window = windows
        .iter()
        .rev()
        .filter(mine)
        .find(|w| w.shown)
        .or_else(|| windows.iter().rev().find(mine));
    let within = match window {
        Some(w) => {
            inner.activate(w.id).await?;
            RAISED_WITHIN
        }
        None => {
            opening.before = Some(Before {
                apps: super::apps(&conn)
                    .await?
                    .into_iter()
                    .map(|a| a.bus)
                    .collect(),
                windows: windows.iter().map(|w| w.id).collect(),
            });
            launch().await?;
            STARTED_WITHIN
        }
    };
    let deadline = Instant::now() + within;
    let mut untold_since: Option<Instant> = None;
    loop {
        let late = Instant::now() >= deadline;
        let mut until = deadline;
        match opening.front().await {
            Front::App(there) => return Ok(there),
            Front::Window { window, keyboard } => {
                let since = *untold_since.get_or_insert_with(Instant::now);
                if late || since.elapsed() >= TOLD_WITHIN {
                    return match keyboard {
                        None => Ok(inner.context_of(window).await),
                        Some(other) => Err(PlatformError::KeyboardHeld(other)),
                    };
                }
                until = deadline.min(since + TOLD_WITHIN);
            }
            Front::Other if late => {
                return Err(PlatformError::Timeout(format!(
                    "{} did not come to the front",
                    app.name
                )));
            }
            Front::Other => untold_since = None,
        }
        tokio::select! {
            () = news.signals.rung() => {}
            () = tokio::time::sleep_until(until) => {}
        }
    }
}

/// Rings when the accessibility bus brings a signal that was asked for.
pub(super) struct Bell {
    bell: Arc<Notify>,
    _signals: JoinSet<()>,
}

impl Bell {
    async fn of<'r>(
        conn: &Connection,
        rules: impl IntoIterator<Item = zbus::match_rule::Builder<'r>>,
    ) -> PlatformResult<Bell> {
        let bell = Arc::new(Notify::new());
        let mut signals = JoinSet::new();
        for rule in rules {
            let rule = rule
                .build()
                .map_err(|e| PlatformError::Backend(format!("match rule: {e}")))?;
            let mut stream = zbus::MessageStream::for_match_rule(rule, conn, None)
                .await
                .map_err(|e| from_zbus(e, "AddMatch"))?;
            let bell = bell.clone();
            signals.spawn(async move {
                while let Some(Ok(_)) = next_message(&mut stream).await {
                    bell.notify_one();
                }
            });
        }
        Ok(Bell {
            bell,
            _signals: signals,
        })
    }

    /// For what the app on `bus` tells of itself. Without the bus it does
    /// not ring.
    pub(super) async fn of_app(conn: &Connection, bus: &str) -> Bell {
        let rule = zbus::MatchRule::builder().msg_type(zbus::message::Type::Signal);
        let bell = Bell::of(conn, [rule.sender(bus)]).await;
        bell.unwrap_or_else(|_| Bell::silent())
    }

    /// For apps that say that their window is the active one, or is not.
    /// Without the bus it does not ring.
    pub(super) async fn of_windows(conn: &Connection) -> Bell {
        let bell = Bell::of(conn, says_active()).await;
        bell.unwrap_or_else(|_| Bell::silent())
    }

    fn silent() -> Bell {
        Bell {
            bell: Arc::default(),
            _signals: JoinSet::new(),
        }
    }

    /// Returns when it rings next, or has since the last time.
    pub(super) async fn rung(&self) {
        self.bell.notified().await;
    }
}

const OBJECT: &str = "org.a11y.atspi.Event.Object";

fn signal(iface: &'static str, member: &'static str) -> zbus::match_rule::Builder<'static> {
    zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface(iface)
        .member(member)
}

/// What apps send when their window becomes the active one, or no longer is.
fn says_active() -> [zbus::match_rule::Builder<'static>; 2] {
    [
        signal(OBJECT, "StateChanged").arg(0, "active"),
        signal("org.a11y.atspi.Event.Window", "Activate"),
    ]
}

/// Rings when an app joins the accessibility bus or says that its window is
/// the active one, and when the desktop's windows change.
struct News {
    signals: Bell,
    _windows: Option<StreamHandle>,
}

impl News {
    async fn of(inner: &Inner, conn: &Connection) -> PlatformResult<News> {
        inner.register(conn).await;
        let joins = signal(OBJECT, "ChildrenChanged").path(ROOT_PATH);
        let [changes, activates] = says_active();
        let signals = Bell::of(conn, [joins, changes, activates]).await?;
        let windows = inner.windows.as_ref().and_then(|w| {
            let bell = signals.bell.clone();
            w.watch(Box::new(move || bell.notify_one())).ok()
        });
        Ok(News {
            signals,
            _windows: windows,
        })
    }
}

/// What was there before an app was launched.
struct Before {
    /// The apps' bus names.
    apps: HashSet<String>,
    windows: HashSet<u32>,
}

struct Opening<'a> {
    inner: &'a Inner,
    conn: &'a Connection,
    app: &'a DesktopApp,
    /// `None`: it was not launched.
    before: Option<Before>,
}

/// What is in front while an app is being opened.
enum Front {
    /// The app, by its own word.
    App(AppContext),
    /// Its window, by the display server's. The accessibility bus does not
    /// say so: `keyboard` is the app that it takes to be in front, if any.
    Window {
        window: Window,
        keyboard: Option<String>,
    },
    Other,
}

impl Opening<'_> {
    /// Something in front that was not there before the launch is taken to
    /// be the app, whatever it calls itself.
    async fn front(&self) -> Front {
        let new = |f: &dyn Fn(&Before) -> bool| self.before.as_ref().is_some_and(f);
        let mut keyboard = None;
        if let Ok(Some((w, info))) = self.inner.active_window_now(self.conn).await {
            let a = self.inner.app(self.conn, &w.bus).await;
            // GNOME's terminal runs as `gnome-terminal-server`, which its
            // `.desktop` file does not say.
            let named = [a.identity.as_deref(), Some(&a.name), a.shown.as_deref()];
            if named.into_iter().flatten().any(|n| self.app.goes_by(n))
                || new(&|b| !b.apps.contains(&w.bus))
            {
                let title = Some(info.name);
                return Front::App(self.inner.context(self.conn, &w.bus, title).await);
            }
            keyboard = Some(self.inner.context(self.conn, &w.bus, None).await.name);
        }
        match self.inner.active().await {
            Some(window) if self.owns(&window) || new(&|b| !b.windows.contains(&window.id)) => {
                Front::Window { window, keyboard }
            }
            _ => Front::Other,
        }
    }

    fn owns(&self, w: &Window) -> bool {
        let program = w.pid.and_then(apps::app_identity);
        w.class
            .iter()
            .chain(program.as_ref())
            .any(|n| self.app.goes_by(n))
    }
}

/// Start `app` as the desktop would: with `gio launch`, else `gtk-launch`.
async fn launch(app: &DesktopApp) -> PlatformResult<()> {
    let tries: [(&str, Vec<OsString>); 2] = [
        ("gio", vec!["launch".into(), app.path.clone().into()]),
        ("gtk-launch", vec![app.id.clone().into()]),
    ];
    let mut last = PlatformError::Unsupported("neither gio nor gtk-launch is installed".into());
    for (program, args) in tries {
        match run(program, args).await {
            Ok(()) => return Ok(()),
            Err(PlatformError::Unsupported(_)) => {}
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Open `url` with the desktop's handler for it (`xdg-open`).
pub(super) async fn open_url(url: &str) -> PlatformResult<()> {
    let scheme = url.split(':').next().unwrap_or("").to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https" | "mailto" | "file") {
        return Err(PlatformError::unsupported(format!(
            "opening {scheme}: addresses (only web, mail and file addresses are opened)"
        )));
    }
    run("xdg-open", vec![url.into()]).await
}

/// Run a launcher until it is done, or has had its time: then what it
/// opened is taken to be open. `Unsupported`: it is not installed.
///
/// What it starts outlives it and deskmage. So it gets no pipe of ours
/// (whoever reads one waits until all who can write to it are gone), a
/// process group of its own (a Ctrl-C is not meant for it), and starts in
/// the home folder.
async fn run(program: &str, args: Vec<OsString>) -> PlatformResult<()> {
    use std::os::unix::process::CommandExt as _;
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    if let Some(home) = std::env::var_os("HOME").filter(|h| std::path::Path::new(h).is_dir()) {
        command.current_dir(home);
    }
    let failed = |e: &dyn std::fmt::Display| PlatformError::Backend(format!("{program}: {e}"));
    let running = tokio::task::spawn_blocking(move || command.status());
    match tokio::time::timeout(LAUNCHED_WITHIN, running).await {
        Err(_) => Ok(()),
        Ok(Err(e)) => Err(failed(&e)),
        Ok(Ok(Ok(status))) if status.success() => Ok(()),
        Ok(Ok(Ok(status))) => Err(failed(&format!("failed ({status})"))),
        Ok(Ok(Err(e))) if e.kind() == std::io::ErrorKind::NotFound => Err(
            PlatformError::Unsupported(format!("{program} is not installed")),
        ),
        Ok(Ok(Err(e))) => Err(failed(&e)),
    }
}

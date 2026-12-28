//! Opening apps and pages, and waiting until they are in front.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use deskmage_core::geometry::Rect;
use deskmage_core::platform::{PlatformError, PlatformResult, StreamHandle};
use deskmage_core::snapshot::AppContext;
use tokio::sync::Notify;
use tokio::task::JoinSet;
use tokio::time::Instant;
use zbus::{Connection, Variant};

use super::apps::{self, DesktopApp, Installed};
use super::shell::Shell;
use super::{AppInfo, Inner, ObjRef, ROOT_PATH, children};
use crate::dbus::{CALL_TIMEOUT, from_zbus, next_message};
use crate::doctor::accessibility_is_on;
use crate::portal::file_uri_path;
use crate::startup::Announced;
use crate::windows::Window;

/// How long an app gets to come to the front: one that runs, and one that
/// has to start.
const RAISED_WITHIN: Duration = Duration::from_secs(5);
const STARTED_WITHIN: Duration = Duration::from_secs(20);
/// The same for one that opens a page and has no window that is known. It may
/// start, or go by a name that its `.desktop` file does not say.
const SHOWN_WITHIN: Duration = Duration::from_secs(10);
/// How long an app whose window is in front gets to say so on the
/// accessibility bus.
const TOLD_WITHIN: Duration = Duration::from_secs(2);
/// How often is looked where nothing says when to.
const LOOK_AGAIN: Duration = Duration::from_millis(250);
/// How long a launcher gets, and an app that is asked to open. Some launchers
/// end only when what they opened does.
const LAUNCHED_WITHIN: Duration = Duration::from_secs(2);
/// KDE's lock screen, which is an app like any other to the bus.
const LOCK_SCREEN: &str = "kscreenlocker_greet";

/// What the user wants of an app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Want {
    /// To have it in front.
    App,
    /// The same, with a page in it that only the launch opens.
    Page,
}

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
    let launch = Launchers {
        app: &app,
        url: None,
        its_own: false,
    };
    let there = open(inner, &app, Want::App, &launch).await?;
    *super::lock(&inner.opened) = Some(app.id);
    Ok(there)
}

/// Open `url` with the app that the desktop has for it, and wait until that
/// is in front. A web page opens in the browser that is there, if one is.
/// `None`: it was handed over, and it is not known to whom.
pub(super) async fn open_url(inner: &Inner, url: &str) -> PlatformResult<Option<AppContext>> {
    let scheme = url.split(':').next().unwrap_or("").to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https" | "mailto" | "file") {
        return Err(PlatformError::unsupported(format!(
            "opening {scheme}: addresses (only web, mail and file addresses are opened)"
        )));
    }
    let installed = tokio::task::spawn_blocking(Installed::here)
        .await
        .map_err(|e| PlatformError::Backend(format!("looking for the browser: {e}")))?;
    let in_front = async {
        match scheme.as_str() {
            "http" | "https" => browser_in_front(inner, &installed).await,
            _ => None,
        }
    };
    let (in_front, usual) = tokio::join!(in_front, handler(url, &scheme));
    let usual = usual.and_then(|id| installed.called(&id));
    let Some(app) = in_front.or(usual) else {
        return hand_over(url, None).await.map(|()| None);
    };
    let launch = Launchers {
        app,
        url: Some(url),
        its_own: usual.is_none_or(|usual| usual.id != app.id),
    };
    match open(inner, app, Want::Page, &launch).await {
        // It goes by a name that is not known.
        Err(PlatformError::Timeout(_)) if !runs(app).await => Ok(None),
        there => {
            let there = there?;
            *super::lock(&inner.opened) = Some(app.id.clone());
            Ok(Some(there))
        }
    }
}

/// The browser among the `installed` apps that is in front, if one is.
/// Where nothing tells what is, that is what was opened from here last, if
/// it still runs.
pub(super) async fn browser_in_front<'a>(
    inner: &Inner,
    installed: &'a Installed,
) -> Option<&'a DesktopApp> {
    let conn = inner.conn().await.ok()?;
    let names = match inner.active_window_now(&conn).await {
        Ok(Some((w, _))) => names_of(&inner.app(&conn, &w.bus).await),
        _ => match inner.active().await {
            Some(w) => names_of_window(&w),
            None if inner.windows.is_some() => return None,
            None => {
                let last = super::lock(&inner.opened).clone()?;
                let browser = installed.browser(|a| a.id == last)?;
                return runs(browser).await.then_some(browser);
            }
        },
    };
    installed.browser(|a| names.iter().any(|n| a.goes_by(n)))
}

/// What app `a` of the accessibility bus goes by.
fn names_of(a: &AppInfo) -> Vec<String> {
    // GNOME's terminal runs as `gnome-terminal-server`, which its `.desktop`
    // file does not say.
    let names = [a.identity.as_ref(), Some(&a.name), a.shown.as_ref()];
    names.into_iter().flatten().cloned().collect()
}

/// What the app goes by whose window is `w`.
fn names_of_window(w: &Window) -> Vec<String> {
    let program = w.pid.and_then(apps::app_identity);
    w.class.iter().cloned().chain(program).collect()
}

/// Whether a process of `app` runs.
async fn runs(app: &DesktopApp) -> bool {
    let app = app.clone();
    tokio::task::spawn_blocking(move || app.runs())
        .await
        .unwrap_or(false)
}

/// Bring `app` to the front, with `launch` if it has no window yet, or none
/// that can be raised from here, or a page is to be opened. On Wayland it can
/// raise none: there `launch` gets the name under which the desktop was told
/// of an app that runs.
pub(super) async fn open(
    inner: &Inner,
    app: &DesktopApp,
    want: Want,
    launch: &impl Launch,
) -> PlatformResult<AppContext> {
    let conn = inner.conn().await?;
    let news = News::of(inner, &conn).await?;
    let mut opening = Opening {
        inner,
        conn: &conn,
        app,
        before: None,
    };
    if want == Want::App
        && let Front::App(there) = opening.front().await
    {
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
    if want == Want::App
        && let Some(w) = window
    {
        inner.activate(w.id).await?;
        return opening.until_front(&news.signals, RAISED_WITHIN).await;
    }
    let apps = super::apps(&conn).await?;
    // `None`: it is not on the bus. A process then says that it runs, but
    // not whether it has a window.
    let has_window = opening.has_window(&apps).await;
    let ran = has_window.is_none() && runs(app).await;
    // One that has yet to start comes to the front of itself. If it were
    // announced, it would stay behind as soon as the user presses a key
    // while it starts.
    let shell = inner
        .shell
        .as_ref()
        .filter(|_| ran || has_window == Some(true));
    let told = !matches!(opening.front().await, Front::Untold);
    let drawn = opening.drawn().await;
    // Then apps are silent, and no shell tells of their windows.
    let silent = !told && drawn.is_none() && accessibility_is_on().await == Ok(false);
    opening.before = Some(Before {
        told,
        drawn,
        ran,
        silent,
        apps: apps.into_iter().map(|a| a.bus).collect(),
        windows: windows.iter().map(|w| w.id).collect(),
    });
    let within = match (window.is_some() || has_window == Some(true), want) {
        (true, _) => RAISED_WITHIN,
        (false, Want::App) => STARTED_WITHIN,
        (false, Want::Page) => SHOWN_WITHIN,
    };
    let go = Go {
        launch,
        shell,
        window: window.map(|w| w.id),
        within,
    };
    match opening.goes(&go, &news.signals).await {
        // It stays behind, too, if the user has pressed a key right after it
        // was announced. An app that is asked on the bus may be asked again:
        // it opens no second window.
        Err(PlatformError::Timeout(_))
            if shell.is_some() && want == Want::App && app.bus_name.is_some() =>
        {
            opening.goes(&go, &news.signals).await
        }
        there => there,
    }
}

/// What starts an app, or opens a page in it.
pub(super) trait Launch: Sync {
    /// `told`: the name under which the desktop was told of the app.
    fn launch(&self, told: Option<&str>) -> impl Future<Output = PlatformResult<()>> + Send;
}

/// How an app that has to be launched gets to the front.
struct Go<'a, L> {
    launch: &'a L,
    /// The desktop has to be told that the user asks for it.
    shell: Option<&'a Shell>,
    /// Its window, if that can be raised.
    window: Option<u32>,
    within: Duration,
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

    /// For a text of the app on `bus` that becomes another one. Without the
    /// bus it does not ring.
    pub(super) async fn of_texts(conn: &Connection, bus: &str) -> Bell {
        let bell = Bell::of(conn, [signal(OBJECT, "TextChanged").sender(bus)]).await;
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
    /// It was told what is in front.
    told: bool,
    /// What GNOME's shell drew for windows, if it says so.
    drawn: Option<Vec<Rect>>,
    /// The app ran, but not on the bus.
    ran: bool,
    /// Nothing will tell what is in front.
    silent: bool,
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
    /// None of the apps on the accessibility bus, and on Wayland nobody else
    /// tells. Browsers, Electron and Qt apps are not on it as long as the
    /// desktop's accessibility is off.
    Untold,
    Other,
}

impl Opening<'_> {
    /// Launch it, and wait until it is in front.
    async fn goes(&self, go: &Go<'_, impl Launch>, news: &Bell) -> PlatformResult<AppContext> {
        // The desktop waits for it until this is dropped.
        let told = match go.shell {
            Some(shell) => shell.announce(&self.app.name).await,
            None => None,
        };
        go.launch.launch(told.as_ref().map(Announced::id)).await?;
        if let Some(id) = go.window {
            self.inner.activate(id).await?;
        }
        self.until_front(news, go.within).await
    }

    /// Wait until it is in front.
    async fn until_front(&self, news: &Bell, within: Duration) -> PlatformResult<AppContext> {
        let deadline = Instant::now() + within;
        let mut untold_since: Option<Instant> = None;
        loop {
            let late = Instant::now() >= deadline;
            let mut until = deadline;
            match self.front().await {
                Front::App(there) => return Ok(there),
                Front::Window { window, keyboard } => {
                    let since = *untold_since.get_or_insert_with(Instant::now);
                    if late || since.elapsed() >= TOLD_WITHIN {
                        return match keyboard {
                            None => Ok(self.inner.context_of(window).await),
                            Some(other) if other == LOCK_SCREEN => Err(PlatformError::Locked),
                            Some(other) => Err(PlatformError::KeyboardHeld(other)),
                        };
                    }
                    until = deadline.min(since + TOLD_WITHIN);
                }
                Front::Untold if self.may_be_there(late).await => {
                    let since = *untold_since.get_or_insert_with(Instant::now);
                    if late || since.elapsed() >= TOLD_WITHIN {
                        return Ok(AppContext {
                            name: self.app.name.clone(),
                            ..AppContext::default()
                        });
                    }
                    until = deadline.min(since + TOLD_WITHIN);
                }
                Front::Untold if !late => {
                    untold_since = None;
                    until = deadline.min(Instant::now() + LOOK_AGAIN);
                }
                Front::Untold | Front::Other if late => {
                    return Err(PlatformError::Timeout(format!(
                        "{} did not come to the front",
                        self.app.name
                    )));
                }
                Front::Untold | Front::Other => untold_since = None,
            }
            tokio::select! {
                () = news.rung() => {}
                () = tokio::time::sleep_until(until) => {}
            }
        }
    }

    /// Something in front that was not there before the launch is taken to
    /// be the app, whatever it calls itself.
    async fn front(&self) -> Front {
        let new = |f: &dyn Fn(&Before) -> bool| self.before.as_ref().is_some_and(f);
        let mut keyboard = None;
        match self.inner.active_window_now(self.conn).await {
            Ok(Some((w, info))) => {
                let a = self.inner.app(self.conn, &w.bus).await;
                if self.is(&a) || new(&|b| !b.apps.contains(&w.bus)) {
                    let title = Some(info.name);
                    return Front::App(self.inner.context(self.conn, &w.bus, title).await);
                }
                keyboard = Some(self.inner.context(self.conn, &w.bus, None).await.name);
            }
            Ok(None) if self.inner.shell.is_some() => return Front::Untold,
            _ => {}
        }
        match self.inner.active().await {
            Some(window) if self.owns(&window) || new(&|b| !b.windows.contains(&window.id)) => {
                Front::Window { window, keyboard }
            }
            _ => Front::Other,
        }
    }

    /// Whether it is the app `a` of the accessibility bus.
    fn is(&self, a: &AppInfo) -> bool {
        names_of(a).iter().any(|n| self.app.goes_by(n))
    }

    /// Whether it has a window, if it is one of `apps`.
    async fn has_window(&self, apps: &[ObjRef]) -> Option<bool> {
        let mut found = None;
        for app in apps {
            let a = self.inner.app(self.conn, &app.bus).await;
            if self.is(&a) {
                let windows = children(self.conn, app).await;
                found = Some(windows.is_ok_and(|w| !w.is_empty()));
                if found == Some(true) {
                    break;
                }
            }
        }
        found
    }

    /// What GNOME's shell draws for windows, if it says so.
    async fn drawn(&self) -> Option<Vec<Rect>> {
        self.inner.shell.as_ref()?.drawn(self.conn).await
    }

    /// Whether the app can be what is in front, where that is not told. It
    /// runs, or there is one window more than before. And something has
    /// changed, unless it is `late` or no change would be told.
    async fn may_be_there(&self, late: bool) -> bool {
        let Some(before) = &self.before else {
            return false;
        };
        let (was, now) = (&before.drawn, self.drawn().await);
        let (changed, more) = match (was, &now) {
            (Some(was), Some(now)) => (was != now, now.len() > was.len()),
            _ => (false, false),
        };
        let changed = changed || before.told;
        (changed || late || before.ran || before.silent) && (more || runs(self.app).await)
    }

    fn owns(&self, w: &Window) -> bool {
        names_of_window(w).iter().any(|n| self.app.goes_by(n))
    }
}

/// Starts `app` as the desktop would, or opens `url` in it: asks it on the
/// session bus if it can be asked there, else uses the desktop's launchers.
struct Launchers<'a> {
    app: &'a DesktopApp,
    url: Option<&'a str>,
    /// The desktop would open `url` with another app.
    its_own: bool,
}

impl Launch for Launchers<'_> {
    async fn launch(&self, told: Option<&str>) -> PlatformResult<()> {
        if let Some(name) = &self.app.bus_name
            && let Ok(bus) = Connection::session().await
            && ask_to_open(bus, name, self.url, told, LAUNCHED_WITHIN)
                .await
                .is_ok()
        {
            return Ok(());
        }
        if let Some(url) = self.url.filter(|_| !self.its_own) {
            return hand_over(url, told).await;
        }
        let mut last = PlatformError::Unsupported("neither gio nor gtk-launch is installed".into());
        for (program, args) in launchers(self.app, self.url) {
            match run(program, args, told).await {
                Ok(()) => return Ok(()),
                Err(PlatformError::Unsupported(_)) => {}
                Err(e) => last = e,
            }
        }
        Err(last)
    }
}

/// What starts `app`, with `url` if there is one: the first that is
/// installed.
pub(super) fn launchers(app: &DesktopApp, url: Option<&str>) -> [(&'static str, Vec<OsString>); 2] {
    let tries: [(_, Vec<OsString>); 2] = [
        ("gio", vec!["launch".into(), app.path.clone().into()]),
        ("gtk-launch", vec![app.id.clone().into()]),
    ];
    tries.map(|(program, mut args)| {
        args.extend(url.map(OsString::from));
        (program, args)
    })
}

/// Open `url` with whatever the desktop has for it.
async fn hand_over(url: &str, told: Option<&str>) -> PlatformResult<()> {
    run("xdg-open", vec![url.into()], told).await
}

/// Ask the app called `name` on `bus` to open, with `url` if there is one.
/// The bus starts it first if it does not run. One that takes longer than
/// `within` is taken to be on its way.
///
/// `gio launch` asks in the same way since GLib 2.86, but it leaves at once.
/// And dbus-daemon, the bus of Ubuntu and Debian, delivers nothing for one who
/// has left: an app that it had to start then runs, and opens no window. So
/// `bus` stays connected until the app has answered, however long that takes.
pub(super) async fn ask_to_open(
    bus: Connection,
    name: &str,
    url: Option<&str>,
    told: Option<&str>,
    within: Duration,
) -> PlatformResult<()> {
    let name = name.to_string();
    let path = format!("/{}", name.replace('.', "/").replace('-', "_"));
    let (url, told) = (url.map(str::to_string), told.map(str::to_string));
    let asked = tokio::spawn(async move {
        const APPLICATION: Option<&str> = Some("org.freedesktop.Application");
        // For apps of Wayland, and for those of X11.
        let names = ["activation-token", "desktop-startup-id"];
        let told = told.as_deref().into_iter();
        let about: HashMap<&str, Variant<'_>> = told
            .flat_map(|id| names.map(|name| (name, Variant::from(id))))
            .collect();
        let (to, path) = (Some(name.as_str()), path.as_str());
        match url {
            None => {
                let about = (about,);
                bus.call_method(to, path, APPLICATION, "Activate", &about)
                    .await
            }
            Some(url) => {
                let about = (vec![url], about);
                bus.call_method(to, path, APPLICATION, "Open", &about).await
            }
        }
        .map(drop)
        .map_err(|e| from_zbus(e, &format!("asking {name} to open")))
    });
    match tokio::time::timeout(within, asked).await {
        Err(_) => Ok(()),
        Ok(answer) => {
            answer.map_err(|e| PlatformError::Backend(format!("asking the app to open: {e}")))?
        }
    }
}

/// The desktop file's id of the app that the desktop opens `url` with, as
/// far as it says.
async fn handler(url: &str, scheme: &str) -> Option<String> {
    let kind = match scheme {
        "file" => {
            let path = file_uri_path(url).ok()?.into_os_string();
            answer_of("xdg-mime", ["query".into(), "filetype".into(), path]).await?
        }
        _ => format!("x-scheme-handler/{scheme}"),
    };
    answer_of("xdg-mime", ["query", "default", &kind]).await
}

/// What `program` says, if it has something to say in time.
pub(super) async fn answer_of(
    program: &str,
    args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>,
) -> Option<String> {
    let mut ask = tokio::process::Command::new(program);
    ask.args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let told = tokio::time::timeout(CALL_TIMEOUT, ask.output()).await;
    let told = told.ok()?.ok().filter(|o| o.status.success())?;
    let answer = String::from_utf8(told.stdout).ok()?.trim().to_string();
    (!answer.is_empty()).then_some(answer)
}

/// Run a launcher until it is done, or has had its time: then what it
/// opened is taken to be open. `Unsupported`: it is not installed.
///
/// What it starts outlives it and deskmage. So it gets no pipe of ours
/// (whoever reads one waits until all who can write to it are gone), a
/// process group of its own (a Ctrl-C is not meant for it), and starts in
/// the home folder. It finds the name under which the desktop was `told` of
/// it where launchers leave that.
pub(super) async fn run(
    program: &str,
    args: Vec<OsString>,
    told: Option<&str>,
) -> PlatformResult<()> {
    use std::os::unix::process::CommandExt as _;
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    if let Some(id) = told {
        command.envs([("XDG_ACTIVATION_TOKEN", id), ("DESKTOP_STARTUP_ID", id)]);
    }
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

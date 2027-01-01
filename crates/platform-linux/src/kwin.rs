//! The windows and the pointer of KDE's Wayland desktop.
//!
//! Wayland tells no app where its windows are, or the pointer. KWin, which
//! draws both, runs small scripts for the programs of its session, and a
//! script sees them all. So deskmage hands it one for each question, and KWin
//! sends the answer back over D-Bus. That takes 5 ms.
//!
//! A script is run by its number, and KWin can give a new one the number of
//! another that is still there. If no answer comes, it is asked to run all
//! that do not run yet.

use std::collections::HashMap;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use deskmage_core::geometry::{Point, Rect};
use deskmage_core::platform::{PlatformError, PlatformResult, StreamHandle};
use serde::Deserialize;
use tokio::sync::oneshot;
use zbus::Connection;
use zbus::message::Header;

use crate::dbus::{BusThread, CALL_TIMEOUT, call, from_zbus};
use crate::windows::{Window, Windows};

const DBUS: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";

const KWIN: &str = "org.kde.KWin";
const SCRIPTING: &str = "org.kde.kwin.Scripting";
const SCRIPTING_PATH: &str = "/Scripting";
const SCRIPT: &str = "org.kde.kwin.Script";

/// Where KWin sends the answers.
const EAR: &str = "org.deskmage.Windows";
const EAR_PATH: &str = "/org/deskmage/Windows";

/// The last number that a script got here: no two of a process share one, nor
/// the file they are in.
static SCRIPTS: AtomicU32 = AtomicU32::new(0);

/// How long a script that was run by its number may take to answer, before
/// KWin is asked to run what does not run.
const ANSWERS_WITHIN: Duration = Duration::from_millis(250);

/// All windows, the lowest first. `tell` sends an answer.
const LIST: &str = r"
const r = q => [q.x, q.y, q.width, q.height];
const here = w => w.desktops.length === 0 || w.desktops.indexOf(workspace.currentDesktop) >= 0;
tell(JSON.stringify(workspace.stackingOrder.map(w => ({
  id: String(w.internalId), pid: w.pid, title: String(w.caption),
  class: [String(w.resourceName), String(w.resourceClass)],
  whole: r(w.frameGeometry), frame: r(w.clientGeometry), outer: r(w.bufferGeometry),
  shown: !w.minimized && !w.hidden && here(w), active: w === workspace.activeWindow,
  popup: w.popupWindow || w.managed === false, fixture: w.desktopWindow || w.dock
}))));
";

/// Brings the window `ID` to the front.
const RAISE: &str = r"
const w = workspace.stackingOrder.find(w => String(w.internalId) === 'ID');
if (w) {
  if (w.desktops.length > 0 && w.desktops.indexOf(workspace.currentDesktop) < 0)
    workspace.currentDesktop = w.desktops[0];
  w.minimized = false;
  workspace.activeWindow = w;
}
tell(w ? 'yes' : 'no');
";

/// Tells of each change that [`Windows::watch`] is for.
const WATCH: &str = r"
for (const s of [workspace.windowAdded, workspace.windowRemoved, workspace.windowActivated])
  s.connect(() => tell(''));
tell('');
";

/// Where the pointer is, to the pixel, and the screens.
const POINTER: &str = r"
tell(JSON.stringify({
  at: [workspace.cursorPos.x, workspace.cursorPos.y],
  screens: workspace.screens.map(s => [s.geometry.x, s.geometry.y, s.geometry.width, s.geometry.height])
}));
";

/// The versions of KWin that type any letter that they are told. The ones
/// before drop those that the layout in use does not have; of the ones after,
/// which take their input another way, that is not known.
const TYPES_ANYTHING: std::ops::Range<[u32; 3]> = [6, 6, 0]..[6, 8, 80];

/// The first version of Plasma whose portal turns the wheel by clicks. The
/// ones before turn it by a pixel for each, of which a click has 15.
const TURNS_BY_CLICKS: [u32; 3] = [6, 8, 80];
const PIXELS_OF_A_CLICK: i32 = 15;

/// The pointer as KWin has it, in the units that apps count in.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Pointer {
    at: [f64; 2],
    screens: Vec<[f64; 4]>,
}

impl Pointer {
    pub fn at(&self) -> Point {
        Point::new(self.at[0], self.at[1])
    }

    pub fn screens(&self) -> impl Iterator<Item = Rect> {
        self.screens.iter().copied().map(rect)
    }
}

/// The version in what KWin says of itself (zeros: it does not say).
fn version(about: &str) -> [u32; 3] {
    let mut lines = about.lines();
    let said = lines.find_map(|l| l.trim().strip_prefix("KWin version:"));
    let said = said.unwrap_or_default().trim();
    let number = |part: &str| {
        let end = part.find(|c: char| !c.is_ascii_digit());
        part[..end.unwrap_or(part.len())].parse().unwrap_or(0)
    };
    let mut parts = said.split('.').map(number);
    std::array::from_fn(|_| parts.next().unwrap_or(0))
}

/// A window as KWin has it.
#[derive(Clone, Debug, Deserialize)]
struct Told {
    id: String,
    pid: i64,
    title: String,
    class: Vec<String>,
    /// With the title bar that KWin draws.
    whole: [f64; 4],
    /// What the app draws, without its shadow: apps count from its corner.
    frame: [f64; 4],
    /// The same with the shadow. (GTK 3 and Chromium count from there.)
    outer: [f64; 4],
    shown: bool,
    active: bool,
    popup: bool,
    fixture: bool,
}

fn rect([x, y, w, h]: [f64; 4]) -> Rect {
    Rect::new(x, y, w, h)
}

/// A title as the app has it: KWin puts a number after the second of two that
/// are alike, and then a mark that no eye can see.
fn as_the_app_says(title: &str) -> &str {
    let bare = title.trim_end_matches('\u{200e}');
    let number = bare.strip_suffix('>').and_then(|t| t.rsplit_once(" <"));
    match number {
        Some((own, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => own,
        _ => title,
    }
}

/// Who waits for the answers of a script.
enum Waits {
    Once(oneshot::Sender<String>),
    Always(Box<dyn Fn() + Send>),
}

type Waiting = Arc<Mutex<HashMap<u32, Waits>>>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What KWin calls.
struct Ear {
    waiting: Waiting,
    /// KWin's name on the bus. Nobody else is listened to. (The bus puts the
    /// sender's on each message.)
    of: String,
}

#[zbus::interface(name = "org.deskmage.Windows")]
impl Ear {
    fn tell(&self, #[zbus(header)] h: Header<'_>, script: &str, what: String) {
        if h.sender().is_some_and(|s| s.as_str() != self.of) {
            return;
        }
        let Ok(script) = script.parse::<u32>() else {
            return;
        };
        let mut waiting = lock(&self.waiting);
        match waiting.remove(&script) {
            Some(Waits::Once(tx)) => drop(tx.send(what)),
            Some(Waits::Always(changed)) => {
                changed();
                waiting.insert(script, Waits::Always(changed));
            }
            None => {}
        }
    }
}

/// The folder that only the user can look into.
fn folder() -> Option<PathBuf> {
    let own = match cfg!(test) {
        true => Some(std::env::temp_dir()),
        false => std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
    };
    own.filter(|f| f.is_absolute())
}

/// The numbers that windows have here. None is given twice.
#[derive(Default)]
struct Ids {
    of: HashMap<String, u32>,
    last: u32,
}

/// KWin, and what is known of its windows.
pub struct Kwin {
    conn: Connection,
    version: [u32; 3],
    /// Where scripts are put for KWin to read: only the user can.
    folder: PathBuf,
    waiting: Waiting,
    ids: Mutex<Ids>,
    /// Scripts come and go one at a time: their numbers depend on it.
    one: tokio::sync::Mutex<()>,
    /// What it said of the pointer last, and when.
    pointer: Mutex<Option<(Instant, Pointer)>>,
}

impl std::fmt::Debug for Kwin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Kwin").finish_non_exhaustive()
    }
}

impl Kwin {
    /// The one that runs this desktop. Fails if it is not KDE's.
    pub async fn find(conn: &Connection) -> PlatformResult<Kwin> {
        let folder = folder().ok_or_else(|| PlatformError::unsupported("no XDG_RUNTIME_DIR"))?;
        Self::with(conn, folder).await
    }

    async fn with(conn: &Connection, folder: PathBuf) -> PlatformResult<Kwin> {
        let owner = call(conn, DBUS, DBUS_PATH, DBUS, "GetNameOwner", &(KWIN,));
        Self::over(conn.clone(), owner.await?, folder).await
    }

    async fn over(conn: Connection, of: String, folder: PathBuf) -> PlatformResult<Kwin> {
        let waiting = Waiting::default();
        let ear = Ear {
            waiting: waiting.clone(),
            of,
        };
        let there = conn.object_server().at(EAR_PATH, ear).await;
        there.map_err(|e| from_zbus(e, "listening to KWin"))?;
        let about = call::<_, String>(&conn, KWIN, "/KWin", KWIN, "supportInformation", &());
        let about = about.await.unwrap_or_default();
        let kwin = Kwin {
            conn,
            version: version(&about),
            folder,
            waiting,
            ids: Mutex::default(),
            one: tokio::sync::Mutex::default(),
            pointer: Mutex::default(),
        };
        kwin.tidy().await;
        Ok(kwin)
    }

    /// Take out the scripts of a deskmage that was killed before it could.
    /// Their files are still there, with its process id in the name.
    async fn tidy(&self) {
        let left = |file: std::fs::DirEntry| {
            let name = file.file_name().into_string().ok()?;
            let name = name.strip_suffix(".js")?;
            let (pid, script) = name.strip_prefix("deskmage-")?.split_once('-')?;
            let (pid, _) = (pid.parse::<u32>().ok()?, script.parse::<u32>().ok()?);
            let runs = pid == std::process::id() || Path::new(&format!("/proc/{pid}")).exists();
            (!runs).then(|| name.to_string())
        };
        let files = std::fs::read_dir(&self.folder).into_iter().flatten();
        for name in files.flatten().filter_map(left) {
            self.take_out(&name).await;
        }
    }

    async fn scripting(
        &self,
        method: &str,
        body: &(impl serde::Serialize + zbus::DynamicType),
    ) -> PlatformResult<zbus::Message> {
        let asked =
            self.conn
                .call_method(Some(KWIN), SCRIPTING_PATH, Some(SCRIPTING), method, body);
        let answer = tokio::time::timeout(CALL_TIMEOUT, asked).await;
        let answer = answer.map_err(|_| PlatformError::Timeout(format!("KWin's {method}")))?;
        answer.map_err(|e| from_zbus(e, method))
    }

    fn name(script: u32) -> String {
        format!("deskmage-{}-{script}", std::process::id())
    }

    /// Have KWin load the script `text`, which is told as `script`: its number
    /// there.
    async fn load(&self, script: u32, text: &str) -> PlatformResult<i32> {
        let me = self.conn.unique_name().map_or("", |n| n.as_str());
        let tell = format!(
            "const tell = what => callDBus('{me}', '{EAR_PATH}', '{EAR}', 'Tell', '{script}', what);"
        );
        let name = Self::name(script);
        let file = self.folder.join(format!("{name}.js"));
        let failed = |e: std::io::Error| PlatformError::Backend(format!("a script for KWin: {e}"));
        let mut new = std::fs::OpenOptions::new();
        let new = new.write(true).create_new(true).mode(0o600);
        let written = new.open(&file).and_then(|mut f| write!(f, "{tell}{text}"));
        written.map_err(failed)?;
        let path = file.to_string_lossy().into_owned();
        let loaded = self.scripting("loadScript", &(path, &name)).await;
        let number = loaded.and_then(|m| {
            let number = m.body().deserialize::<i32>();
            number.map_err(|e| PlatformError::Backend(format!("KWin's loadScript: {e}")))
        });
        if number.is_err() {
            let _ = std::fs::remove_file(&file);
        }
        number
    }

    /// Run the script that KWin has as `number`.
    async fn run(&self, number: i32) -> PlatformResult<()> {
        let path = format!("{SCRIPTING_PATH}/Script{number}");
        call(&self.conn, KWIN, &path, SCRIPT, "run", &()).await
    }

    async fn unload(&self, script: u32) {
        self.take_out(&Self::name(script)).await;
    }

    async fn take_out(&self, name: &str) {
        let _ = std::fs::remove_file(self.folder.join(format!("{name}.js")));
        let _ = self.scripting("unloadScript", &(name,)).await;
    }

    /// What the script `text` answers.
    async fn ask(&self, text: &str) -> PlatformResult<String> {
        let _one = self.one.lock().await;
        let script = SCRIPTS.fetch_add(1, Ordering::SeqCst);
        let (tx, mut rx) = oneshot::channel();
        lock(&self.waiting).insert(script, Waits::Once(tx));
        let answer = async {
            let number = self.load(script, text).await?;
            let run = self.run(number).await;
            let soon = tokio::time::timeout(ANSWERS_WITHIN, &mut rx);
            if let (Ok(()), Ok(Ok(answer))) = (run, soon.await) {
                return Ok(answer);
            }
            self.scripting("start", &()).await?;
            let late = || PlatformError::Timeout("an answer of KWin's script".into());
            let answer = tokio::time::timeout(CALL_TIMEOUT, rx).await;
            answer.map_err(|_| late())?.map_err(|_| late())
        };
        let answer = answer.await;
        lock(&self.waiting).remove(&script);
        self.unload(script).await;
        answer
    }

    /// How far the portal has to turn the wheel for one click of it.
    pub fn a_click(&self) -> i32 {
        match self.version >= TURNS_BY_CLICKS {
            true => 1,
            false => PIXELS_OF_A_CLICK,
        }
    }

    /// Whether it types letters that no layout has.
    pub fn types_anything(&self) -> bool {
        TYPES_ANYTHING.contains(&self.version)
    }

    pub async fn pointer(&self) -> PlatformResult<Pointer> {
        let answer = self.ask(POINTER).await?;
        let now: Pointer = serde_json::from_str(&answer)
            .map_err(|e| PlatformError::Backend(format!("KWin's pointer: {e}")))?;
        *lock(&self.pointer) = Some((Instant::now(), now.clone()));
        Ok(now)
    }

    /// The same, or what it was a moment ago. The screens are where they were:
    /// a step asks for them several times, and a script takes a while.
    pub async fn pointer_lately(&self) -> PlatformResult<Pointer> {
        const LATELY: Duration = Duration::from_secs(1);
        let last = lock(&self.pointer).clone();
        match last.filter(|(at, _)| at.elapsed() < LATELY) {
            Some((_, last)) => Ok(last),
            None => self.pointer().await,
        }
    }

    async fn told(&self) -> PlatformResult<Vec<Told>> {
        let answer = self.ask(LIST).await?;
        serde_json::from_str(&answer)
            .map_err(|e| PlatformError::Backend(format!("KWin's windows: {e}")))
    }

    /// The numbers of `windows`, all there are now.
    fn ids(&self, windows: &[Told]) -> Vec<u32> {
        let mut ids = lock(&self.ids);
        let Ids { of, last } = &mut *ids;
        of.retain(|id, _| windows.iter().any(|w| w.id == *id));
        let number = |w: &Told| {
            *of.entry(w.id.clone()).or_insert_with(|| {
                *last += 1;
                *last
            })
        };
        windows.iter().map(number).collect()
    }

    async fn list(&self) -> PlatformResult<Vec<(Rect, Window)>> {
        let told = self.told().await?;
        let ids = self.ids(&told);
        let window = |(w, id): (Told, u32)| {
            let window = Window {
                id,
                pid: u32::try_from(w.pid).ok().filter(|p| *p > 0),
                title: as_the_app_says(&w.title).to_string(),
                class: w.class.into_iter().filter(|c| !c.is_empty()).collect(),
                frame: rect(w.frame),
                outer: rect(w.outer),
                shown: w.shown,
                active: w.active,
                popup: w.popup,
                fixture: w.fixture,
            };
            (rect(w.whole), window)
        };
        Ok(told.into_iter().zip(ids).map(window).collect())
    }

    async fn activate(&self, id: u32) -> PlatformResult<()> {
        let known = {
            let ids = lock(&self.ids);
            let mut of = ids.of.iter();
            of.find(|(_, n)| **n == id).map(|(w, _)| w.clone())
        };
        let gone = || PlatformError::NotFound("the window is gone".into());
        // The name is KWin's own, a UUID, but a script is made with it.
        let safe = |c: char| c.is_ascii_alphanumeric() || "{}-".contains(c);
        let window = known.filter(|w| w.chars().all(safe)).ok_or_else(gone)?;
        match self.ask(&RAISE.replace("ID", &window)).await?.as_str() {
            "yes" => Ok(()),
            _ => Err(gone()),
        }
    }

    /// Have KWin call `changed`: the script that does.
    async fn watch(&self, changed: Box<dyn Fn() + Send>) -> PlatformResult<u32> {
        let _one = self.one.lock().await;
        let script = SCRIPTS.fetch_add(1, Ordering::SeqCst);
        lock(&self.waiting).insert(script, Waits::Always(changed));
        let runs = async {
            let number = self.load(script, WATCH).await?;
            // It may be another one that this runs.
            self.run(number).await?;
            self.scripting("start", &()).await
        };
        if let Err(e) = runs.await {
            lock(&self.waiting).remove(&script);
            self.unload(script).await;
            return Err(e);
        }
        Ok(script)
    }
}

/// [`Windows`] of KDE on Wayland.
pub struct KwinWindows {
    bus: Arc<BusThread>,
    kwin: Arc<Kwin>,
}

impl KwinWindows {
    /// Fails if this desktop is not KDE's, or its KWin does not tell: that of
    /// Plasma 5 does not.
    pub fn new() -> PlatformResult<KwinWindows> {
        let bus = BusThread::start("deskmage-kwin")?;
        let kwin = bus.block(async move {
            let conn = Connection::session().await;
            let conn = conn.map_err(|e| from_zbus(e, "the session bus"))?;
            let kwin = Kwin::find(&conn).await?;
            kwin.list().await?;
            Ok(kwin)
        })?;
        Ok(KwinWindows {
            bus: Arc::new(bus),
            kwin: Arc::new(kwin),
        })
    }

    fn windows(&self) -> PlatformResult<Vec<(Rect, Window)>> {
        let kwin = self.kwin.clone();
        self.bus.block(async move { kwin.list().await })
    }
}

impl Windows for KwinWindows {
    fn list(&self) -> PlatformResult<Vec<Window>> {
        Ok(self.windows()?.into_iter().map(|(_, w)| w).collect())
    }

    /// What lets clicks through, KWin does not tell: deskmage's own drawings
    /// do.
    fn at(&self, place: Point) -> PlatformResult<Vec<u32>> {
        let ours = Some(std::process::id());
        let windows = self.windows()?;
        let mut from_top = windows.iter().rev();
        let top = from_top.find(|(whole, w)| w.shown && w.pid != ours && whole.contains(place));
        Ok(top.map(|(_, w)| w.id).into_iter().collect())
    }

    fn apps_know(&self) -> bool {
        false
    }

    fn activate(&self, id: u32) -> PlatformResult<()> {
        let kwin = self.kwin.clone();
        self.bus.block(async move { kwin.activate(id).await })
    }

    fn watch(&self, changed: Box<dyn Fn() + Send>) -> PlatformResult<StreamHandle> {
        let kwin = self.kwin.clone();
        let script = self.bus.block(async move { kwin.watch(changed).await })?;
        let (bus, kwin) = (self.bus.clone(), self.kwin.clone());
        Ok(StreamHandle::new(move || {
            lock(&kwin.waiting).remove(&script);
            bus.spawn(async move {
                let _one = kwin.one.lock().await;
                kwin.unload(script).await;
            });
        }))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use zbus::object_server::ObjectServer;

    use super::*;
    use crate::dbus::testing::pair;

    /// A KWin that has these windows. It gives numbers as the real one does:
    /// as many as there are scripts.
    #[derive(Clone, Default)]
    pub struct Fake(pub Arc<Mutex<State>>);

    #[derive(Default)]
    pub struct State {
        pub windows: String,
        /// Where the pointer is.
        pub at: (f64, f64),
        /// Its screens. (The test's portal pushes the pointer over them.)
        pub screens: Vec<Rect>,
        /// How the user moves it at the same time, the last one first.
        pub pushed: Vec<(f64, f64)>,
        /// What it says of itself.
        pub about: String,
        /// The name, the text, and whether it runs.
        scripts: Vec<(String, String, bool)>,
        /// The scripts at `/Scripting/Script…`, by name.
        paths: HashMap<i32, String>,
        raised: Vec<String>,
        starts: u32,
    }

    /// What the text of a script says after `before`, up to `'`.
    fn after<'a>(text: &'a str, before: &str) -> Option<&'a str> {
        let rest = text.split_once(before)?.1;
        rest.split_once('\'').map(|(found, _)| found)
    }

    impl Fake {
        /// Runs `name`: what it sends, and for which script.
        fn run(&self, name: &str) -> Option<(String, String)> {
            let mut s = lock(&self.0);
            let (_, text, runs) = s.scripts.iter_mut().find(|(n, ..)| n == name)?;
            if std::mem::replace(runs, true) {
                return None;
            }
            let script = after(text, "'Tell', '")?.to_string();
            let raised = after(text, "=== '").map(String::from);
            let what = match raised {
                Some(id) => {
                    let known = s.windows.contains(&id);
                    s.raised.push(id);
                    if known { "yes" } else { "no" }.to_string()
                }
                None if text.contains("connect") => String::new(),
                None if text.contains("cursorPos") => {
                    let on = s.screens.iter().map(|r| [r.x, r.y, r.w, r.h]).collect();
                    let pointer = Pointer {
                        at: [s.at.0.round(), s.at.1.round()],
                        screens: on,
                    };
                    format!(
                        r#"{{"at":{:?},"screens":{:?}}}"#,
                        pointer.at, pointer.screens
                    )
                }
                None => s.windows.clone(),
            };
            Some((script, what))
        }

        async fn tell(conn: &Connection, sent: Option<(String, String)>) {
            if let Some(sent) = sent {
                let to: Option<&str> = None;
                let told = conn.call_method(to, EAR_PATH, Some(EAR), "Tell", &sent);
                told.await.unwrap();
            }
        }
    }

    #[zbus::interface(name = "org.kde.kwin.Scripting")]
    impl Fake {
        #[zbus(name = "loadScript")]
        async fn load_script(
            &self,
            #[zbus(object_server)] at: &ObjectServer,
            file: &str,
            name: &str,
        ) -> i32 {
            let text = std::fs::read_to_string(file).unwrap();
            let number = {
                let mut s = lock(&self.0);
                if s.scripts.iter().any(|(n, ..)| n == name) {
                    return -1;
                }
                let number = s.scripts.len() as i32;
                s.scripts.push((name.into(), text, false));
                s.paths.entry(number).or_insert_with(|| name.into());
                number
            };
            let script = FakeScript(self.clone(), number);
            let path = format!("{SCRIPTING_PATH}/Script{number}");
            let _ = at.at(path, script).await;
            number
        }
        #[zbus(name = "unloadScript")]
        fn unload_script(&self, name: &str) -> bool {
            let mut s = lock(&self.0);
            let before = s.scripts.len();
            s.scripts.retain(|(n, ..)| n != name);
            s.paths.retain(|_, n| n != name);
            s.scripts.len() < before
        }
        #[zbus(name = "start")]
        async fn start(&self, #[zbus(connection)] conn: &Connection) {
            let all: Vec<String> = {
                let mut s = lock(&self.0);
                s.starts += 1;
                s.scripts.iter().map(|(n, ..)| n.clone()).collect()
            };
            for name in all {
                Fake::tell(conn, self.run(&name)).await;
            }
        }
    }

    /// The bus, where KWin has its name, and what it says of itself.
    struct FakeBus;

    #[zbus::interface(name = "org.freedesktop.DBus")]
    impl FakeBus {
        fn get_name_owner(&self, name: &str) -> String {
            assert_eq!(name, KWIN);
            ":1.7".into()
        }
    }

    struct FakeAbout(Fake);

    #[zbus::interface(name = "org.kde.KWin")]
    impl FakeAbout {
        #[zbus(name = "supportInformation")]
        fn support_information(&self) -> String {
            lock(&self.0.0).about.clone()
        }
    }

    /// Have `b` serve all of `fake`.
    pub fn serve<'a>(
        b: zbus::connection::Builder<'a>,
        fake: &Fake,
    ) -> zbus::connection::Builder<'a> {
        b.serve_at(SCRIPTING_PATH, fake.clone())
            .serve_at(DBUS_PATH, FakeBus)
            .serve_at("/KWin", FakeAbout(fake.clone()))
    }

    struct FakeScript(Fake, i32);

    #[zbus::interface(name = "org.kde.kwin.Script")]
    impl FakeScript {
        #[zbus(name = "run")]
        async fn run(&self, #[zbus(connection)] conn: &Connection) {
            let name = lock(&self.0.0).paths.get(&self.1).cloned();
            if let Some(name) = name {
                Fake::tell(conn, self.0.run(&name)).await;
            }
        }
    }

    /// As KWin 6.6 tells of Dolphin with a menu open, over the desktop.
    const DOLPHIN: &str = r#"[
      {"id":"{59911f6b}","pid":110843,"title":"","class":["plasmashell","plasmashell"],
       "whole":[0,0,1440,900],"frame":[0,0,1440,900],"outer":[0,0,1440,900],
       "shown":true,"active":false,"popup":false,"fixture":true},
      {"id":"{d7a00f89}","pid":110957,"title":"Documents — Dolphin <2>\u200e",
       "class":["dolphin","org.kde.dolphin"],
       "whole":[340,161,760,578],"frame":[340,189,760,550],"outer":[340,189,760,550],
       "shown":true,"active":true,"popup":false,"fixture":false},
      {"id":"{dec43104}","pid":110957,"title":"","class":["dolphin",""],
       "whole":[560,290,272,405],"frame":[560,290,272,405],"outer":[560,290,272,405],
       "shown":true,"active":false,"popup":true,"fixture":false}]"#;

    /// Runs on a thread of its own, as in deskmage: what is asked from the
    /// test blocks it.
    fn over(fake: &Fake) -> (KwinWindows, Connection) {
        let bus = BusThread::start("test-kwin").unwrap();
        let served = fake.clone();
        let n = SCRIPTS.fetch_add(1, Ordering::SeqCst);
        let folder = format!("deskmage-test-kwin-{}-{n}", std::process::id());
        let folder = std::env::temp_dir().join(folder);
        std::fs::create_dir(&folder).unwrap();
        let (kwin, server) = bus
            .block(async move {
                let (client, server) = pair(|b| serve(b, &served)).await;
                Ok((Kwin::with(&client, folder).await?, server))
            })
            .unwrap();
        let windows = KwinWindows {
            bus: Arc::new(bus),
            kwin: Arc::new(kwin),
        };
        (windows, server)
    }

    #[test]
    fn kwin_tells_of_its_windows() {
        let fake = Fake::default();
        lock(&fake.0).windows = DOLPHIN.into();
        let (kwin, _server) = over(&fake);
        let windows = kwin.list().unwrap();
        let [desktop, dolphin, menu] = &windows[..] else {
            panic!("{windows:?}");
        };
        assert!(desktop.fixture && !dolphin.fixture);
        assert_eq!(dolphin.title, "Documents — Dolphin");
        assert_eq!(dolphin.pid, Some(110_957));
        assert_eq!(dolphin.class, ["dolphin", "org.kde.dolphin"]);
        // Dolphin counts from below the title bar.
        assert_eq!(dolphin.frame, Rect::new(340.0, 189.0, 760.0, 550.0));
        assert!(dolphin.active && dolphin.shown && !dolphin.popup);
        assert!(menu.popup && !menu.active);
        let at = |x, y| kwin.at(Point::new(x, y)).unwrap();
        assert_eq!(at(600.0, 400.0), [menu.id]);
        assert_eq!(at(400.0, 170.0), [dolphin.id], "its title bar");
        assert_eq!(at(10.0, 10.0), [desktop.id]);
        assert!(at(2000.0, 10.0).is_empty());
        // The numbers stay, and none is used again.
        assert_eq!(kwin.list().unwrap(), windows);
        let menu_was = menu.id;
        lock(&fake.0).windows = "[]".into();
        assert_eq!(kwin.list().unwrap(), []);
        lock(&fake.0).windows = DOLPHIN.into();
        assert!(kwin.list().unwrap().iter().all(|w| w.id > menu_was));
        // Nothing is left behind.
        assert!(lock(&fake.0).scripts.is_empty());
        // The folder is empty again, else this fails.
        std::fs::remove_dir(&kwin.kwin.folder).unwrap();
    }

    #[test]
    fn a_script_with_the_number_of_another_one_is_run_all_the_same() {
        let fake = Fake::default();
        {
            // The first of two that somebody else had there is gone.
            let mut s = lock(&fake.0);
            s.windows = DOLPHIN.into();
            s.scripts = vec![("tiles".into(), "1;".into(), true)];
            s.paths.insert(1, "tiles".into());
        }
        let (kwin, _server) = over(&fake);
        assert_eq!(kwin.list().unwrap().len(), 3);
        assert_eq!(lock(&fake.0).starts, 1);
        assert_eq!(lock(&fake.0).scripts.len(), 1, "theirs stays");
        std::fs::remove_dir(&kwin.kwin.folder).unwrap();
    }

    #[test]
    fn a_window_is_raised_and_changes_are_told() {
        let fake = Fake::default();
        lock(&fake.0).windows = DOLPHIN.into();
        let (kwin, _server) = over(&fake);
        let id = kwin.list().unwrap()[1].id;
        kwin.activate(id).unwrap();
        assert_eq!(lock(&fake.0).raised, ["{d7a00f89}"]);
        lock(&fake.0).windows = "[]".into();
        assert!(matches!(kwin.activate(id), Err(PlatformError::NotFound(_))));
        assert!(matches!(kwin.activate(99), Err(PlatformError::NotFound(_))));
        let (tx, rx) = std::sync::mpsc::channel();
        let watch = kwin.watch(Box::new(move || tx.send(()).unwrap())).unwrap();
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(lock(&fake.0).scripts.len(), 1);
        drop(watch);
        // The next question comes after it is gone.
        kwin.list().unwrap();
        assert_eq!(lock(&fake.0).scripts.len(), 0);
        std::fs::remove_dir(&kwin.kwin.folder).unwrap();
    }

    #[test]
    fn scripts_of_a_killed_deskmage_are_taken_out() {
        let fake = Fake::default();
        let (kwin, _server) = over(&fake);
        // No process has a number this high.
        let ours = format!("deskmage-{}-900001", std::process::id());
        let names = [
            "deskmage-4100200300-7",
            &ours,
            "deskmage-notes-7",
            "other-1-2",
        ];
        for name in names {
            std::fs::write(kwin.kwin.folder.join(format!("{name}.js")), "").unwrap();
            let script = (name.to_string(), String::new(), true);
            lock(&fake.0).scripts.push(script);
        }
        let there = kwin.kwin.clone();
        let tidied = async move {
            there.tidy().await;
            Ok(())
        };
        kwin.bus.block(tidied).unwrap();
        let left: Vec<String> = lock(&fake.0).scripts.iter().map(|s| s.0.clone()).collect();
        assert_eq!(left, names[1..]);
        for (name, stays) in names.iter().zip([false, true, true, true]) {
            let file = kwin.kwin.folder.join(format!("{name}.js"));
            assert_eq!(file.exists(), stays, "{name}");
        }
        std::fs::remove_dir_all(&kwin.kwin.folder).unwrap();
    }

    #[test]
    fn what_kwin_can_do_goes_by_its_version() {
        for (about, click, anything) in [
            (
                "KWin Support Information:\nKWin version: 6.6.7\nQt Version: 6.10.2",
                15,
                true,
            ),
            ("KWin version: 6.5.5", 15, false),
            ("KWin version: 6.8.4", 15, true),
            ("KWin version: 6.8.80", 1, false),
            (
                "  KWin version: 6.9.0-dev (compiled against 6.9.0)",
                1,
                false,
            ),
            ("KWin version: 7", 1, false),
            ("", 15, false),
        ] {
            let fake = Fake::default();
            lock(&fake.0).about = about.into();
            let (kwin, _server) = over(&fake);
            let can = (kwin.kwin.a_click(), kwin.kwin.types_anything());
            assert_eq!(can, (click, anything), "{about}");
            std::fs::remove_dir(&kwin.kwin.folder).unwrap();
        }
    }

    #[test]
    fn a_title_is_as_its_app_has_it() {
        for (kwins, own) in [
            ("Documents — Dolphin", "Documents — Dolphin"),
            ("Home <2>\u{200e}", "Home"),
            ("Home <12>", "Home"),
            ("a <b>", "a <b>"),
            ("a <>", "a <>"),
            ("", ""),
        ] {
            assert_eq!(as_the_app_says(kwins), own);
        }
    }
}

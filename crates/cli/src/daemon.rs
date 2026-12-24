//! `deskmage daemon`: serve the NDJSON protocol on a Unix socket.
//!
//! Only the user running the daemon may connect. That is enforced three
//! ways:
//!
//! 1. The socket's directory must be owned by that user, must not be a
//!    symlink, and must be mode `0700`. It is created that way, and an
//!    existing one that is not is refused rather than "fixed".
//! 2. The socket itself is mode `0600`.
//! 3. Every connection's peer credentials are checked before a single byte
//!    is read from it.
//!
//! One daemon serves a socket: it holds a lock on `<socket>.lock` beside
//! it while it runs, so a second one is refused, and never takes over or
//! removes the first one's socket.
//!
//! It serves at most [`MAX_SESSIONS`] sessions at once: more connections
//! wait their turn. A failing `accept` (out of file descriptors, say) is
//! tried again once a session ends or a moment passes, not at once.

use std::ffi::OsString;
use std::future::Future;
use std::io;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use deskmage_core::protocol::serve_connection;
use deskmage_core::runner::Engine;
use tokio::net::{UnixListener, UnixStream};

use crate::retry::Retry;

/// The most sessions served at once.
pub const MAX_SESSIONS: usize = 64;

/// `$XDG_RUNTIME_DIR/deskmage/daemon.sock`, else
/// `deskmage-<uid>/daemon.sock` under `$TMPDIR`, else under `/tmp`.
pub fn default_socket_path() -> PathBuf {
    socket_path_in(
        std::env::var_os("XDG_RUNTIME_DIR"),
        std::env::var_os("TMPDIR"),
        rustix::process::geteuid().as_raw(),
    )
}

/// The socket's path from the runtime and temporary directories given.
/// The runtime directory is the user's own; a temporary one may be shared
/// (`/tmp` is), so the directory there is named for the user, and another
/// user's cannot stand in its way. A directory that is empty or not an
/// absolute path is ignored, so the socket is never put under the working
/// directory.
fn socket_path_in(runtime: Option<OsString>, tmp: Option<OsString>, uid: u32) -> PathBuf {
    let usable = |v: Option<OsString>| v.map(PathBuf::from).filter(|p| p.is_absolute());
    match usable(runtime) {
        Some(dir) => dir.join("deskmage"),
        None => usable(tmp)
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join(format!("deskmage-{uid}")),
    }
    .join("daemon.sock")
}

/// This process's effective uid.
pub fn own_uid() -> io::Result<u32> {
    Ok(rustix::process::geteuid().as_raw())
}

fn refuse(path: &Path, why: String) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("{}: {why}", path.display()),
    )
}

/// Create (or verify) the private socket directory.
pub fn prepare_dir(dir: &Path, owner: u32) -> io::Result<()> {
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let md = std::fs::symlink_metadata(dir)?;
    if !md.file_type().is_dir() {
        return Err(refuse(
            dir,
            "is not a directory (symlinks are refused)".into(),
        ));
    }
    if md.uid() != owner {
        return Err(refuse(
            dir,
            format!("is owned by uid {}, not {owner}", md.uid()),
        ));
    }
    if md.mode() & 0o077 != 0 {
        return Err(refuse(
            dir,
            format!("has mode {:o}; it must be 700", md.mode() & 0o777),
        ));
    }
    Ok(())
}

/// The daemon's socket, and its claim on it: the lock on
/// `<socket>.lock`, held as long as this lives.
#[derive(Debug)]
pub struct Listener {
    socket: UnixListener,
    _claim: std::fs::File,
}

impl Listener {
    pub async fn accept(&self) -> io::Result<(UnixStream, tokio::net::unix::SocketAddr)> {
        self.socket.accept().await
    }
}

/// Where connections come from: the daemon's socket, or a test's.
trait Incoming: Sync {
    fn next(&self) -> impl Future<Output = io::Result<UnixStream>> + Send;
}

impl Incoming for Listener {
    async fn next(&self) -> io::Result<UnixStream> {
        self.accept().await.map(|(s, _)| s)
    }
}

fn in_use(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::AddrInUse,
        format!("{}: another daemon is serving it", path.display()),
    )
}

/// Lock `<socket>.lock` (in the private directory) for this daemon, or
/// say that another daemon holds it. The file stays when the daemon ends:
/// removing it could let two daemons lock two different files.
fn claim(path: &Path) -> io::Result<std::fs::File> {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".lock");
    let lock = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path.with_file_name(name))?;
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(std::fs::TryLockError::WouldBlock) => Err(in_use(path)),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

/// Bind the daemon socket. Returns the listener and the uid allowed to
/// connect.
pub async fn bind(path: &Path) -> io::Result<(Listener, u32)> {
    let owner = own_uid()?;
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .ok_or_else(|| refuse(path, "needs a parent directory".into()))?;
    prepare_dir(dir, owner)?;
    // From here on no other daemon serves this socket, so a socket file
    // found here is one that a daemon left behind.
    let claim = claim(path)?;
    if let Ok(md) = std::fs::symlink_metadata(path) {
        if !md.file_type().is_socket() {
            return Err(refuse(path, "exists and is not a socket".into()));
        }
        // Unless a daemon from before the lock still answers on it.
        if UnixStream::connect(path).await.is_ok() {
            return Err(in_use(path));
        }
        std::fs::remove_file(path)?;
    }
    let socket = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok((
        Listener {
            socket,
            _claim: claim,
        },
        owner,
    ))
}

pub fn peer_allowed(peer_uid: u32, owner: u32) -> bool {
    peer_uid == owner
}

/// Remove the socket file once the daemon is done with it.
pub fn release(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// Accept sessions until `shutdown` resolves, then stop the running batch
/// and close every session.
pub async fn serve(
    listener: Listener,
    owner: u32,
    engine: Arc<Engine>,
    shutdown: impl Future<Output = ()>,
) -> io::Result<()> {
    serve_from(&listener, owner, engine, shutdown, MAX_SESSIONS).await
}

async fn serve_from(
    incoming: &impl Incoming,
    owner: u32,
    engine: Arc<Engine>,
    shutdown: impl Future<Output = ()>,
    max_sessions: usize,
) -> io::Result<()> {
    tokio::pin!(shutdown);
    let mut sessions = tokio::task::JoinSet::new();
    let mut next_session = 1u64;
    let mut retry = Retry::default();
    loop {
        tokio::select! {
            () = &mut shutdown => break,
            // At the most sessions, the next connection waits for one to
            // end.
            accepted = incoming.next(), if sessions.len() < max_sessions => {
                let stream = match accepted {
                    Ok(s) => {
                        retry.succeeded();
                        s
                    }
                    Err(e) => {
                        // Out of file descriptors, say: trying again at
                        // once would fail again at once, forever. Again
                        // once a session ends (freeing one) or a moment
                        // passes.
                        let (wait, say) = retry.failed();
                        if say {
                            eprintln!(
                                "deskmage daemon: accept failed ({} in a row): {e}",
                                retry.failures()
                            );
                        }
                        let until = tokio::time::Instant::now() + wait;
                        tokio::select! {
                            () = &mut shutdown => break,
                            () = tokio::time::sleep_until(until) => {}
                            Some(_) = sessions.join_next(), if !sessions.is_empty() => {}
                        }
                        continue;
                    }
                };
                match stream.peer_cred() {
                    Ok(c) if peer_allowed(c.uid(), owner) => {}
                    Ok(c) => {
                        eprintln!("deskmage daemon: refused a connection from uid {}", c.uid());
                        continue;
                    }
                    Err(e) => {
                        eprintln!("deskmage daemon: refused a connection without peer credentials: {e}");
                        continue;
                    }
                }
                let id = next_session;
                next_session += 1;
                let (r, w) = stream.into_split();
                let eng = engine.clone();
                sessions.spawn(async move {
                    if let Err(e) = serve_connection(eng, r, w, id).await {
                        eprintln!("deskmage daemon: session {id}: {e}");
                    }
                });
            }
            Some(_) = sessions.join_next(), if !sessions.is_empty() => {}
        }
    }
    engine.abort_current();
    sessions.shutdown().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("odt-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[tokio::test]
    async fn the_socket_directory_must_be_private() {
        let me = own_uid().unwrap();
        assert!(peer_allowed(me, me) && !peer_allowed(me + 1, me) && !peer_allowed(0, me.max(1)));

        let ok = scratch("ok");
        prepare_dir(&ok, me).unwrap();
        assert_eq!(std::fs::metadata(&ok).unwrap().mode() & 0o777, 0o700);
        prepare_dir(&ok, me).unwrap();

        let open = scratch("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            prepare_dir(&open, me)
                .unwrap_err()
                .to_string()
                .contains("must be 700")
        );

        let link = scratch("link");
        std::os::unix::fs::symlink(&ok, &link).unwrap();
        assert!(
            prepare_dir(&link, me)
                .unwrap_err()
                .to_string()
                .contains("symlinks are refused")
        );

        assert!(
            prepare_dir(&ok, me + 1)
                .unwrap_err()
                .to_string()
                .contains("is owned by uid")
        );
        for d in [ok, open] {
            std::fs::remove_dir_all(d).unwrap();
        }
        std::fs::remove_file(link).unwrap();
    }

    #[tokio::test]
    async fn bind_makes_a_private_socket_and_replaces_only_stale_ones() {
        let dir = scratch("bind");
        let path = dir.join("d.sock");
        let (listener, owner) = bind(&path).await.unwrap();
        assert_eq!(owner, own_uid().unwrap());
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        // A live daemon is never displaced.
        assert_eq!(
            bind(&path).await.unwrap_err().kind(),
            io::ErrorKind::AddrInUse
        );
        drop(listener);
        // A stale socket file is replaced.
        let (_listener, _) = bind(&path).await.unwrap();
        // A regular file in the socket's place is not touched.
        let other = dir.join("file");
        std::fs::write(&other, b"keep").unwrap();
        assert!(
            bind(&other)
                .await
                .unwrap_err()
                .to_string()
                .contains("not a socket")
        );
        assert_eq!(std::fs::read(&other).unwrap(), b"keep");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_default_socket_is_the_users_own_and_never_under_the_working_directory() {
        let at = |runtime: Option<&str>, tmp: Option<&str>| {
            socket_path_in(runtime.map(Into::into), tmp.map(Into::into), 501)
        };
        assert_eq!(
            at(Some("/run/user/501"), Some("/tmp")),
            Path::new("/run/user/501/deskmage/daemon.sock")
        );
        assert_eq!(
            at(None, Some("/var/folders/x/T/")),
            Path::new("/var/folders/x/T/deskmage-501/daemon.sock")
        );
        assert_eq!(at(None, None), Path::new("/tmp/deskmage-501/daemon.sock"));
        // Empty or relative: skipped.
        for (runtime, tmp) in [
            (Some(""), None),
            (Some("run"), Some("")),
            (None, Some("tmp")),
        ] {
            assert_eq!(
                at(runtime, tmp),
                Path::new("/tmp/deskmage-501/daemon.sock"),
                "{runtime:?} {tmp:?}"
            );
        }
        assert_eq!(
            at(Some(""), Some("/var/tmp")),
            Path::new("/var/tmp/deskmage-501/daemon.sock")
        );
        // In a shared directory, each user has their own.
        assert_ne!(
            socket_path_in(None, None, 501),
            socket_path_in(None, None, 502)
        );
        assert!(default_socket_path().is_absolute());
    }

    #[tokio::test]
    async fn a_second_daemon_never_takes_over_a_running_ones_socket() {
        let dir = scratch("claim");
        let path = dir.join("d.sock");
        let (first, _) = bind(&path).await.unwrap();
        // Its socket cannot be connected to for now (here: its mode),
        // which does not make it stale.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        let e = bind(&path).await.expect_err("a second daemon was bound");
        assert_eq!(e.kind(), io::ErrorKind::AddrInUse, "{e}");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        // The first one's socket is still there, and still its.
        let _client = UnixStream::connect(&path).await.unwrap();
        first.accept().await.unwrap();
        // Two daemons starting at once: one gets the socket.
        let other = dir.join("e.sock");
        let (a, b) = tokio::join!(bind(&other), bind(&other));
        assert!(a.is_ok() != b.is_ok(), "{:?} {:?}", a.err(), b.err());
        // Once the first has gone (its socket left behind, as after a
        // crash), the next one takes the socket.
        drop(first);
        assert!(path.exists());
        let (_next, _) = bind(&path).await.unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A socket's stand-in: it hands out what the test sends it, in order,
    /// and counts what it handed out.
    struct Fake {
        queue: tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<io::Result<UnixStream>>>,
        taken: std::sync::atomic::AtomicUsize,
        took: tokio::sync::Notify,
    }

    type Feed = tokio::sync::mpsc::UnboundedSender<io::Result<UnixStream>>;

    fn fake() -> (Feed, Arc<Fake>) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let f = Fake {
            queue: tokio::sync::Mutex::new(rx),
            taken: Default::default(),
            took: tokio::sync::Notify::new(),
        };
        (tx, Arc::new(f))
    }

    impl Incoming for Fake {
        async fn next(&self) -> io::Result<UnixStream> {
            let got = self.queue.lock().await.recv().await;
            let Some(got) = got else {
                return std::future::pending().await;
            };
            self.taken.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.took.notify_one();
            got
        }
    }

    impl Fake {
        fn taken(&self) -> usize {
            self.taken.load(std::sync::atomic::Ordering::SeqCst)
        }

        /// Once it has handed out `n`.
        async fn until(&self, n: usize) {
            while self.taken() < n {
                self.took.notified().await;
            }
        }
    }

    /// Out of file descriptors.
    fn emfile() -> io::Error {
        io::Error::from_raw_os_error(rustix::io::Errno::MFILE.raw_os_error())
    }

    /// The daemon over `fake`, with at most `max` sessions; stopped by
    /// sending on the returned channel.
    fn spawn_serve(
        fake: &Arc<Fake>,
        max: usize,
    ) -> (
        tokio::sync::oneshot::Sender<()>,
        tokio::task::JoinHandle<io::Result<()>>,
    ) {
        let rig = deskmage_bench::rig::Rig::basic(deskmage_bench::sim::SimConfig::default());
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let fake = fake.clone();
        let server = tokio::spawn(async move {
            let shutdown = async {
                let _ = stopped.await;
            };
            serve_from(&*fake, own_uid()?, rig.engine.clone(), shutdown, max).await
        });
        (stop, server)
    }

    struct Client {
        lines: tokio::io::Lines<tokio::io::BufReader<tokio::net::unix::OwnedReadHalf>>,
        w: tokio::net::unix::OwnedWriteHalf,
    }

    impl Client {
        fn new(s: UnixStream) -> Self {
            use tokio::io::AsyncBufReadExt;
            let (r, w) = s.into_split();
            Client {
                lines: tokio::io::BufReader::new(r).lines(),
                w,
            }
        }

        async fn say_hello(&mut self) {
            use tokio::io::AsyncWriteExt;
            let hello =
                r#"{"v":1,"id":1,"type":"hello","client":"t","protocol":{"major":1,"minor":0}}"#;
            self.w
                .write_all(format!("{hello}\n").as_bytes())
                .await
                .unwrap();
        }

        async fn welcomed(&mut self) {
            loop {
                let line = self.lines.next_line().await.unwrap().expect("open");
                if line.contains(r#""type":"welcome""#) {
                    return;
                }
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_failing_accept_is_tried_again_after_a_wait_or_a_session_ending() {
        let (feed, fake) = fake();
        let (c, s) = UnixStream::pair().unwrap();
        feed.send(Ok(s)).unwrap();
        for _ in 0..1000 {
            feed.send(Err(emfile())).unwrap();
        }
        let started = tokio::time::Instant::now();
        let (stop, server) = spawn_serve(&fake, MAX_SESSIONS);
        let mut c = Client::new(c);
        c.say_hello().await;
        c.welcomed().await;
        // After each failure, a wait: 10 ms, 20, 40, 80 before the fifth.
        fake.until(6).await;
        let waited = started.elapsed();
        assert!(
            waited >= Duration::from_millis(150),
            "tried again at once: five failures in {waited:?}"
        );
        // The eighth failure waits a second, unless a session ends first,
        // which frees a descriptor: then it tries again at once.
        fake.until(9).await;
        let ended = tokio::time::Instant::now();
        drop(c);
        fake.until(10).await;
        let after = ended.elapsed();
        assert!(
            after < Duration::from_millis(100),
            "a session ended, yet it waited {after:?}"
        );
        stop.send(()).unwrap();
        server.await.unwrap().unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn past_the_most_sessions_a_connection_waits_for_one_to_end() {
        let (feed, fake) = fake();
        let mut clients = Vec::new();
        for _ in 0..3 {
            let (c, s) = UnixStream::pair().unwrap();
            feed.send(Ok(s)).unwrap();
            clients.push(Client::new(c));
        }
        let (stop, server) = spawn_serve(&fake, 2);
        for c in &mut clients {
            c.say_hello().await;
        }
        clients[0].welcomed().await;
        clients[1].welcomed().await;
        // The third is not even taken from the socket while two run.
        let early = tokio::time::timeout(Duration::from_secs(5), clients[2].welcomed()).await;
        assert!(early.is_err(), "a third session ran beside two");
        assert_eq!(fake.taken(), 2);
        // One ends: the third is served.
        drop(clients.remove(0));
        clients[1].welcomed().await;
        assert_eq!(fake.taken(), 3);
        stop.send(()).unwrap();
        server.await.unwrap().unwrap();
    }
}

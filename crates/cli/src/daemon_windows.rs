//! `deskmage daemon` on Windows: the NDJSON protocol on a named pipe.
//!
//! Only the user running the daemon may connect. That is enforced three
//! ways:
//!
//! 1. The pipe is named for the user (`\\.\pipe\deskmage-<SID>`) and its
//!    first instance must be new: a pipe of that name made first by anyone
//!    else stops the daemon rather than being shared. That first instance
//!    is kept, disconnected (no client can open it), for as long as the
//!    daemon runs: the name is never free for someone else to take while
//!    the instances clients use come and go.
//! 2. Its DACL lets only that user open it, and remote clients are refused.
//! 3. Every connection's client process is checked to run as that user
//!    before a single byte is read from it.
//!
//! It serves at most [`MAX_SESSIONS`] sessions at once: more clients wait
//! their turn. A pipe instance that cannot be made (out of resources) is
//! made again once a session ends or a moment passes; the daemon and its
//! sessions carry on.

use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use deskmage_core::protocol::serve_connection;
use deskmage_core::runner::Engine;
use deskmage_platform_win::pipe;
use tokio::net::windows::named_pipe::NamedPipeServer;

use crate::retry::Retry;

/// The most sessions served at once.
pub const MAX_SESSIONS: usize = 64;

/// The pipe's name for the user with this SID.
pub fn pipe_name(sid: &str) -> String {
    format!(r"\\.\pipe\deskmage-{sid}")
}

/// `\\.\pipe\deskmage-<SID>`: this user's pipe.
pub fn default_socket_path() -> PathBuf {
    PathBuf::from(pipe_name(
        &pipe::user_sid().unwrap_or_else(|_| "unknown-user".into()),
    ))
}

pub fn peer_allowed(peer: &str, owner: &str) -> bool {
    peer == owner
}

/// The pipe, and its instance waiting for the next client (none while
/// one cannot be made).
pub struct Listener {
    name: String,
    owner: String,
    /// The pipe's first instance, holding its name: disconnected, so no
    /// client reaches it.
    _anchor: NamedPipeServer,
    next: Option<NamedPipeServer>,
}

fn pipe_path(path: &Path) -> io::Result<String> {
    path.to_str()
        .filter(|n| n.starts_with(r"\\.\pipe\"))
        .map(str::to_owned)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(r"{}: a daemon pipe is named \\.\pipe\…", path.display()),
            )
        })
}

/// Make the pipe. Returns it and the SID allowed to connect.
pub async fn bind(path: &Path) -> io::Result<(Listener, String)> {
    let name = pipe_path(path)?;
    let owner = pipe::user_sid()?;
    let anchor = pipe::create(&name, &owner, true).map_err(|e| {
        // ERROR_ACCESS_DENIED: the name is taken.
        if e.raw_os_error() == Some(5) {
            io::Error::new(
                io::ErrorKind::AddrInUse,
                format!("{name}: another daemon, or another program, holds this pipe"),
            )
        } else {
            e
        }
    })?;
    // Disconnected, an instance takes no client until it listens again,
    // which this one never does.
    anchor.disconnect()?;
    let next = pipe::create(&name, &owner, false)?;
    Ok((
        Listener {
            name,
            owner: owner.clone(),
            _anchor: anchor,
            next: Some(next),
        },
        owner,
    ))
}

/// Accept sessions until `shutdown` resolves, then stop the running batch
/// and close every session.
pub async fn serve(
    listener: Listener,
    owner: String,
    engine: Arc<Engine>,
    shutdown: impl Future<Output = ()>,
) -> io::Result<()> {
    serve_capped(listener, owner, engine, shutdown, MAX_SESSIONS).await
}

async fn serve_capped(
    mut listener: Listener,
    owner: String,
    engine: Arc<Engine>,
    shutdown: impl Future<Output = ()>,
    max_sessions: usize,
) -> io::Result<()> {
    tokio::pin!(shutdown);
    let mut sessions = tokio::task::JoinSet::new();
    let mut next_session = 1u64;
    let mut retry = Retry::default();
    loop {
        // The instance the next client connects to. Making one can fail
        // (out of resources): then again once a session ends or a moment
        // passes, while the sessions there are carry on.
        let Some(next) = listener.next.as_mut() else {
            match pipe::create(&listener.name, &listener.owner, false) {
                Ok(p) => {
                    retry.succeeded();
                    listener.next = Some(p);
                }
                Err(e) => {
                    let (wait, say) = retry.failed();
                    if say {
                        eprintln!(
                            "deskmage daemon: the pipe's next instance cannot be made ({} in a row): {e}",
                            retry.failures()
                        );
                    }
                    let until = tokio::time::Instant::now() + wait;
                    tokio::select! {
                        () = &mut shutdown => break,
                        () = tokio::time::sleep_until(until) => {}
                        Some(_) = sessions.join_next(), if !sessions.is_empty() => {}
                    }
                }
            }
            continue;
        };
        tokio::select! {
            () = &mut shutdown => break,
            // At the most sessions, the next client waits for one to end.
            connected = next.connect(), if sessions.len() < max_sessions => {
                // This instance is the client's; the next one is made above.
                let Some(stream) = listener.next.take() else {
                    continue;
                };
                if let Err(e) = connected {
                    eprintln!("deskmage daemon: a connection failed: {e}");
                    continue;
                }
                match pipe::client_sid(&stream) {
                    Ok(sid) if peer_allowed(&sid, &owner) => {}
                    Ok(sid) => {
                        eprintln!("deskmage daemon: refused a connection from {sid}");
                        continue;
                    }
                    Err(e) => {
                        eprintln!("deskmage daemon: refused a connection it could not identify: {e}");
                        continue;
                    }
                }
                let id = next_session;
                next_session += 1;
                let (r, w) = tokio::io::split(stream);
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

/// Nothing is left behind: a pipe goes with its last handle.
pub fn release(_: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pipe_is_the_users_own() {
        let name = pipe_name("S-1-5-21-1-2-3-1001");
        assert_eq!(name, r"\\.\pipe\deskmage-S-1-5-21-1-2-3-1001");
        assert!(pipe_path(Path::new(&name)).is_ok());
        assert!(pipe_path(Path::new(r"C:\Users\u\daemon.sock")).is_err());
        assert!(peer_allowed("S-1-5-21-1", "S-1-5-21-1"));
        assert!(!peer_allowed("S-1-5-21-2", "S-1-5-21-1"));
    }

    #[tokio::test]
    async fn only_one_daemon_holds_the_pipe() {
        let name = format!(r"\\.\pipe\deskmage-test-{}", std::process::id());
        let (listener, owner) = bind(Path::new(&name)).await.unwrap();
        assert_eq!(owner, pipe::user_sid().unwrap());
        assert_eq!(
            bind(Path::new(&name)).await.err().map(|e| e.kind()),
            Some(io::ErrorKind::AddrInUse)
        );
        // The bridge's end sees this user's process serving it.
        let client = pipe::open(&name).await.unwrap();
        assert_eq!(pipe::server_sid(&client).unwrap(), owner);
        drop(client);
        drop(listener);
    }

    const HELLO: &str =
        r#"{"v":1,"id":1,"type":"hello","client":"t","protocol":{"major":1,"minor":0}}"#;

    struct Client {
        lines: tokio::io::Lines<
            tokio::io::BufReader<
                tokio::io::ReadHalf<tokio::net::windows::named_pipe::NamedPipeClient>,
            >,
        >,
        w: tokio::io::WriteHalf<tokio::net::windows::named_pipe::NamedPipeClient>,
    }

    impl Client {
        async fn open(name: &str) -> Self {
            use tokio::io::AsyncBufReadExt;
            let (r, w) = tokio::io::split(pipe::open(name).await.unwrap());
            Client {
                lines: tokio::io::BufReader::new(r).lines(),
                w,
            }
        }

        async fn say_hello(&mut self) {
            use tokio::io::AsyncWriteExt;
            self.w
                .write_all(format!("{HELLO}\n").as_bytes())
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

    fn engine() -> Arc<Engine> {
        deskmage_bench::rig::Rig::basic(deskmage_bench::sim::SimConfig::default())
            .engine
            .clone()
    }

    #[tokio::test]
    async fn a_pipe_instance_that_cannot_be_made_stops_nothing() {
        let name = format!(r"\\.\pipe\deskmage-test-next-{}", std::process::id());
        let (mut listener, owner) = bind(Path::new(&name)).await.unwrap();
        // Every instance after the first fails to be made: its DACL names
        // no SID.
        listener.owner = "S-1-not-a-sid".into();
        assert!(pipe::create(&name, &listener.owner, false).is_err());
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(serve(listener, owner, engine(), async {
            let _ = stopped.await;
        }));
        // The client on the first instance is served all the same.
        let mut c = Client::open(&name).await;
        c.say_hello().await;
        c.welcomed().await;
        stop.send(()).unwrap();
        server.await.unwrap().unwrap();
    }

    /// A refused client, with no session running and no next instance
    /// to be made, leaves the pipe's name held all the same.
    #[tokio::test]
    async fn the_pipe_stays_the_daemons_while_no_instance_serves() {
        let name = format!(r"\\.\pipe\deskmage-test-held-{}", std::process::id());
        let (mut listener, _) = bind(Path::new(&name)).await.unwrap();
        // No instance after the first can be made, and every client is
        // refused (it is not SYSTEM).
        listener.owner = "S-1-not-a-sid".into();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(serve(listener, "S-1-5-18".into(), engine(), async {
            let _ = stopped.await;
        }));
        // Refused: the daemon's end goes, and nothing comes.
        let mut c = Client::open(&name).await;
        assert!(matches!(c.lines.next_line().await, Ok(None) | Err(_)));
        // The name is still taken: nobody else can make the pipe.
        assert_eq!(
            bind(Path::new(&name)).await.err().map(|e| e.kind()),
            Some(io::ErrorKind::AddrInUse)
        );
        stop.send(()).unwrap();
        server.await.unwrap().unwrap();
    }

    /// The bridge opens the pipe anonymously: whoever serves it cannot
    /// learn who opened it by acting as the client.
    #[tokio::test]
    async fn the_bridge_does_not_let_the_server_act_as_it() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let name = format!(r"\\.\pipe\deskmage-test-anon-{}", std::process::id());
        let sid = pipe::user_sid().unwrap();
        let server = pipe::create(&name, &sid, true).unwrap();
        let mut client = pipe::open(&name).await.unwrap();
        server.connect().await.unwrap();
        // A server acts as its client as of a message it read.
        client.write_all(b"x").await.unwrap();
        let mut server = server;
        let mut one = [0u8; 1];
        server.read_exact(&mut one).await.unwrap();
        assert!(!pipe::client_identifiable(&server).unwrap());
        // As opened without asking for anonymity, it would be known.
        let known = format!(r"\\.\pipe\deskmage-test-known-{}", std::process::id());
        let mut server = pipe::create(&known, &sid, true).unwrap();
        let mut client = tokio::net::windows::named_pipe::ClientOptions::new()
            .open(&known)
            .unwrap();
        server.connect().await.unwrap();
        client.write_all(b"x").await.unwrap();
        server.read_exact(&mut one).await.unwrap();
        assert!(pipe::client_identifiable(&server).unwrap());
    }

    #[tokio::test(start_paused = true)]
    async fn past_the_most_sessions_a_client_waits_for_one_to_end() {
        let name = format!(r"\\.\pipe\deskmage-test-most-{}", std::process::id());
        let (listener, owner) = bind(Path::new(&name)).await.unwrap();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(serve_capped(
            listener,
            owner,
            engine(),
            async {
                let _ = stopped.await;
            },
            1,
        ));
        let mut a = Client::open(&name).await;
        a.say_hello().await;
        a.welcomed().await;
        // The next instance is there to open, but nobody serves it while
        // one session runs.
        let mut b = Client::open(&name).await;
        b.say_hello().await;
        let early = tokio::time::timeout(std::time::Duration::from_secs(5), b.welcomed()).await;
        assert!(early.is_err(), "a second session ran beside the first");
        drop(a);
        b.welcomed().await;
        stop.send(()).unwrap();
        server.await.unwrap().unwrap();
    }
}

//! `opendive daemon` on Windows: the NDJSON protocol on a named pipe.
//!
//! Only the user running the daemon may connect. That is enforced three
//! ways:
//!
//! 1. The pipe is named for the user (`\\.\pipe\opendive-<SID>`) and its
//!    first instance must be new: a pipe of that name made first by anyone
//!    else stops the daemon rather than being shared.
//! 2. Its DACL lets only that user open it, and remote clients are refused.
//! 3. Every connection's client process is checked to run as that user
//!    before a single byte is read from it.

use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use opendive_core::protocol::serve_connection;
use opendive_core::runner::Engine;
use opendive_platform_win::pipe;
use tokio::net::windows::named_pipe::NamedPipeServer;

/// The pipe's name for the user with this SID.
pub fn pipe_name(sid: &str) -> String {
    format!(r"\\.\pipe\opendive-{sid}")
}

/// `\\.\pipe\opendive-<SID>`: this user's pipe.
pub fn default_socket_path() -> PathBuf {
    PathBuf::from(pipe_name(
        &pipe::user_sid().unwrap_or_else(|_| "unknown-user".into()),
    ))
}

pub fn peer_allowed(peer: &str, owner: &str) -> bool {
    peer == owner
}

/// An instance waiting for the next client.
pub struct Listener {
    name: String,
    owner: String,
    next: NamedPipeServer,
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
    let next = pipe::create(&name, &owner, true).map_err(|e| {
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
    Ok((
        Listener {
            name,
            owner: owner.clone(),
            next,
        },
        owner,
    ))
}

/// Accept sessions until `shutdown` resolves, then stop the running batch
/// and close every session.
pub async fn serve(
    mut listener: Listener,
    owner: String,
    engine: Arc<Engine>,
    shutdown: impl Future<Output = ()>,
) -> io::Result<()> {
    tokio::pin!(shutdown);
    let mut sessions = tokio::task::JoinSet::new();
    let mut next_session = 1u64;
    loop {
        tokio::select! {
            () = &mut shutdown => break,
            connected = listener.next.connect() => {
                // This instance is the client's; the next one waits.
                let fresh = pipe::create(&listener.name, &listener.owner, false)?;
                let stream = std::mem::replace(&mut listener.next, fresh);
                if let Err(e) = connected {
                    eprintln!("opendive daemon: a connection failed: {e}");
                    continue;
                }
                match pipe::client_sid(&stream) {
                    Ok(sid) if peer_allowed(&sid, &owner) => {}
                    Ok(sid) => {
                        eprintln!("opendive daemon: refused a connection from {sid}");
                        continue;
                    }
                    Err(e) => {
                        eprintln!("opendive daemon: refused a connection it could not identify: {e}");
                        continue;
                    }
                }
                let id = next_session;
                next_session += 1;
                let (r, w) = tokio::io::split(stream);
                let eng = engine.clone();
                sessions.spawn(async move {
                    if let Err(e) = serve_connection(eng, r, w, id).await {
                        eprintln!("opendive daemon: session {id}: {e}");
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
        assert_eq!(name, r"\\.\pipe\opendive-S-1-5-21-1-2-3-1001");
        assert!(pipe_path(Path::new(&name)).is_ok());
        assert!(pipe_path(Path::new(r"C:\Users\u\daemon.sock")).is_err());
        assert!(peer_allowed("S-1-5-21-1", "S-1-5-21-1"));
        assert!(!peer_allowed("S-1-5-21-2", "S-1-5-21-1"));
    }

    #[tokio::test]
    async fn only_one_daemon_holds_the_pipe() {
        let name = format!(r"\\.\pipe\opendive-test-{}", std::process::id());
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
}

//! `opendive daemon`: serve the NDJSON protocol on a Unix socket.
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

use std::future::Future;
use std::io;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use opendive_core::protocol::serve_connection;
use opendive_core::runner::Engine;
use tokio::net::{UnixListener, UnixStream};

/// `$XDG_RUNTIME_DIR/opendive/daemon.sock`, else under `$TMPDIR` (per-user
/// on macOS), else `/tmp`.
pub fn default_socket_path() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .or_else(|| std::env::var_os("TMPDIR"))
        .map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
    base.join("opendive").join("daemon.sock")
}

/// This process's effective uid, from the kernel's peer credentials on a
/// socket pair (no libc, no `unsafe`). Needs a Tokio runtime.
pub fn own_uid() -> io::Result<u32> {
    let (a, _b) = UnixStream::pair()?;
    Ok(a.peer_cred()?.uid())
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

/// Bind the daemon socket. Returns the listener and the uid allowed to
/// connect.
pub async fn bind(path: &Path) -> io::Result<(UnixListener, u32)> {
    let owner = own_uid()?;
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .ok_or_else(|| refuse(path, "needs a parent directory".into()))?;
    prepare_dir(dir, owner)?;
    if let Ok(md) = std::fs::symlink_metadata(path) {
        if !md.file_type().is_socket() {
            return Err(refuse(path, "exists and is not a socket".into()));
        }
        if UnixStream::connect(path).await.is_ok() {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                format!("{}: another daemon is listening", path.display()),
            ));
        }
        // Left behind by a daemon that did not shut down cleanly.
        std::fs::remove_file(path)?;
    }
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok((listener, owner))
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
    listener: UnixListener,
    owner: u32,
    engine: Arc<Engine>,
    shutdown: impl Future<Output = ()>,
) -> io::Result<()> {
    tokio::pin!(shutdown);
    let mut sessions = tokio::task::JoinSet::new();
    let mut next_session = 1u64;
    loop {
        tokio::select! {
            () = &mut shutdown => break,
            accepted = listener.accept() => {
                let stream = match accepted {
                    Ok((s, _)) => s,
                    Err(e) => {
                        eprintln!("opendive daemon: accept failed: {e}");
                        continue;
                    }
                };
                match stream.peer_cred() {
                    Ok(c) if peer_allowed(c.uid(), owner) => {}
                    Ok(c) => {
                        eprintln!("opendive daemon: refused a connection from uid {}", c.uid());
                        continue;
                    }
                    Err(e) => {
                        eprintln!("opendive daemon: refused a connection without peer credentials: {e}");
                        continue;
                    }
                }
                let id = next_session;
                next_session += 1;
                let (r, w) = stream.into_split();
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

#[cfg(test)]
mod tests {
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
}

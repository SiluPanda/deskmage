//! A model that one `deskmage` keeps loaded for the others: `deskmage models
//! keep` runs its server and leaves a note about it, and a planner that wants
//! just that model asks this server instead of loading one of its own.
//!
//! The note has the server's key in it, so it goes in a directory that only
//! the user can read. The caller sees to that. While the server runs, its
//! keeper holds a lock beside the note: a note that a crash left behind has
//! none, and nobody is sent there.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use deskmage_core::secret::Secret;
use serde::{Deserialize, Serialize};

use super::{ModelServer, ServerSpec};

const NOTE: &str = "kept-model.json";
const LOCK: &str = "kept-model.lock";

#[derive(Serialize, Deserialize)]
struct Note {
    port: u16,
    key: String,
    /// The program and its arguments: only the same are of use to another.
    runs: Vec<String>,
}

fn runs(spec: &ServerSpec) -> Vec<String> {
    let program = spec.program.to_string_lossy().into_owned();
    std::iter::once(program)
        .chain(spec.args.iter().cloned())
        .collect()
}

/// The lock on `dir`'s note, as a file. Private to the user where files have
/// modes.
fn open(path: &Path) -> io::Result<File> {
    let mut o = OpenOptions::new();
    o.create(true).write(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(path)
}

/// A server that this process keeps running for others. Dropped, it stops,
/// and its note goes.
pub struct Keeper {
    note: PathBuf,
    server: ModelServer,
    _lock: File,
}

impl Keeper {
    /// Loads the model of `spec` (blocking), and says so in `dir`. An error
    /// if another one is kept there.
    pub fn start(spec: &ServerSpec, dir: &Path) -> Result<Self, String> {
        let told = |e: io::Error| format!("{}: {e}", dir.display());
        let lock = open(&dir.join(LOCK)).map_err(told)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err("another `deskmage models keep` is running".into());
            }
            Err(TryLockError::Error(e)) => return Err(told(e)),
        }
        let note = dir.join(NOTE);
        let _ = std::fs::remove_file(&note);
        let server = ModelServer::start(spec).map_err(|e| e.to_string())?;
        let text = serde_json::to_vec(&Note {
            port: server.port(),
            key: server.key().expose().into(),
            runs: runs(spec),
        });
        let text = text.map_err(|e| e.to_string())?;
        // Whole or not there: a reader may come at any moment.
        let half = dir.join(format!("{NOTE}.new"));
        let _ = std::fs::remove_file(&half);
        open(&half)
            .and_then(|mut f| f.write_all(&text))
            .and_then(|()| std::fs::rename(&half, &note))
            .map_err(told)?;
        Ok(Keeper {
            note,
            server,
            _lock: lock,
        })
    }

    pub fn server(&self) -> &ModelServer {
        &self.server
    }
}

impl Drop for Keeper {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.note);
    }
}

/// Where the model of `spec` is kept loaded, by `dir`'s note: its
/// OpenAI-compatible root, and its key.
pub fn kept(spec: &ServerSpec, dir: &Path) -> Option<(String, Secret)> {
    let lock = File::open(dir.join(LOCK)).ok()?;
    // It would be free if its keeper were gone.
    if !matches!(lock.try_lock_shared(), Err(TryLockError::WouldBlock)) {
        return None;
    }
    let note: Note = serde_json::from_slice(&std::fs::read(dir.join(NOTE)).ok()?).ok()?;
    let url = format!("http://127.0.0.1:{}{}", note.port, spec.api_path);
    (note.runs == runs(spec)).then_some(())?;
    Some((url, Secret::new(note.key)?))
}

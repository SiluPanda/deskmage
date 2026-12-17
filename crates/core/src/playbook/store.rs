//! Playbooks on disk: one JSON file each, readable by the user only.

use std::path::{Path, PathBuf};

use thiserror::Error;

use super::replay::{Replay, ReplayOutcome};
use super::template::Args;
use super::trigger::match_trigger;
use super::{Playbook, StartsIn, Stats, is_slug};
use crate::snapshot::Snapshot;

/// The largest playbook file read.
pub const MAX_FILE: u64 = 1 << 20;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("{0:?} is not a playbook name: lowercase letters, digits and dashes")]
    BadName(String),
    #[error("there is no playbook {0:?}")]
    NotFound(String),
    #[error("{path}: {error}")]
    Io {
        path: PathBuf,
        error: std::io::Error,
    },
    #[error("{path}: {error}")]
    Bad { path: PathBuf, error: String },
}

/// A playbook a request matched, and the arguments it gave.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub playbook: Playbook,
    pub args: Args,
    pub trigger: String,
    /// Parameters the request did not give (secrets are never in a
    /// trigger): the user must be asked for them.
    pub missing: Vec<String>,
}

/// A folder of playbooks.
#[derive(Clone, Debug)]
pub struct PlaybookStore {
    dir: PathBuf,
}

impl PlaybookStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        PlaybookStore { dir: dir.into() }
    }

    /// `$OPENDIVE_PLAYBOOKS`, else `~/Library/Application Support/OpenDive/playbooks`
    /// on macOS and `$XDG_DATA_HOME/opendive/playbooks` elsewhere.
    pub fn default_dir() -> Option<PathBuf> {
        if let Some(d) = std::env::var_os("OPENDIVE_PLAYBOOKS").filter(|d| !d.is_empty()) {
            return Some(PathBuf::from(d));
        }
        let home = PathBuf::from(std::env::var_os("HOME").filter(|h| !h.is_empty())?);
        if cfg!(target_os = "macos") {
            return Some(home.join("Library/Application Support/OpenDive/playbooks"));
        }
        let data = std::env::var_os("XDG_DATA_HOME")
            .filter(|d| !d.is_empty())
            .map_or_else(|| home.join(".local/share"), PathBuf::from);
        Some(data.join("opendive/playbooks"))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The file a playbook is kept in.
    pub fn path(&self, name: &str) -> Result<PathBuf, StoreError> {
        if !is_slug(name) {
            return Err(StoreError::BadName(name.to_string()));
        }
        Ok(self.dir.join(format!("{name}.json")))
    }

    /// Read and check a playbook.
    pub fn load(&self, name: &str) -> Result<Playbook, StoreError> {
        let path = self.path(name)?;
        let p = read(&path).map_err(|e| match e {
            StoreError::Io { error, .. } if error.kind() == std::io::ErrorKind::NotFound => {
                StoreError::NotFound(name.to_string())
            }
            e => e,
        })?;
        if p.name != name {
            return Err(StoreError::Bad {
                path,
                error: format!("it calls itself {:?}", p.name),
            });
        }
        Ok(p)
    }

    /// Every playbook, by name; and the files that could not be read.
    pub fn list(&self) -> (Vec<Playbook>, Vec<StoreError>) {
        let mut ok = Vec::new();
        let mut bad = Vec::new();
        let entries = match std::fs::read_dir(&self.dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (ok, bad),
            Err(error) => {
                bad.push(StoreError::Io {
                    path: self.dir.clone(),
                    error,
                });
                return (ok, bad);
            }
        };
        for e in entries.flatten() {
            let path = e.path();
            let Some(name) = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_suffix(".json"))
            else {
                continue;
            };
            if !is_slug(name) {
                continue;
            }
            match self.load(name) {
                Ok(p) => ok.push(p),
                Err(e) => bad.push(e),
            }
        }
        ok.sort_by(|a, b| a.name.cmp(&b.name));
        (ok, bad)
    }

    /// Write a playbook (checked first), replacing any of that name.
    pub fn save(&self, p: &Playbook) -> Result<PathBuf, StoreError> {
        let path = self.path(&p.name)?;
        p.validate().map_err(|e| StoreError::Bad {
            path: path.clone(),
            error: e.to_string(),
        })?;
        let io = |path: &Path| {
            let path = path.to_path_buf();
            move |error| StoreError::Io { path, error }
        };
        make_dir(&self.dir).map_err(io(&self.dir))?;
        let json = serde_json::to_vec_pretty(p).map_err(|e| StoreError::Bad {
            path: path.clone(),
            error: e.to_string(),
        })?;
        let tmp = self.dir.join(format!(".{}.json.part", p.name));
        write_private(&tmp, &json).map_err(io(&tmp))?;
        std::fs::rename(&tmp, &path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            io(&path)(e)
        })?;
        Ok(path)
    }

    /// Delete a playbook. `false` if there was none.
    pub fn remove(&self, name: &str) -> Result<bool, StoreError> {
        let path = self.path(name)?;
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(StoreError::Io { path, error }),
        }
    }

    /// Change a playbook's numbers.
    pub fn update_stats(&self, name: &str, f: impl FnOnce(&mut Stats)) -> Result<(), StoreError> {
        let mut p = self.load(name)?;
        f(&mut p.stats);
        self.save(&p).map(|_| ())
    }

    /// Count a replay in its playbook's numbers (if that version is still
    /// the one stored).
    pub fn count(&self, rep: &Replay) -> Result<(), StoreError> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let ms = rep.elapsed.as_secs_f64() * 1000.0;
        let mut p = self.load(&rep.playbook)?;
        if p.version != rep.version {
            return Ok(());
        }
        let s = &mut p.stats;
        s.runs += 1;
        s.last_run_unix = Some(now);
        match &rep.outcome {
            ReplayOutcome::Completed => {
                s.completed += 1;
                s.last_replay_ms = Some(ms);
            }
            ReplayOutcome::Drifted(_) => s.drifted += 1,
            _ => {}
        }
        self.save(&p).map(|_| ())
    }

    /// The playbook `request` asks for, if one does: the trigger with the
    /// most words of its own wins, then the one that has completed most.
    /// With `screen`, only playbooks that start where it is (or open their
    /// own app) are considered.
    pub fn find(&self, request: &str, screen: Option<&Snapshot>) -> Option<Found> {
        let (books, _) = self.list();
        let mut best: Option<(usize, u32, Found)> = None;
        for p in books {
            if let (Some(s), Some(want)) = (screen, &p.starts_in)
                && !starts_here(want, s)
            {
                continue;
            }
            for t in &p.triggers {
                let Some(args) = match_trigger(t, request) else {
                    continue;
                };
                let words = t.split_whitespace().filter(|w| !w.starts_with('{')).count();
                let score = (words, p.stats.completed);
                if best.as_ref().is_some_and(|(w, c, _)| (*w, *c) >= score) {
                    continue;
                }
                let missing = p
                    .params
                    .iter()
                    .filter(|q| !args.contains_key(&q.name))
                    .map(|q| q.name.clone())
                    .collect();
                best = Some((
                    words,
                    p.stats.completed,
                    Found {
                        playbook: p.clone(),
                        args,
                        trigger: t.clone(),
                        missing,
                    },
                ));
            }
        }
        best.map(|(_, _, f)| f)
    }
}

fn starts_here(want: &StartsIn, s: &Snapshot) -> bool {
    super::replay::starts_ok(want, s)
}

fn read(path: &Path) -> Result<Playbook, StoreError> {
    use std::io::Read;
    let io = |error| StoreError::Io {
        path: path.to_path_buf(),
        error,
    };
    let f = std::fs::File::open(path).map_err(io)?;
    let mut buf = Vec::new();
    f.take(MAX_FILE + 1).read_to_end(&mut buf).map_err(io)?;
    if buf.len() as u64 > MAX_FILE {
        return Err(StoreError::Bad {
            path: path.to_path_buf(),
            error: format!("larger than {MAX_FILE} bytes"),
        });
    }
    let p: Playbook = serde_json::from_slice(&buf).map_err(|e| StoreError::Bad {
        path: path.to_path_buf(),
        error: e.to_string(),
    })?;
    p.validate().map_err(|e| StoreError::Bad {
        path: path.to_path_buf(),
        error: e.to_string(),
    })?;
    Ok(p)
}

#[cfg(unix)]
fn make_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

#[cfg(not(unix))]
fn make_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
}

/// Write `bytes` to a new file only the user can read.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let mut f = o.open(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

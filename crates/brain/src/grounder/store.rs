//! Where grounding models live on disk, and how they get there: only when
//! someone asks (`opendive models pull`), never during a test or a
//! session. A session finds a model's files already here, checked against
//! their pinned SHA-256, or does not start with it.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use super::catalog::{CatalogFile, CatalogModel};
use crate::planner::http::is_loopback;

/// Where models come from.
pub const DEFAULT_SOURCE: &str = "https://huggingface.co";

/// Disk space a download leaves free.
pub const HEADROOM: u64 = 2 * 1024 * 1024 * 1024;

/// The file, in a model's folder, that remembers which files were checked.
const SEEN: &str = ".verified.json";

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("{0}")]
    Io(String),
    #[error(
        "not enough disk space in {dir}: {need} to download and {headroom} to leave free, \
         but {free} is free"
    )]
    Space {
        dir: String,
        need: String,
        headroom: String,
        free: String,
    },
    #[error("downloading {file}: {error}")]
    Download { file: String, error: String },
    #[error(
        "{file} is not the pinned file (expected {expected_size} bytes with SHA-256 \
         {expected}, got {size} bytes with SHA-256 {got}); it was not kept"
    )]
    Mismatch {
        file: String,
        expected_size: u64,
        expected: String,
        size: u64,
        got: String,
    },
    #[error("{0}")]
    Config(String),
    #[error("{id} is not installed ({why}): `opendive models pull {id}` downloads it")]
    NotInstalled { id: String, why: String },
}

fn io(what: &Path) -> impl Fn(std::io::Error) -> StoreError + '_ {
    move |e| StoreError::Io(format!("{}: {e}", what.display()))
}

/// A file on disk, without reading it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileState {
    Missing,
    WrongSize(u64),
    /// The right size (its content is checked by [`ModelStore::ready`]
    /// and [`ModelStore::verify`]).
    Present,
}

/// How far a download is.
#[derive(Clone, Copy, Debug)]
pub struct Progress<'a> {
    pub file: &'a str,
    pub done: u64,
    pub total: u64,
}

/// What a pull did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PullReport {
    pub downloaded: Vec<String>,
    /// Already here and verified.
    pub kept: Vec<String>,
}

/// A file's size, modification time and hash when it was last checked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Seen {
    size: u64,
    modified_ns: u64,
    sha256: String,
}

pub struct ModelStore {
    dir: PathBuf,
    source: Url,
    headroom: u64,
}

impl ModelStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        ModelStore {
            dir: dir.into(),
            source: Url::parse(DEFAULT_SOURCE).expect("a valid URL"),
            headroom: HEADROOM,
        }
    }

    /// Downloads from `source` instead of Hugging Face: https, or http to
    /// this machine.
    pub fn with_source(dir: impl Into<PathBuf>, source: &str) -> Result<Self, StoreError> {
        let u = Url::parse(source.trim_end_matches('/'))
            .map_err(|e| StoreError::Config(format!("bad model source {source:?}: {e}")))?;
        match u.scheme() {
            "https" => {}
            "http" if u.host_str().is_some_and(is_loopback) => {}
            _ => {
                return Err(StoreError::Config(format!(
                    "the model source must be https (or http to this machine): {source}"
                )));
            }
        }
        Ok(ModelStore {
            dir: dir.into(),
            source: u,
            headroom: HEADROOM,
        })
    }

    /// Disk space a download must leave free (default [`HEADROOM`]).
    pub fn with_headroom(mut self, bytes: u64) -> Self {
        self.headroom = bytes;
        self
    }

    /// `$OPENDIVE_MODELS`, else `~/Library/Application Support/OpenDive/models`
    /// on macOS and `$XDG_DATA_HOME/opendive/models` elsewhere.
    pub fn default_dir() -> Option<PathBuf> {
        if let Some(d) = std::env::var_os("OPENDIVE_MODELS").filter(|d| !d.is_empty()) {
            return Some(PathBuf::from(d));
        }
        let home = PathBuf::from(std::env::var_os("HOME").filter(|h| !h.is_empty())?);
        if cfg!(target_os = "macos") {
            return Some(home.join("Library/Application Support/OpenDive/models"));
        }
        let data = std::env::var_os("XDG_DATA_HOME")
            .filter(|d| !d.is_empty())
            .map_or_else(|| home.join(".local/share"), PathBuf::from);
        Some(data.join("opendive/models"))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn model_dir(&self, m: &CatalogModel) -> PathBuf {
        self.dir.join(m.id)
    }

    pub fn path(&self, m: &CatalogModel, f: &CatalogFile) -> PathBuf {
        self.model_dir(m).join(f.name())
    }

    pub fn state(&self, m: &CatalogModel, f: &CatalogFile) -> FileState {
        match std::fs::metadata(self.path(m, f)) {
            Ok(md) if md.is_file() && md.len() == f.size => FileState::Present,
            Ok(md) if md.is_file() => FileState::WrongSize(md.len()),
            _ => FileState::Missing,
        }
    }

    /// Every file is here, the right size (not read).
    pub fn installed(&self, m: &CatalogModel) -> bool {
        m.files
            .iter()
            .all(|f| self.state(m, f) == FileState::Present)
    }

    /// The model's files, each matching its pinned hash: for starting a
    /// session, which never downloads. A file unchanged (size and
    /// modification time) since its last check is not read again.
    /// Blocking.
    pub fn ready(&self, m: &CatalogModel) -> Result<Vec<PathBuf>, StoreError> {
        let mut seen = self.read_seen(m);
        let mut changed = false;
        let mut paths = Vec::new();
        for f in m.files {
            match self.state(m, f) {
                FileState::Present => {}
                FileState::Missing => {
                    return Err(StoreError::NotInstalled {
                        id: m.id.into(),
                        why: format!("{} is missing", f.name()),
                    });
                }
                FileState::WrongSize(n) => {
                    return Err(StoreError::NotInstalled {
                        id: m.id.into(),
                        why: format!("{} has {n} of {} bytes", f.name(), f.size),
                    });
                }
            }
            changed |= self.check(m, f, &mut seen)?;
            paths.push(self.path(m, f));
        }
        if changed {
            self.write_seen(m, &seen)?;
        }
        Ok(paths)
    }

    /// Whether a present file matches its pinned hash, read only if it
    /// changed since it last did. True if it was read (and `seen`
    /// updated).
    fn check(
        &self,
        m: &CatalogModel,
        f: &CatalogFile,
        seen: &mut BTreeMap<String, Seen>,
    ) -> Result<bool, StoreError> {
        let path = self.path(m, f);
        let now = describe(&path)?;
        let unchanged = seen.get(f.name()).is_some_and(|s| {
            s.size == now.size && s.modified_ns == now.modified_ns && s.sha256 == f.sha256
        });
        if unchanged {
            return Ok(false);
        }
        let sha256 = hash_file(&path)?;
        if sha256 != f.sha256 {
            seen.remove(f.name());
            return Err(mismatch(f, now.size, sha256));
        }
        seen.insert(f.name().into(), Seen { sha256, ..now });
        Ok(true)
    }

    /// Read every file again and compare it with its pinned hash. Blocking.
    pub fn verify(&self, m: &CatalogModel) -> Vec<(&'static str, Result<(), StoreError>)> {
        let mut seen = BTreeMap::new();
        let out = m
            .files
            .iter()
            .map(|f| {
                let r = match self.state(m, f) {
                    FileState::Present => {
                        let path = self.path(m, f);
                        describe(&path).and_then(|now| {
                            let sha256 = hash_file(&path)?;
                            if sha256 != f.sha256 {
                                return Err(mismatch(f, now.size, sha256));
                            }
                            seen.insert(f.name().to_string(), Seen { sha256, ..now });
                            Ok(())
                        })
                    }
                    FileState::Missing => Err(StoreError::NotInstalled {
                        id: m.id.into(),
                        why: format!("{} is missing", f.name()),
                    }),
                    FileState::WrongSize(n) => Err(StoreError::NotInstalled {
                        id: m.id.into(),
                        why: format!("{} has {n} of {} bytes", f.name(), f.size),
                    }),
                };
                (f.name(), r)
            })
            .collect();
        if !seen.is_empty() {
            let _ = self.write_seen(m, &seen);
        }
        out
    }

    /// Free space on the store's disk.
    pub fn free_space(&self) -> Result<u64, StoreError> {
        let mut at = self.dir.as_path();
        while !at.exists() {
            at = at.parent().unwrap_or(Path::new("/"));
        }
        let s = rustix::fs::statvfs(at)
            .map_err(|e| StoreError::Io(format!("{}: {e}", at.display())))?;
        Ok(s.f_bavail.saturating_mul(s.f_frsize))
    }

    /// Download the files that are not here (or not right), each checked
    /// against its pinned size and hash as it streams in. Nothing is kept
    /// that does not match, and nothing is downloaded without the disk
    /// space for it plus the headroom.
    pub async fn pull(
        &self,
        m: &CatalogModel,
        progress: &mut (dyn FnMut(Progress<'_>) + Send),
    ) -> Result<PullReport, StoreError> {
        let folder = self.model_dir(m);
        std::fs::create_dir_all(&folder).map_err(io(&folder))?;
        let mut report = PullReport::default();
        let mut todo = Vec::new();
        let mut seen = self.read_seen(m);
        let mut changed = false;
        for f in m.files {
            let ok = self.state(m, f) == FileState::Present
                && match self.check(m, f, &mut seen) {
                    Ok(read) => {
                        changed |= read;
                        true
                    }
                    Err(_) => false,
                };
            if ok {
                report.kept.push(f.name().into());
            } else {
                todo.push(f);
            }
        }
        if changed {
            self.write_seen(m, &seen)?;
        }
        let need: u64 = todo.iter().map(|f| f.size).sum();
        if need > 0 {
            let free = self.free_space()?;
            if free < need.saturating_add(self.headroom) {
                return Err(StoreError::Space {
                    dir: self.dir.display().to_string(),
                    need: bytes(need),
                    headroom: bytes(self.headroom),
                    free: bytes(free),
                });
            }
        }
        for f in todo {
            self.download(m, f, progress).await?;
            report.downloaded.push(f.name().into());
        }
        Ok(report)
    }

    async fn download(
        &self,
        m: &CatalogModel,
        f: &CatalogFile,
        progress: &mut (dyn FnMut(Progress<'_>) + Send),
    ) -> Result<(), StoreError> {
        let failed = |error: String| StoreError::Download {
            file: f.name().into(),
            error,
        };
        let path = self.path(m, f);
        let part = Part(path.with_file_name(format!("{}.part", f.name())));
        let _ = std::fs::remove_file(&part.0);
        let url = format!(
            "{}/{}/resolve/{}/{}",
            self.source.as_str().trim_end_matches('/'),
            m.repo,
            m.revision,
            f.path
        );
        let mut resp = self
            .client()?
            .get(&url)
            .send()
            .await
            .map_err(|e| failed(e.to_string()))?;
        if !resp.status().is_success() {
            return Err(failed(format!("the server answered {}", resp.status())));
        }
        let mut file = tokio::fs::File::create(&part.0)
            .await
            .map_err(io(&part.0))?;
        let mut hasher = Sha256::new();
        let mut done = 0u64;
        while let Some(chunk) = resp.chunk().await.map_err(|e| failed(e.to_string()))? {
            done += chunk.len() as u64;
            if done > f.size {
                return Err(mismatch(f, done, "(more bytes than the file has)".into()));
            }
            hasher.update(&chunk);
            file.write_all(&chunk).await.map_err(io(&part.0))?;
            progress(Progress {
                file: f.name(),
                done,
                total: f.size,
            });
        }
        file.sync_all().await.map_err(io(&part.0))?;
        drop(file);
        let sha256 = hex(&hasher.finalize());
        if done != f.size || sha256 != f.sha256 {
            return Err(mismatch(f, done, sha256));
        }
        std::fs::rename(&part.0, &path).map_err(io(&path))?;
        part.keep();
        let mut seen = self.read_seen(m);
        seen.insert(
            f.name().into(),
            Seen {
                sha256,
                ..describe(&path)?
            },
        );
        self.write_seen(m, &seen)
    }

    fn client(&self) -> Result<Client, StoreError> {
        let local = self.source.host_str().is_some_and(is_loopback);
        let mut b = Client::builder()
            // Hugging Face sends the file from its CDN.
            .redirect(reqwest::redirect::Policy::limited(10))
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(60))
            .user_agent(concat!("opendive/", env!("CARGO_PKG_VERSION")));
        if local {
            b = b.no_proxy();
        } else {
            b = b.https_only(true);
        }
        b.build()
            .map_err(|e| StoreError::Config(format!("HTTP client: {e}")))
    }

    /// Delete the model's folder. True if there was one.
    pub fn remove(&self, m: &CatalogModel) -> Result<bool, StoreError> {
        let folder = self.model_dir(m);
        match std::fs::remove_dir_all(&folder) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(io(&folder)(e)),
        }
    }

    fn read_seen(&self, m: &CatalogModel) -> BTreeMap<String, Seen> {
        std::fs::read(self.model_dir(m).join(SEEN))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn write_seen(
        &self,
        m: &CatalogModel,
        seen: &BTreeMap<String, Seen>,
    ) -> Result<(), StoreError> {
        let path = self.model_dir(m).join(SEEN);
        let body = serde_json::to_vec_pretty(seen).map_err(|e| StoreError::Io(e.to_string()))?;
        std::fs::write(&path, body).map_err(io(&path))
    }
}

/// A partial download, removed unless kept (also when the download is
/// cancelled: its future dropped).
struct Part(PathBuf);

impl Part {
    fn keep(mut self) {
        self.0 = PathBuf::new();
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.0);
        }
    }
}

fn mismatch(f: &CatalogFile, size: u64, got: String) -> StoreError {
    StoreError::Mismatch {
        file: f.name().into(),
        expected_size: f.size,
        expected: f.sha256.into(),
        size,
        got,
    }
}

/// Size and modification time now (the hash still to be filled in).
fn describe(path: &Path) -> Result<Seen, StoreError> {
    let md = std::fs::metadata(path).map_err(io(path))?;
    let modified_ns = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .and_then(|d| u64::try_from(d.as_nanos()).ok())
        .unwrap_or(0);
    Ok(Seen {
        size: md.len(),
        modified_ns,
        sha256: String::new(),
    })
}

/// SHA-256 of a file, read in 1 MiB pieces. Blocking.
pub fn hash_file(path: &Path) -> Result<String, StoreError> {
    let mut file = std::fs::File::open(path).map_err(io(path))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf).map_err(io(path))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// `734.7 MB`.
pub fn bytes(n: u64) -> String {
    let n = n as f64;
    if n >= 1e9 {
        format!("{:.2} GB", n / 1e9)
    } else if n >= 1e6 {
        format!("{:.1} MB", n / 1e6)
    } else {
        format!("{:.0} KB", (n / 1e3).ceil())
    }
}

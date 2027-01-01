//! Where local models live on disk, with the program that runs them, and
//! how they get there: only when someone asks (`deskmage models pull`),
//! never during a test or a session. A session finds a model's files
//! already here, checked against their pinned SHA-256, or does not start
//! with it.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};

use super::catalog::{CatalogFile, CatalogModel, Release};
use super::runtime::{self, Build};
use super::server::find_program;
use crate::planner::http::is_loopback;

/// Where models come from, unless a mirror is named.
pub const DEFAULT_SOURCE: &str = "https://huggingface.co";

/// Where the files of a [`Release`] come from.
const RELEASES: &str = "https://github.com";

/// Disk space a download leaves free.
pub const HEADROOM: u64 = 2 * 1024 * 1024 * 1024;

/// The file, in a model's folder, that remembers which files were checked.
const SEEN: &str = ".verified.json";

/// The folder for [`runtime`]'s builds, beside the models'.
const RUNTIME: &str = "llama.cpp";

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
    #[error("downloading {file}: {error}{}", next_try(*.kept))]
    Download {
        file: String,
        error: String,
        /// How much of it is kept, for the next try.
        kept: u64,
    },
    #[error("downloading {file}: {host} cannot be reached{}", next_try(*.kept))]
    Unreached {
        file: String,
        host: String,
        /// How much of it is kept, for the next try.
        kept: u64,
    },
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
    #[error("{id} is not installed ({why}): `deskmage models pull {id}` downloads it")]
    NotInstalled { id: String, why: String },
}

fn next_try(n: u64) -> String {
    if n == 0 {
        return String::new();
    }
    format!(
        "; {} of it is kept, and the next try goes on from there",
        bytes(n)
    )
}

fn io(what: &Path) -> impl Fn(std::io::Error) -> StoreError + '_ {
    move |e| StoreError::Io(format!("{}: {e}", what.display()))
}

/// An address to download from: https, or http to this machine.
fn address(source: &str) -> Result<Url, StoreError> {
    let u = Url::parse(source.trim_end_matches('/'))
        .map_err(|e| StoreError::Config(format!("bad model source {source:?}: {e}")))?;
    match u.scheme() {
        "https" => Ok(u),
        "http" if u.host_str().is_some_and(is_loopback) => Ok(u),
        _ => Err(StoreError::Config(format!(
            "the model source must be https (or http to this machine): {source}"
        ))),
    }
}

/// A file on disk, without reading it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileState {
    Missing,
    WrongSize(u64),
    /// The right size (its content is checked by [`ModelStore::ready`]
    /// and [`ModelStore::verify`]).
    Present,
    /// What an earlier deskmage got, as far as its size tells. It works, and
    /// there is a newer one.
    Earlier,
}

impl FileState {
    /// There is something to go on with.
    fn is_here(self) -> bool {
        matches!(self, FileState::Present | FileState::Earlier)
    }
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

impl Seen {
    /// Whether a file that is like this `now` is still the one that was read.
    fn unchanged(&self, now: &Seen) -> bool {
        self.size == now.size && self.modified_ns == now.modified_ns
    }
}

pub struct ModelStore {
    dir: PathBuf,
    source: Url,
    /// Where the files of a [`Release`] come from.
    releases: Url,
    headroom: u64,
}

/// A pinned file on the web.
struct Pinned<'a> {
    name: &'a str,
    url: String,
    size: u64,
    sha256: &'a str,
}

/// Why a download stopped.
enum Stop {
    /// The connection: another may go on from there.
    Broken(String),
    /// There was none: this host gives no answer.
    Unreached(String),
    /// It is not the pinned file, or it cannot be kept.
    Failed(StoreError),
}

impl ModelStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        ModelStore {
            dir: dir.into(),
            source: Url::parse(DEFAULT_SOURCE).expect("a valid URL"),
            releases: Url::parse(RELEASES).expect("a valid URL"),
            headroom: HEADROOM,
        }
    }

    /// Downloads from `source` instead of Hugging Face and GitHub: https,
    /// or http to this machine.
    pub fn with_source(dir: impl Into<PathBuf>, source: &str) -> Result<Self, StoreError> {
        let u = address(source)?;
        Ok(ModelStore {
            dir: dir.into(),
            releases: u.clone(),
            source: u,
            headroom: HEADROOM,
        })
    }

    /// Takes what Hugging Face has from `mirror` instead: https, or http
    /// to this machine. The files are pinned, so it makes no difference to
    /// what they are.
    pub fn with_mirror(mut self, mirror: &str) -> Result<Self, StoreError> {
        self.source = address(mirror)?;
        Ok(self)
    }

    /// The mirror's host, if models do not come from Hugging Face itself.
    pub fn mirror(&self) -> Option<&str> {
        let own = |host: &&str| DEFAULT_SOURCE.strip_prefix("https://") == Some(*host);
        self.source.host_str().filter(|h| !own(h))
    }

    /// The address of `m`'s repository, there.
    pub fn page(&self, m: &CatalogModel) -> String {
        format!("{}/{}", self.source.as_str().trim_end_matches('/'), m.repo)
    }

    /// Disk space a download must leave free (default [`HEADROOM`]).
    pub fn with_headroom(mut self, bytes: u64) -> Self {
        self.headroom = bytes;
        self
    }

    /// `$DESKMAGE_MODELS`, else the `models` data folder (see
    /// [`deskmage_core::dirs`]).
    pub fn default_dir() -> Option<PathBuf> {
        if let Some(d) = std::env::var_os("DESKMAGE_MODELS").filter(|d| !d.is_empty()) {
            return Some(PathBuf::from(d));
        }
        deskmage_core::dirs::data_dir("models")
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
        let size = match std::fs::metadata(self.path(m, f)) {
            Ok(md) if md.is_file() => md.len(),
            _ => return FileState::Missing,
        };
        let was = f.earlier.iter().any(|e| e.size == size);
        match (size == f.size, was) {
            (true, false) => FileState::Present,
            (false, true) => FileState::Earlier,
            (false, false) => FileState::WrongSize(size),
            // What was found when it was last read tells the two apart.
            (true, true) => match self.last_read(m, f) {
                Some(sha256) if f.was(&sha256) => FileState::Earlier,
                _ => FileState::Present,
            },
        }
    }

    /// The hash of a file that has not changed since it was last read.
    fn last_read(&self, m: &CatalogModel, f: &CatalogFile) -> Option<String> {
        let seen = self.read_seen(m).remove(f.name())?;
        let now = describe(&self.path(m, f)).ok()?;
        seen.unchanged(&now).then_some(seen.sha256)
    }

    /// Every file is here, the right size (not read). Some may be what an
    /// earlier deskmage got.
    pub fn installed(&self, m: &CatalogModel) -> bool {
        m.files.iter().all(|f| self.state(m, f).is_here())
    }

    /// The files of a model that is here of which there are newer ones, and
    /// how much these are.
    pub fn newer(&self, m: &CatalogModel) -> Option<u64> {
        let earlier = |f: &&CatalogFile| self.state(m, f) == FileState::Earlier;
        let size: u64 = m.files.iter().filter(earlier).map(|f| f.size).sum();
        (size > 0 && self.installed(m)).then_some(size)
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
                FileState::Present | FileState::Earlier => {}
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
            // In a folder that someone else set up for everyone, it cannot
            // be written: the files are read again the next time.
            let _ = self.write_seen(m, &seen);
        }
        Ok(paths)
    }

    /// Whether a present file matches its pinned hash, or that of an earlier
    /// version, read only if it changed since it last did. True if it was
    /// read (and `seen` updated).
    fn check(
        &self,
        m: &CatalogModel,
        f: &CatalogFile,
        seen: &mut BTreeMap<String, Seen>,
    ) -> Result<bool, StoreError> {
        let path = self.path(m, f);
        let now = describe(&path)?;
        let known = |s: &Seen| s.unchanged(&now) && f.is_or_was(&s.sha256);
        if seen.get(f.name()).is_some_and(known) {
            return Ok(false);
        }
        let sha256 = hash_file(&path)?;
        if !f.is_or_was(&sha256) {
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
                    FileState::Present | FileState::Earlier => {
                        let path = self.path(m, f);
                        describe(&path).and_then(|now| {
                            let sha256 = hash_file(&path)?;
                            if !f.is_or_was(&sha256) {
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
        fs4::available_space(at).map_err(|e| StoreError::Io(format!("{}: {e}", at.display())))
    }

    /// Download the files that are not here (or not right, or not the newest),
    /// each checked against its pinned size and hash as it streams in. Nothing
    /// is kept that does not match, and nothing is downloaded without the disk
    /// space for it plus the headroom. An earlier version of a file stays until
    /// all of the new one is here.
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
                        // Two versions can be of one size.
                        seen.get(f.name()).is_some_and(|s| s.sha256 == f.sha256)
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
        let todo: Vec<Pinned<'_>> = todo
            .into_iter()
            .map(|f| Pinned {
                name: f.name(),
                url: match f.release {
                    Some(r) => self.in_release(r, f.path),
                    None => format!("{}/resolve/{}/{}", self.page(m), m.revision, f.path),
                },
                size: f.size,
                sha256: f.sha256,
            })
            .collect();
        self.space_for(&folder, &todo)?;
        for f in todo {
            let path = folder.join(f.name);
            self.download(&f, &path, progress).await?;
            let mut seen = self.read_seen(m);
            seen.insert(
                f.name.into(),
                Seen {
                    sha256: f.sha256.into(),
                    ..describe(&path)?
                },
            );
            self.write_seen(m, &seen)?;
            report.downloaded.push(f.name.into());
        }
        Ok(report)
    }

    /// The address of the file `name` in `r`.
    fn in_release(&self, r: Release, name: &str) -> String {
        format!(
            "{}/{}/releases/download/{}/{name}",
            self.releases.as_str().trim_end_matches('/'),
            r.repo,
            r.tag
        )
    }

    /// Whether the disk has room for what is still to come of `files`,
    /// which go in `folder`.
    fn space_for(&self, folder: &Path, files: &[Pinned<'_>]) -> Result<(), StoreError> {
        let need: u64 = files
            .iter()
            .map(|f| f.size.saturating_sub(have(&f.part(folder))))
            .sum();
        if need == 0 {
            return Ok(());
        }
        let free = self.free_space()?;
        if free < need.saturating_add(self.headroom) {
            return Err(StoreError::Space {
                dir: self.dir.display().to_string(),
                need: bytes(need),
                headroom: bytes(self.headroom),
                free: bytes(free),
            });
        }
        Ok(())
    }

    /// Download `f` to `path`, checked as it streams in. A connection that
    /// breaks is taken up where it broke, as long as each new one brings
    /// more; what there is by then is kept, and the next download goes on
    /// from there.
    async fn download(
        &self,
        f: &Pinned<'_>,
        path: &Path,
        progress: &mut (dyn FnMut(Progress<'_>) + Send),
    ) -> Result<(), StoreError> {
        let folder = path.parent().unwrap_or(Path::new("."));
        let part = f.part(folder);
        // Parts of what this file was in an earlier version.
        for old in parts(folder, f.name) {
            if old != part {
                let _ = std::fs::remove_file(old);
            }
        }
        let mut hasher = Sha256::new();
        let mut done = 0;
        if have(&part) > 0 {
            let at = part.clone();
            (hasher, done) = tokio::task::spawn_blocking(move || {
                let mut h = Sha256::new();
                read_into(&at, &mut h).map(|n| (h, n))
            })
            .await
            .map_err(|e| StoreError::Io(e.to_string()))??;
        }
        // Not for appending: Windows lets nobody empty such a file, as a
        // server that starts anew asks for.
        let mut file = tokio::fs::File::options()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&part)
            .await
            .map_err(io(&part))?;
        file.seek(std::io::SeekFrom::Start(done))
            .await
            .map_err(io(&part))?;
        let client = self.client(&f.url)?;
        while done < f.size {
            let before = done;
            let r = self
                .stream(
                    &client,
                    f,
                    &part,
                    &mut file,
                    &mut hasher,
                    &mut done,
                    progress,
                )
                .await;
            match r {
                Ok(()) => break,
                Err(Stop::Broken(_)) if done > before => {}
                Err(Stop::Failed(e)) => {
                    let _ = std::fs::remove_file(&part);
                    return Err(e);
                }
                Err(stop) => {
                    file.sync_all().await.map_err(io(&part))?;
                    if done == 0 {
                        let _ = std::fs::remove_file(&part);
                    }
                    let (file, kept) = (f.name.into(), done);
                    return Err(match stop {
                        Stop::Unreached(host) => StoreError::Unreached { file, host, kept },
                        Stop::Broken(error) => StoreError::Download { file, error, kept },
                        Stop::Failed(e) => e,
                    });
                }
            }
        }
        file.sync_all().await.map_err(io(&part))?;
        drop(file);
        let sha256 = hex(&hasher.finalize());
        if done != f.size || sha256 != f.sha256 {
            let _ = std::fs::remove_file(&part);
            return Err(f.mismatch(done, sha256));
        }
        std::fs::rename(&part, path).map_err(io(path))
    }

    /// One connection's worth of `f`, from its byte `done` on.
    #[allow(clippy::too_many_arguments)]
    async fn stream(
        &self,
        client: &Client,
        f: &Pinned<'_>,
        part: &Path,
        file: &mut tokio::fs::File,
        hasher: &mut Sha256,
        done: &mut u64,
        progress: &mut (dyn FnMut(Progress<'_>) + Send),
    ) -> Result<(), Stop> {
        let broken = |e: reqwest::Error| Stop::Broken(e.to_string());
        let disk = |e: std::io::Error| Stop::Failed(io(part)(e));
        let mut ask = client.get(&f.url);
        if *done > 0 {
            ask = ask.header(reqwest::header::RANGE, format!("bytes={done}-"));
        }
        let mut resp = ask.send().await.map_err(|e| {
            let none = e.is_connect() || e.is_timeout();
            match e.url().and_then(Url::host_str).filter(|_| none) {
                Some(host) => Stop::Unreached(host.into()),
                None => broken(e),
            }
        })?;
        match resp.status().as_u16() {
            206 if *done > 0 => {
                let from = resp
                    .headers()
                    .get(reqwest::header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok()?.strip_prefix("bytes ")?.split('-').next())
                    .and_then(|n| n.trim().parse::<u64>().ok());
                if from != Some(*done) {
                    return Err(Stop::Broken(
                        "the server sent another part than it was asked for".into(),
                    ));
                }
            }
            // All of it, whatever was asked for.
            200 => {
                if *done > 0 {
                    file.set_len(0).await.map_err(disk)?;
                    file.rewind().await.map_err(disk)?;
                    *hasher = Sha256::new();
                    *done = 0;
                }
            }
            _ => {
                return Err(Stop::Broken(format!(
                    "the server answered {}",
                    resp.status()
                )));
            }
        }
        while let Some(chunk) = resp.chunk().await.map_err(broken)? {
            *done += chunk.len() as u64;
            if *done > f.size {
                let more = "(more bytes than the file has)".into();
                return Err(Stop::Failed(f.mismatch(*done, more)));
            }
            hasher.update(&chunk);
            file.write_all(&chunk).await.map_err(disk)?;
            progress(Progress {
                file: f.name,
                done: *done,
                total: f.size,
            });
        }
        Ok(())
    }

    fn client(&self, url: &str) -> Result<Client, StoreError> {
        let local = Url::parse(url).is_ok_and(|u| u.host_str().is_some_and(is_loopback));
        let mut b = Client::builder()
            // Hugging Face and GitHub send the file from their CDNs.
            .redirect(reqwest::redirect::Policy::limited(10))
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(60))
            .user_agent(concat!("deskmage/", env!("CARGO_PKG_VERSION")));
        if local {
            b = b.no_proxy();
        } else {
            b = b.https_only(true);
        }
        b.build()
            .map_err(|e| StoreError::Config(format!("HTTP client: {e}")))
    }

    /// The llama-server that came with a model, if one did: `b`'s, or the
    /// newest there is (an earlier deskmage got another).
    pub fn llama_server(&self, b: Option<&Build>) -> Option<PathBuf> {
        let folder = self.dir.join(RUNTIME);
        let program = |version: &str| {
            let p = folder.join(version).join(runtime::PROGRAM_FILE);
            p.is_file().then_some(p)
        };
        if let Some(p) = b.and_then(|b| program(b.version)) {
            return Some(p);
        }
        let mut versions: Vec<String> = std::fs::read_dir(&folder)
            .ok()?
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        // b9999 comes before b10000.
        versions.sort_by_key(|v| (v.len(), v.clone()));
        versions.iter().rev().find_map(|v| program(v))
    }

    /// Whether `b` itself is here.
    pub fn has_runtime(&self, b: &Build) -> bool {
        self.dir
            .join(RUNTIME)
            .join(b.version)
            .join(runtime::PROGRAM_FILE)
            .is_file()
    }

    /// Download and unpack `b`, unless it is here. The program's path.
    pub async fn pull_runtime(
        &self,
        b: &Build,
        progress: &mut (dyn FnMut(Progress<'_>) + Send),
    ) -> Result<PathBuf, StoreError> {
        let folder = self.dir.join(RUNTIME);
        let place = folder.join(b.version);
        let program = place.join(runtime::PROGRAM_FILE);
        if program.is_file() {
            return Ok(program);
        }
        std::fs::create_dir_all(&folder).map_err(io(&folder))?;
        let f = Pinned {
            name: b.archive,
            url: self.in_release(b.release(), b.archive),
            size: b.size,
            sha256: b.sha256,
        };
        let archive = folder.join(b.archive);
        self.space_for(&folder, std::slice::from_ref(&f))?;
        self.download(&f, &archive, progress).await?;
        // Unpacked beside its place, then moved there: never half of it.
        let unpacked = folder.join(format!("{}.unpacking", b.version));
        let (from, to) = (archive.clone(), unpacked.clone());
        let r = tokio::task::spawn_blocking(move || unpack(&from, &to))
            .await
            .map_err(|e| StoreError::Io(e.to_string()))?
            .and_then(|()| {
                let inside = match b.folder {
                    "" => unpacked.clone(),
                    folder => unpacked.join(folder),
                };
                if !inside.join(runtime::PROGRAM_FILE).is_file() {
                    return Err(StoreError::Io(format!(
                        "there is no {} in {}",
                        runtime::PROGRAM_FILE,
                        b.archive
                    )));
                }
                let _ = std::fs::remove_dir_all(&place);
                std::fs::rename(&inside, &place).map_err(io(&place))
            });
        let _ = std::fs::remove_dir_all(&unpacked);
        let _ = std::fs::remove_file(&archive);
        r?;
        // What an earlier deskmage got.
        for old in std::fs::read_dir(&folder).map_err(io(&folder))?.flatten() {
            if old.path() != place {
                let _ = std::fs::remove_dir_all(old.path());
            }
        }
        Ok(program)
    }

    /// Delete the llama-server that came with a model. True if there was
    /// one.
    pub fn remove_runtime(&self) -> Result<bool, StoreError> {
        remove_folder(&self.dir.join(RUNTIME))
    }

    /// Delete the model's folder. True if there was one.
    pub fn remove(&self, m: &CatalogModel) -> Result<bool, StoreError> {
        remove_folder(&self.model_dir(m))
    }

    /// Some of the model is here, but not all: a file, or part of one.
    pub fn partly(&self, m: &CatalogModel) -> bool {
        !self.installed(m)
            && m.files.iter().any(|f| {
                self.state(m, f) != FileState::Missing
                    || !parts(&self.model_dir(m), f.name()).is_empty()
            })
    }

    /// How much of the model is still to come. What there is of an
    /// unfinished download counts as here.
    pub fn left(&self, m: &CatalogModel) -> u64 {
        let folder = self.model_dir(m);
        m.files
            .iter()
            .filter(|f| self.state(m, f) != FileState::Present)
            .map(|f| {
                let part = part(&folder, f.name(), f.sha256);
                f.size.saturating_sub(have(&part))
            })
            .sum()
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

impl Pinned<'_> {
    fn part(&self, folder: &Path) -> PathBuf {
        part(folder, self.name, self.sha256)
    }

    fn mismatch(&self, size: u64, got: String) -> StoreError {
        StoreError::Mismatch {
            file: self.name.into(),
            expected_size: self.size,
            expected: self.sha256.into(),
            size,
            got,
        }
    }
}

/// Where a file is in `folder` until all of it is there. Its hash is in the
/// name, so that part of another file is never taken for part of it.
fn part(folder: &Path, name: &str, sha256: &str) -> PathBuf {
    let hash = sha256.get(..12).unwrap_or(sha256);
    folder.join(format!("{name}.{hash}.part"))
}

/// The unfinished downloads of files called `name` in `folder`.
fn parts(folder: &Path, name: &str) -> Vec<PathBuf> {
    let part = |f: &str| f.starts_with(name) && f.ends_with(".part");
    std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(part))
        .map(|e| e.path())
        .collect()
}

/// How many bytes of a file there are.
fn have(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |m| m.len())
}

/// Unpack `archive` into the new folder `to`. Blocking.
fn unpack(archive: &Path, to: &Path) -> Result<(), StoreError> {
    let _ = std::fs::remove_dir_all(to);
    std::fs::create_dir_all(to).map_err(io(to))?;
    // Windows' own reads zip files too. Another one that is found first,
    // such as Git's, does not.
    let tar = if cfg!(windows) {
        Some(runtime::system_folder().join("tar.exe")).filter(|p| p.is_file())
    } else {
        find_program("tar")
    };
    let tar = tar
        .ok_or_else(|| StoreError::Io(format!("no tar program to unpack {}", archive.display())))?;
    let out = std::process::Command::new(&tar)
        .arg("-xf")
        .arg(archive)
        .arg("-C")
        .arg(to)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(io(&tar))?;
    if out.status.success() {
        return Ok(());
    }
    Err(StoreError::Io(format!(
        "unpacking {}: {}",
        archive.display(),
        String::from_utf8_lossy(&out.stderr).trim()
    )))
}

fn remove_folder(folder: &Path) -> Result<bool, StoreError> {
    match std::fs::remove_dir_all(folder) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io(folder)(e)),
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
    let mut hasher = Sha256::new();
    read_into(path, &mut hasher)?;
    Ok(hex(&hasher.finalize()))
}

/// Hash a file's bytes. How many there are.
fn read_into(path: &Path, hasher: &mut Sha256) -> Result<u64, StoreError> {
    let mut file = std::fs::File::open(path).map_err(io(path))?;
    let mut buf = vec![0u8; 1 << 20];
    let mut total = 0;
    loop {
        let n = file.read(&mut buf).map_err(io(path))?;
        if n == 0 {
            return Ok(total);
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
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

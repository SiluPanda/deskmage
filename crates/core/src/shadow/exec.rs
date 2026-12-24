//! Running tool calls: file operations on a placed path (beneath the
//! workspace handle, or an approved outside path), the undo journal, and
//! each tool's work.

use std::collections::{HashSet, VecDeque};
use std::ffi::OsStr;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::paths::{
    Place, RESERVED, credentials_kind, folded, is_named, is_repository_internals, is_reserved,
    place, slashed,
};
use super::table::{Format, Query, Table};
use super::{
    Access, MAX_FILES, MAX_MATCHES, MAX_RETURNED_ROWS, MAX_SCAN_BYTES, MAX_UNDO, PathFact,
    ShadowTools, ShellFacts, ToolCall, ToolError, ToolFacts, glob_match, redact_value,
};

/// Unique temporary names for atomic replaces.
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug)]
pub(crate) struct Meta {
    pub is_dir: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WriteHow {
    CreateNew,
    Replace,
    Append,
}

/// An entry found while listing or walking.
#[derive(Clone, Debug)]
struct Item {
    /// Relative to the folder listed, `/`-separated.
    rel: String,
    is_dir: bool,
    len: u64,
}

/// A change one call made, and how to put it back.
#[derive(Clone, Debug)]
enum UndoStep {
    /// A file the call made: moved to the trash on undo.
    Created(PathBuf),
    /// A folder the call made: removed on undo, if empty.
    CreatedDir(PathBuf),
    /// A file the call changed: its copy is put back.
    Changed { path: PathBuf, copy: PathBuf },
    /// Moved from `from` to `to`: moved back.
    Moved { from: PathBuf, to: PathBuf },
}

impl UndoStep {
    /// The workspace paths undoing it changes.
    fn paths(&self) -> Vec<&Path> {
        match self {
            UndoStep::Created(p) | UndoStep::CreatedDir(p) => vec![p],
            UndoStep::Changed { path, .. } => vec![path],
            UndoStep::Moved { from, to } => vec![from, to],
        }
    }
}

/// Undo records, newest last.
#[derive(Debug, Default)]
pub(crate) struct Journal {
    next: u64,
    entries: VecDeque<(u64, String, Vec<UndoStep>)>,
}

/// The changes of the call being run.
struct CallLog {
    id: u64,
    steps: Vec<UndoStep>,
    /// Cancelled when the call's batch is stopped.
    stop: CancellationToken,
}

/// A source that fails once its call is stopped, so a long copy ends at
/// its next chunk (and the partial file is removed as on any failed write).
struct Stoppable {
    inner: Box<dyn Read>,
    stop: CancellationToken,
}

impl Read for Stoppable {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.stop.is_cancelled() {
            return Err(std::io::Error::other("stopped"));
        }
        self.inner.read(buf)
    }
}

fn io_err(shown: &str, e: std::io::Error) -> ToolError {
    let message = if e.kind() == std::io::ErrorKind::PermissionDenied
        && e.to_string().contains("outside of the filesystem")
    {
        "it leads out of the workspace (through a link); name the real path instead".to_string()
    } else {
        e.to_string()
    };
    ToolError::Io {
        path: shown.to_string(),
        message,
    }
}

/// Is this a text file's start (no NUL bytes)?
/// A file that tools working on a whole folder leave alone: credentials
/// and a repository's internals are reached only by naming them, which the
/// firewall makes Red.
fn protected(rel: &Path) -> bool {
    credentials_kind(rel).is_some() || is_repository_internals(rel)
}

/// The path's last part is `.git` (as the file system may spell it).
fn name_is_git(rel: &str) -> bool {
    rel.rsplit('/').next().is_some_and(|n| folded(n) == ".git")
}

fn is_text(head: &[u8]) -> bool {
    !head[..head.len().min(8192)].contains(&0)
}

/// A `rename_batch` template.
pub(crate) struct Template(Vec<Piece>);

enum Piece {
    Lit(String),
    Name,
    Stem,
    Ext,
    Seq(usize),
}

impl Template {
    pub(crate) fn parse(t: &str) -> Result<Template, String> {
        if t.is_empty() {
            return Err("the rename template is empty".into());
        }
        let mut out = Vec::new();
        let mut rest = t;
        while let Some(open) = rest.find('{') {
            if open > 0 {
                out.push(Piece::Lit(rest[..open].to_string()));
            }
            let close = rest[open..]
                .find('}')
                .ok_or_else(|| format!("unclosed `{{` in {t:?}"))?
                + open;
            let token = &rest[open + 1..close];
            out.push(match token {
                "name" => Piece::Name,
                "stem" => Piece::Stem,
                "ext" => Piece::Ext,
                "n" => Piece::Seq(0),
                t if t.starts_with("n:0") && t.len() == 4 => {
                    let w = t[3..]
                        .parse::<usize>()
                        .ok()
                        .filter(|w| (1..=9).contains(w))
                        .ok_or_else(|| format!("{{{t}}}: the width is a digit 1 to 9"))?;
                    Piece::Seq(w)
                }
                t => {
                    return Err(format!(
                        "{{{t}}} is not a template field (use {{name}}, {{stem}}, {{ext}}, {{n}} or {{n:03}})"
                    ));
                }
            });
            rest = &rest[close + 1..];
        }
        if !rest.is_empty() {
            out.push(Piece::Lit(rest.to_string()));
        }
        if out
            .iter()
            .any(|p| matches!(p, Piece::Lit(l) if l.contains('}') || l.contains('/')))
        {
            return Err(format!(
                "{t:?}: a new name stays in its folder (no `/`), and `}}` needs a `{{`"
            ));
        }
        Ok(Template(out))
    }

    fn apply(&self, name: &str, n: usize) -> String {
        let p = Path::new(name);
        let stem = p.file_stem().map_or(name.into(), |s| s.to_string_lossy());
        let ext = p
            .extension()
            .map(|e| e.to_string_lossy())
            .unwrap_or_default();
        self.0
            .iter()
            .map(|piece| match piece {
                Piece::Lit(l) => l.clone(),
                Piece::Name => name.to_string(),
                Piece::Stem => stem.to_string(),
                Piece::Ext => ext.to_string(),
                Piece::Seq(0) => n.to_string(),
                Piece::Seq(w) => format!("{n:0w$}", w = *w),
            })
            .collect()
    }
}

impl ShadowTools {
    fn place(&self, given: &str) -> Result<Place, ToolError> {
        place(&self.root, self.home.as_deref(), given)
    }

    // ------------------------------------------------------------ file ops

    fn ws(p: &Path) -> &Path {
        if p.as_os_str().is_empty() {
            Path::new(".")
        } else {
            p
        }
    }

    pub(crate) fn meta(&self, at: &Place) -> Result<Option<Meta>, ToolError> {
        let r = match at {
            Place::Workspace(p) => self
                .dir
                .metadata(Self::ws(p))
                .map(|m| Meta { is_dir: m.is_dir() }),
            Place::Outside(p) => std::fs::metadata(p).map(|m| Meta { is_dir: m.is_dir() }),
        };
        match r {
            Ok(m) => Ok(Some(m)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(io_err(&at.shown(), e)),
        }
    }

    /// Up to `limit` bytes, and the file's whole length.
    pub(crate) fn read(&self, at: &Place, limit: u64) -> Result<(Vec<u8>, u64), ToolError> {
        let err = |e| io_err(&at.shown(), e);
        let mut buf = Vec::new();
        let len = match at {
            Place::Workspace(p) => {
                let f = self.dir.open(Self::ws(p)).map_err(err)?;
                let len = f.metadata().map_err(err)?.len();
                f.take(limit).read_to_end(&mut buf).map_err(err)?;
                len
            }
            Place::Outside(p) => {
                let f = std::fs::File::open(p).map_err(err)?;
                let len = f.metadata().map_err(err)?.len();
                f.take(limit).read_to_end(&mut buf).map_err(err)?;
                len
            }
        };
        Ok((buf, len))
    }

    fn read_text(&self, at: &Place) -> Result<String, ToolError> {
        let (bytes, len) = self.read(at, MAX_SCAN_BYTES + 1)?;
        if len > MAX_SCAN_BYTES {
            return Err(ToolError::Invalid(format!(
                "{} is {len} bytes; the data tools read files up to {MAX_SCAN_BYTES}",
                at.shown()
            )));
        }
        if !is_text(&bytes) {
            return Err(ToolError::Invalid(format!(
                "{} is not a text file",
                at.shown()
            )));
        }
        String::from_utf8(bytes)
            .map_err(|_| ToolError::Invalid(format!("{} is not UTF-8 text", at.shown())))
    }

    /// Make `at`'s missing parent folders, recording them.
    fn parents(&self, at: &Place, log: &mut CallLog) -> Result<(), ToolError> {
        let parent = match at {
            Place::Workspace(p) => p.parent().map(|q| Place::Workspace(q.to_path_buf())),
            Place::Outside(p) => p.parent().map(|q| Place::Outside(q.to_path_buf())),
        };
        let Some(parent) = parent else {
            return Ok(());
        };
        if self.meta(&parent)?.is_some() {
            return Ok(());
        }
        self.parents(&parent, log)?;
        match &parent {
            Place::Workspace(p) => {
                self.dir
                    .create_dir(p)
                    .map_err(|e| io_err(&parent.shown(), e))?;
                log.steps.push(UndoStep::CreatedDir(p.clone()));
            }
            Place::Outside(p) => {
                std::fs::create_dir(p).map_err(|e| io_err(&parent.shown(), e))?;
            }
        }
        Ok(())
    }

    fn write(&self, at: &Place, data: &[u8], how: WriteHow) -> Result<(), ToolError> {
        self.write_from(at, &mut &data[..], how).map(|_| ())
    }

    /// Open the file `at` for reading.
    fn open_read(&self, at: &Place) -> Result<Box<dyn Read>, ToolError> {
        let err = |e| io_err(&at.shown(), e);
        Ok(match at {
            Place::Workspace(p) => Box::new(self.dir.open(Self::ws(p)).map_err(err)?),
            Place::Outside(p) => Box::new(std::fs::File::open(p).map_err(err)?),
        })
    }

    /// Write what `src` gives to `at`, streaming (a file of any size), and
    /// the bytes written. A replace is atomic: a temporary file beside it,
    /// then a rename over it. The temporary file takes the replaced file's
    /// permissions before any byte is written, so a private file stays
    /// private and a script stays runnable (the Unix mode; on Windows, the
    /// read-only flag). A new file is removed again if writing fails.
    fn write_from(&self, at: &Place, src: &mut dyn Read, how: WriteHow) -> Result<u64, ToolError> {
        let err = |e| io_err(&at.shown(), e);
        match (at, how) {
            (Place::Workspace(p), WriteHow::Replace) => {
                let tmp = Self::temp_name(p);
                let keep = self.dir.metadata(p).ok().map(|m| m.permissions());
                let mut o = cap_std::fs::OpenOptions::new();
                o.write(true).create_new(true);
                let mut f = self.dir.open_with(&tmp, &o).map_err(err)?;
                let written = keep
                    .map_or(Ok(()), |perm| f.set_permissions(perm))
                    .and_then(|()| std::io::copy(src, &mut f))
                    .and_then(|n| f.sync_all().map(|()| n));
                drop(f);
                written
                    .and_then(|n| self.dir.rename(&tmp, &self.dir, p).map(|()| n))
                    .map_err(|e| {
                        let _ = self.dir.remove_file(&tmp);
                        err(e)
                    })
            }
            (Place::Workspace(p), how) => {
                let mut o = cap_std::fs::OpenOptions::new();
                if how == WriteHow::Append {
                    o.append(true).create(true);
                } else {
                    o.write(true).create_new(true);
                }
                let mut f = self.dir.open_with(p, &o).map_err(err)?;
                std::io::copy(src, &mut f).map_err(|e| {
                    drop(f);
                    if how == WriteHow::CreateNew {
                        let _ = self.dir.remove_file(p);
                    }
                    err(e)
                })
            }
            (Place::Outside(p), WriteHow::Replace) => {
                let tmp = Self::temp_name(p);
                let keep = std::fs::metadata(p).ok().map(|m| m.permissions());
                std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&tmp)
                    .and_then(|mut f| {
                        keep.map_or(Ok(()), |perm| f.set_permissions(perm))?;
                        std::io::copy(src, &mut f).and_then(|n| f.sync_all().map(|()| n))
                    })
                    .and_then(|n| std::fs::rename(&tmp, p).map(|()| n))
                    .map_err(|e| {
                        let _ = std::fs::remove_file(&tmp);
                        err(e)
                    })
            }
            (Place::Outside(p), how) => {
                let mut o = std::fs::OpenOptions::new();
                if how == WriteHow::Append {
                    o.append(true).create(true);
                } else {
                    o.write(true).create_new(true);
                }
                let mut f = o.open(p).map_err(err)?;
                std::io::copy(src, &mut f).map_err(|e| {
                    drop(f);
                    if how == WriteHow::CreateNew {
                        let _ = std::fs::remove_file(p);
                    }
                    err(e)
                })
            }
        }
    }

    fn temp_name(p: &Path) -> PathBuf {
        let n = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default();
        p.with_file_name(format!(".{name}.deskmage-{}-{n}.tmp", std::process::id()))
    }

    fn rename(&self, from: &Place, to: &Place) -> Result<(), ToolError> {
        let err = |e| io_err(&from.shown(), e);
        match (from, to) {
            (Place::Workspace(a), Place::Workspace(b)) => {
                self.dir.rename(a, &self.dir, b).map_err(err)
            }
            (Place::Outside(a), Place::Outside(b)) => std::fs::rename(a, b).map_err(err),
            // Across the boundary: files only, copied then removed.
            _ => {
                if self.meta(from)?.is_some_and(|m| m.is_dir) {
                    return Err(ToolError::Invalid(format!(
                        "{} is a folder; folders move in or out of the workspace only by hand",
                        from.shown()
                    )));
                }
                let mut src = self.open_read(from)?;
                self.write_from(to, &mut src, WriteHow::CreateNew)?;
                drop(src);
                self.remove_file(from)
            }
        }
    }

    fn remove_file(&self, at: &Place) -> Result<(), ToolError> {
        match at {
            Place::Workspace(p) => self.dir.remove_file(p),
            Place::Outside(p) => std::fs::remove_file(p),
        }
        .map_err(|e| io_err(&at.shown(), e))
    }

    /// The entries of the folder `at` (links are skipped: never followed),
    /// walking below it when `recursive`, and the reserved folder never.
    fn walk(&self, at: &Place, recursive: bool) -> Result<(Vec<Item>, bool), ToolError> {
        let mut out = Vec::new();
        let mut queue: VecDeque<String> = VecDeque::from([String::new()]);
        let mut truncated = false;
        while let Some(sub) = queue.pop_front() {
            let entries: Vec<(String, bool, bool, u64)> = match at {
                Place::Workspace(base) => {
                    let p = base.join(&sub);
                    let rd = self
                        .dir
                        .read_dir(Self::ws(&p))
                        .map_err(|e| io_err(&at.shown(), e))?;
                    let mut v = Vec::new();
                    for e in rd {
                        let e = e.map_err(|e| io_err(&at.shown(), e))?;
                        let ft = e.file_type().map_err(|e| io_err(&at.shown(), e))?;
                        let len = if ft.is_file() {
                            e.metadata().map(|m| m.len()).unwrap_or(0)
                        } else {
                            0
                        };
                        let name = e.file_name().to_string_lossy().into_owned();
                        v.push((name, ft.is_dir(), ft.is_symlink(), len));
                    }
                    v
                }
                Place::Outside(base) => {
                    let p = base.join(&sub);
                    let rd = std::fs::read_dir(&p).map_err(|e| io_err(&at.shown(), e))?;
                    let mut v = Vec::new();
                    for e in rd {
                        let e = e.map_err(|e| io_err(&at.shown(), e))?;
                        let ft = e.file_type().map_err(|e| io_err(&at.shown(), e))?;
                        let len = if ft.is_file() {
                            e.metadata().map(|m| m.len()).unwrap_or(0)
                        } else {
                            0
                        };
                        let name = e.file_name().to_string_lossy().into_owned();
                        v.push((name, ft.is_dir(), ft.is_symlink(), len));
                    }
                    v
                }
            };
            let mut entries = entries;
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            for (name, is_dir, is_link, len) in entries {
                let at_ws_root =
                    matches!(at, Place::Workspace(b) if b.as_os_str().is_empty()) && sub.is_empty();
                if is_link || (at_ws_root && is_named(OsStr::new(&name), RESERVED)) {
                    continue;
                }
                let rel = if sub.is_empty() {
                    name
                } else {
                    format!("{sub}/{name}")
                };
                if out.len() >= MAX_FILES {
                    truncated = true;
                    break;
                }
                // A repository's internals are listed, never walked.
                if is_dir && recursive && name_is_git(&rel) {
                    out.push(Item { rel, is_dir, len });
                    continue;
                }
                if is_dir && recursive {
                    queue.push_back(rel.clone());
                }
                out.push(Item { rel, is_dir, len });
            }
            if truncated {
                break;
            }
        }
        Ok((out, truncated))
    }

    /// A placed path below `base`.
    fn below(base: &Place, rel: &str) -> Place {
        match base {
            Place::Workspace(p) => Place::Workspace(p.join(rel)),
            Place::Outside(p) => Place::Outside(p.join(rel)),
        }
    }

    // ------------------------------------------------------------ undo

    fn begin(&self, stop: CancellationToken) -> CallLog {
        let mut j = self.journal.lock().unwrap_or_else(|e| e.into_inner());
        j.next += 1;
        CallLog {
            id: j.next,
            steps: Vec::new(),
            stop,
        }
    }

    /// `at`, read through `log`'s stop.
    fn open_stoppable(&self, at: &Place, log: &CallLog) -> Result<Stoppable, ToolError> {
        Ok(Stoppable {
            inner: self.open_read(at)?,
            stop: log.stop.clone(),
        })
    }

    fn commit(&self, log: CallLog, what: String) {
        if log.steps.is_empty() {
            return;
        }
        let mut j = self.journal.lock().unwrap_or_else(|e| e.into_inner());
        j.entries.push_back((log.id, what, log.steps));
        while j.entries.len() > MAX_UNDO {
            // Its copies can no longer be put back: they go.
            if let Some((old, _, _)) = j.entries.pop_front() {
                let _ = self.dir.remove_dir_all(Self::undo_dir(old));
            }
        }
    }

    /// Where a call's undo copies are kept.
    fn undo_dir(id: u64) -> PathBuf {
        PathBuf::from(RESERVED).join("undo").join(id.to_string())
    }

    /// Where an outside file is kept in the trash: its whole path below
    /// `.deskmage/trash/<id>/outside`, so two never collide.
    fn outside_trash(abs: &Path, id: u64) -> PathBuf {
        let mut t = PathBuf::from(RESERVED)
            .join("trash")
            .join(id.to_string())
            .join("outside");
        for c in abs.components() {
            if let Component::Normal(n) = c {
                t.push(n);
            }
        }
        t
    }

    /// Keep the existing file `at` before it is replaced: in the workspace,
    /// a copy for undo; outside it, a copy in the trash (undo never writes
    /// outside the workspace), whose place is returned.
    fn preserve(&self, at: &Place, log: &mut CallLog) -> Result<Option<String>, ToolError> {
        match at {
            Place::Workspace(p) => self.keep_copy(p, log).map(|()| None),
            Place::Outside(p) => {
                let t = Self::outside_trash(p, log.id);
                if !self.dir.exists(&t) {
                    if let Some(parent) = t.parent() {
                        self.dir
                            .create_dir_all(parent)
                            .map_err(|e| io_err(RESERVED, e))?;
                    }
                    let mut src = self.open_stoppable(at, log)?;
                    self.write_from(&Place::Workspace(t.clone()), &mut src, WriteHow::CreateNew)?;
                }
                Ok(Some(slashed(&t)))
            }
        }
    }

    /// Keep a copy of the workspace file `p` before it changes.
    fn keep_copy(&self, p: &Path, log: &mut CallLog) -> Result<(), ToolError> {
        let copy = Self::undo_dir(log.id).join(p);
        if let Some(parent) = copy.parent() {
            self.dir
                .create_dir_all(parent)
                .map_err(|e| io_err(RESERVED, e))?;
        }
        if self.dir.exists(&copy) {
            // The first copy in a call is the one to restore.
            return Ok(());
        }
        self.dir
            .copy(p, &self.dir, &copy)
            .map_err(|e| io_err(&slashed(p), e))?;
        log.steps.push(UndoStep::Changed {
            path: p.to_path_buf(),
            copy,
        });
        Ok(())
    }

    /// Move the workspace path `p` into the trash; where it went.
    fn to_trash(&self, p: &Path, id: u64) -> Result<PathBuf, ToolError> {
        let dest = PathBuf::from(RESERVED)
            .join("trash")
            .join(id.to_string())
            .join(p);
        if let Some(parent) = dest.parent() {
            self.dir
                .create_dir_all(parent)
                .map_err(|e| io_err(RESERVED, e))?;
        }
        self.dir
            .rename(p, &self.dir, &dest)
            .map_err(|e| io_err(&slashed(p), e))?;
        Ok(dest)
    }

    /// Move the outside file `abs` into the trash; where it went.
    fn trash_outside(&self, abs: &Path, id: u64) -> Result<String, ToolError> {
        let t = Self::outside_trash(abs, id);
        if let Some(parent) = t.parent() {
            self.dir
                .create_dir_all(parent)
                .map_err(|e| io_err(RESERVED, e))?;
        }
        self.rename(
            &Place::Outside(abs.to_path_buf()),
            &Place::Workspace(t.clone()),
        )?;
        Ok(slashed(&t))
    }

    fn undo(&self) -> Result<Value, ToolError> {
        let entry = self
            .journal
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .pop_back();
        let Some((id, what, steps)) = entry else {
            return Err(ToolError::NothingToUndo);
        };
        let mut restored = 0;
        let mut skipped = Vec::new();
        for step in steps.iter().rev() {
            let ok = match step {
                UndoStep::Created(p) => self.dir.exists(p) && self.to_trash(p, id).is_ok(),
                UndoStep::CreatedDir(p) => self.dir.remove_dir(p).is_ok(),
                // The kept copy goes back in place, atomically.
                UndoStep::Changed { path, copy } => {
                    self.dir.exists(copy) && self.dir.rename(copy, &self.dir, path).is_ok()
                }
                UndoStep::Moved { from, to } => {
                    !self.dir.exists(from)
                        && self.dir.exists(to)
                        && self.dir.rename(to, &self.dir, from).is_ok()
                }
            };
            if ok {
                restored += 1;
            } else {
                skipped.push(match step {
                    UndoStep::Created(p) | UndoStep::CreatedDir(p) => slashed(p),
                    UndoStep::Changed { path, .. } => slashed(path),
                    UndoStep::Moved { from, .. } => slashed(from),
                });
            }
        }
        if skipped.is_empty() {
            let _ = self.dir.remove_dir_all(Self::undo_dir(id));
            Ok(json!({ "undone": what, "restored": restored, "skipped": skipped }))
        } else {
            // What could not be put back is still there to recover by hand.
            Ok(json!({
                "undone": what, "restored": restored, "skipped": skipped,
                "copies_in": slashed(&Self::undo_dir(id)),
            }))
        }
    }

    /// What a batch rename in the folder `at` does: (old, new) names, and
    /// how many protected files the glob matched and were left alone. A
    /// new name is one name in the same folder, never the reserved one.
    fn rename_plan(
        &self,
        at: &Place,
        glob: &str,
        to: &str,
    ) -> Result<(Vec<(String, String)>, usize), ToolError> {
        let template = Template::parse(to).map_err(ToolError::Invalid)?;
        let (items, _) = self.walk(at, false)?;
        let named = protected(Path::new(&at.shown()));
        let matching: Vec<&Item> = items
            .iter()
            .filter(|i| !i.is_dir && glob_match(glob, &i.rel))
            .collect();
        let picked: Vec<&Item> = matching
            .iter()
            .copied()
            .filter(|i| named || !protected(Path::new(&i.rel)))
            .collect();
        let protected_skipped = matching.len() - picked.len();
        let mut plan = Vec::new();
        let mut targets = HashSet::new();
        for (k, item) in picked.iter().enumerate() {
            let new = template.apply(&item.rel, k + 1);
            // One plain name (on Windows a `\` would lead elsewhere too).
            let one_name = matches!(
                Path::new(&new).components().collect::<Vec<_>>()[..],
                [Component::Normal(n)] if n == OsStr::new(&new)
            );
            if !one_name || new.contains('\0') {
                return Err(ToolError::Invalid(format!(
                    "{:?} would get the name {new:?}",
                    item.rel
                )));
            }
            if new == item.rel {
                continue;
            }
            if let Place::Workspace(dest) = Self::below(at, &new)
                && is_reserved(&dest)
            {
                return Err(ToolError::Path(format!(
                    "{:?} would be renamed into {RESERVED}/, which deskmage keeps for itself",
                    item.rel
                )));
            }
            if !targets.insert(new.clone()) {
                return Err(ToolError::Invalid(format!(
                    "two files would both be named {new:?}"
                )));
            }
            plan.push((item.rel.clone(), new));
        }
        let sources: HashSet<&String> = plan.iter().map(|(a, _)| a).collect();
        for (_, new) in &plan {
            let dest = Self::below(at, new);
            if self.meta(&dest)?.is_some() && !sources.contains(new) {
                return Err(ToolError::Exists(dest.shown()));
            }
        }
        Ok((plan, protected_skipped))
    }

    /// The facts of a place a call writes besides the paths it names.
    fn written(&self, at: &Place) -> Result<PathFact, ToolError> {
        let real = match at {
            Place::Workspace(p) => self.root.join(p),
            Place::Outside(p) => p.clone(),
        };
        Ok(PathFact {
            access: Access::Write,
            shown: at.shown(),
            inside: matches!(at, Place::Workspace(_)),
            exists: self.meta(at)?.is_some(),
            credentials: credentials_kind(&real),
            repository_internals: is_repository_internals(&real),
        })
    }

    /// What a call changes besides the paths it names, where that is
    /// protected (credentials, a repository's internals) and so for the
    /// firewall to judge: a batch rename's new names, and what an undo
    /// puts back.
    fn implied_writes(&self, call: &ToolCall) -> Result<Vec<PathFact>, ToolError> {
        let places: Vec<Place> = match call {
            ToolCall::RenameBatch { path, glob, to } => {
                let at = self.place(path)?;
                let (plan, _) = self.rename_plan(&at, glob, to)?;
                plan.iter().map(|(_, new)| Self::below(&at, new)).collect()
            }
            ToolCall::Undo {} => {
                let j = self.journal.lock().unwrap_or_else(|e| e.into_inner());
                let mut seen = HashSet::new();
                j.entries
                    .back()
                    .map(|(_, _, steps)| steps.iter().flat_map(UndoStep::paths).collect::<Vec<_>>())
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|p| seen.insert(p.to_path_buf()))
                    .map(|p| Place::Workspace(p.to_path_buf()))
                    .collect()
            }
            _ => Vec::new(),
        };
        let mut out = Vec::new();
        for at in &places {
            let f = self.written(at)?;
            if f.credentials.is_some() || f.repository_internals {
                out.push(f);
            }
        }
        Ok(out)
    }

    // ------------------------------------------------------------ inspect

    /// What `call` would touch, read from the file system now (blocking:
    /// off an async runtime, or through [`ShadowTools::inspect`]).
    pub fn inspect_now(&self, call: &ToolCall) -> Result<ToolFacts, ToolError> {
        call.validate().map_err(ToolError::Invalid)?;
        let mut paths = Vec::new();
        for (given, access) in call.accesses() {
            let at = self.place(given)?;
            let real = match &at {
                Place::Workspace(p) => self.root.join(p),
                Place::Outside(p) => p.clone(),
            };
            let exists = self.meta(&at)?.is_some();
            paths.push(PathFact {
                access,
                shown: at.shown(),
                inside: matches!(at, Place::Workspace(_)),
                exists,
                credentials: credentials_kind(&real),
                repository_internals: access != Access::Read && is_repository_internals(&real),
            });
        }
        // What can never run: a missing source, a write over a file
        // without `overwrite`.
        let overwrite = match call {
            ToolCall::WriteFile { overwrite, .. }
            | ToolCall::Copy { overwrite, .. }
            | ToolCall::Move { overwrite, .. }
            | ToolCall::Convert { overwrite, .. } => *overwrite,
            _ => false,
        };
        for f in &paths {
            let creates = matches!(
                call,
                ToolCall::WriteFile { .. }
                    | ToolCall::AppendFile { .. }
                    | ToolCall::MakeDir { .. }
                    | ToolCall::CsvQuery { .. }
            ) || (f.access == Access::Write
                && matches!(
                    call,
                    ToolCall::Copy { .. } | ToolCall::Move { .. } | ToolCall::Convert { .. }
                )
                && Some(f) == paths.last());
            if !f.exists && !creates {
                return Err(ToolError::Missing(f.shown.clone()));
            }
            let is_destination = f.access == Access::Write
                && Some(f) == paths.last()
                && matches!(
                    call,
                    ToolCall::WriteFile { .. }
                        | ToolCall::Copy { .. }
                        | ToolCall::Move { .. }
                        | ToolCall::Convert { .. }
                );
            if is_destination && f.exists && !overwrite {
                return Err(ToolError::Exists(f.shown.clone()));
            }
        }
        if let ToolCall::CsvQuery {
            output: Some(o), ..
        } = call
            && let Some(f) = paths.last().filter(|f| f.exists)
        {
            return Err(ToolError::Exists(format!(
                "{} (the query's output {o:?})",
                f.shown
            )));
        }
        paths.extend(self.implied_writes(call)?);
        let shell = match call {
            ToolCall::Shell {
                command, network, ..
            } => Some(ShellFacts {
                command: command.clone(),
                network: *network,
                sandboxed: self.sandbox.is_sandboxed(),
            }),
            _ => None,
        };
        Ok(ToolFacts {
            tool: call.name(),
            paths,
            shell,
        })
    }

    // ------------------------------------------------------------ execute

    pub(crate) fn execute(
        &self,
        call: &ToolCall,
        stop: CancellationToken,
    ) -> Result<Value, ToolError> {
        let mut log = self.begin(stop);
        let what = call.name().to_string();
        let out = self.execute_logged(call, &mut log);
        // Whatever was changed, even by a call that failed halfway, can be
        // undone.
        self.commit(log, what);
        let mut v = out?;
        let redacted = redact_value(&mut v);
        if !redacted.is_empty() {
            v["redacted"] = json!(redacted);
        }
        Ok(v)
    }

    fn execute_logged(&self, call: &ToolCall, log: &mut CallLog) -> Result<Value, ToolError> {
        match call {
            ToolCall::ReadFile { path, max_bytes } => {
                let at = self.place(path)?;
                if self.meta(&at)?.is_some_and(|m| m.is_dir) {
                    return Err(ToolError::Invalid(format!(
                        "{} is a folder: use list_dir",
                        at.shown()
                    )));
                }
                let limit = u64::from(max_bytes.unwrap_or(super::DEFAULT_READ_BYTES));
                let (bytes, len) = self.read(&at, limit)?;
                if !is_text(&bytes) {
                    return Err(ToolError::Invalid(format!(
                        "{} is a binary file ({len} bytes)",
                        at.shown()
                    )));
                }
                let mut text = String::from_utf8_lossy(&bytes).into_owned();
                // A cut may land inside a character: drop its remains.
                if len > limit {
                    while text.ends_with('\u{fffd}') {
                        text.pop();
                    }
                }
                Ok(json!({ "text": text, "bytes": len, "truncated": len > limit }))
            }
            ToolCall::ListDir {
                path,
                glob,
                recursive,
            } => {
                let at = self.place(path)?;
                let (items, truncated) = self.walk(&at, *recursive)?;
                let entries: Vec<Value> = items
                    .iter()
                    .filter(|i| glob.as_deref().is_none_or(|g| glob_match(g, &i.rel)))
                    .map(|i| {
                        if i.is_dir {
                            json!({ "path": i.rel, "kind": "folder" })
                        } else {
                            json!({ "path": i.rel, "kind": "file", "bytes": i.len })
                        }
                    })
                    .collect();
                Ok(json!({ "entries": entries, "truncated": truncated }))
            }
            ToolCall::Search {
                path,
                pattern,
                regex,
                glob,
            } => {
                let at = self.place(path)?;
                let re = regex::Regex::new(&if *regex {
                    pattern.clone()
                } else {
                    regex::escape(pattern)
                })
                .map_err(|e| ToolError::Invalid(e.to_string()))?;
                let (files, protected) = self.files_at(&at, glob.as_deref())?;
                let mut matches = Vec::new();
                let mut skipped = 0;
                'files: for (rel, place) in &files {
                    let Ok(text) = self.read_text(place) else {
                        skipped += 1;
                        continue;
                    };
                    for (n, line) in text.lines().enumerate() {
                        if re.is_match(line) {
                            if matches.len() >= MAX_MATCHES {
                                break 'files;
                            }
                            let line: String = line.chars().take(240).collect();
                            matches.push(json!({ "path": rel, "line": n + 1, "text": line }));
                        }
                    }
                }
                let mut out = json!({
                    "matches": matches,
                    "files_searched": files.len() - skipped,
                    "truncated": matches.len() >= MAX_MATCHES,
                });
                if protected > 0 {
                    out["protected_skipped"] = json!(protected);
                }
                Ok(out)
            }
            ToolCall::WriteFile {
                path,
                text,
                overwrite,
            } => {
                let at = self.place(path)?;
                let existed = self.meta(&at)?.is_some();
                if existed && !overwrite {
                    return Err(ToolError::Exists(at.shown()));
                }
                self.parents(&at, log)?;
                let kept = if existed {
                    self.preserve(&at, log)?
                } else {
                    None
                };
                self.write(
                    &at,
                    text.as_bytes(),
                    if existed {
                        WriteHow::Replace
                    } else {
                        WriteHow::CreateNew
                    },
                )?;
                if let (false, Place::Workspace(p)) = (existed, &at) {
                    log.steps.push(UndoStep::Created(p.clone()));
                }
                let mut out =
                    json!({ "wrote": at.shown(), "bytes": text.len(), "replaced": existed });
                if let Some(k) = kept {
                    out["previous_kept_in"] = json!(k);
                }
                Ok(out)
            }
            ToolCall::AppendFile { path, text } => {
                let at = self.place(path)?;
                let existed = self.meta(&at)?.is_some();
                self.parents(&at, log)?;
                match (&at, existed) {
                    (Place::Workspace(p), true) => self.keep_copy(p, log)?,
                    (Place::Workspace(p), false) => log.steps.push(UndoStep::Created(p.clone())),
                    _ => {}
                }
                self.write(&at, text.as_bytes(), WriteHow::Append)?;
                Ok(json!({ "appended": at.shown(), "bytes": text.len() }))
            }
            ToolCall::MakeDir { path } => {
                let at = self.place(path)?;
                if let Some(m) = self.meta(&at)? {
                    return if m.is_dir {
                        Ok(json!({ "folder": at.shown(), "existed": true }))
                    } else {
                        Err(ToolError::Exists(at.shown()))
                    };
                }
                self.parents(&at, log)?;
                match &at {
                    Place::Workspace(p) => {
                        self.dir.create_dir(p).map_err(|e| io_err(&at.shown(), e))?;
                        log.steps.push(UndoStep::CreatedDir(p.clone()));
                    }
                    Place::Outside(p) => {
                        std::fs::create_dir(p).map_err(|e| io_err(&at.shown(), e))?;
                    }
                }
                Ok(json!({ "folder": at.shown(), "existed": false }))
            }
            ToolCall::Copy {
                from,
                to,
                overwrite,
            } => {
                let (src, dst) = (self.place(from)?, self.place(to)?);
                if self.meta(&src)?.is_some_and(|m| m.is_dir) {
                    return Err(ToolError::Invalid(format!(
                        "{} is a folder; copy copies files",
                        src.shown()
                    )));
                }
                let existed = self.meta(&dst)?.is_some();
                if existed && !overwrite {
                    return Err(ToolError::Exists(dst.shown()));
                }
                self.parents(&dst, log)?;
                let kept = if existed {
                    self.preserve(&dst, log)?
                } else {
                    None
                };
                let mut from = self.open_stoppable(&src, log)?;
                let bytes = self.write_from(
                    &dst,
                    &mut from,
                    if existed {
                        WriteHow::Replace
                    } else {
                        WriteHow::CreateNew
                    },
                )?;
                if let (false, Place::Workspace(p)) = (existed, &dst) {
                    log.steps.push(UndoStep::Created(p.clone()));
                }
                let mut out = json!({ "copied": src.shown(), "to": dst.shown(), "bytes": bytes });
                if let Some(k) = kept {
                    out["previous_kept_in"] = json!(k);
                }
                Ok(out)
            }
            ToolCall::Move {
                from,
                to,
                overwrite,
            } => {
                let (src, dst) = (self.place(from)?, self.place(to)?);
                if src == dst {
                    return Err(ToolError::Invalid(
                        "a move needs two different paths".into(),
                    ));
                }
                let mut kept = None;
                if let Some(m) = self.meta(&dst)? {
                    if !overwrite || m.is_dir {
                        return Err(ToolError::Exists(dst.shown()));
                    }
                    // The file moved over is kept in the trash.
                    match &dst {
                        Place::Workspace(p) => {
                            let t = self.to_trash(p, log.id)?;
                            log.steps.push(UndoStep::Moved {
                                from: p.clone(),
                                to: t,
                            });
                        }
                        Place::Outside(p) => kept = Some(self.trash_outside(p, log.id)?),
                    }
                }
                self.parents(&dst, log)?;
                self.rename(&src, &dst)?;
                if let (Place::Workspace(a), Place::Workspace(b)) = (&src, &dst) {
                    log.steps.push(UndoStep::Moved {
                        from: a.clone(),
                        to: b.clone(),
                    });
                }
                let mut out = json!({ "moved": src.shown(), "to": dst.shown() });
                if let Some(k) = kept {
                    out["previous_kept_in"] = json!(k);
                }
                Ok(out)
            }
            ToolCall::Delete { path } => {
                let at = self.place(path)?;
                match &at {
                    Place::Workspace(p) if p.as_os_str().is_empty() => Err(ToolError::Invalid(
                        "the workspace itself cannot be deleted".into(),
                    )),
                    Place::Workspace(p) => {
                        let t = self.to_trash(p, log.id)?;
                        log.steps.push(UndoStep::Moved {
                            from: p.clone(),
                            to: t.clone(),
                        });
                        Ok(json!({ "deleted": at.shown(), "kept_in": slashed(&t) }))
                    }
                    Place::Outside(p) => {
                        if self.meta(&at)?.is_some_and(|m| m.is_dir) {
                            return Err(ToolError::Invalid(format!(
                                "{} is a folder outside the workspace; delete it by hand",
                                at.shown()
                            )));
                        }
                        // Kept in the workspace's trash, like any delete.
                        let t = self.trash_outside(p, log.id)?;
                        Ok(json!({ "deleted": at.shown(), "kept_in": t }))
                    }
                }
            }
            ToolCall::ReplaceText {
                path,
                glob,
                find,
                replace,
                regex,
            } => {
                let at = self.place(path)?;
                let re = regex::Regex::new(&if *regex {
                    find.clone()
                } else {
                    regex::escape(find)
                })
                .map_err(|e| ToolError::Invalid(e.to_string()))?;
                let (files, protected) = self.files_at(&at, glob.as_deref())?;
                let mut changed = Vec::new();
                let mut kept = Vec::new();
                let mut count = 0usize;
                for (rel, place) in &files {
                    let Ok(text) = self.read_text(place) else {
                        continue;
                    };
                    let n = re.find_iter(&text).count();
                    if n == 0 {
                        continue;
                    }
                    let new = if *regex {
                        re.replace_all(&text, replace.as_str()).into_owned()
                    } else {
                        re.replace_all(&text, regex::NoExpand(replace)).into_owned()
                    };
                    if new == text {
                        continue;
                    }
                    if let Some(k) = self.preserve(place, log)? {
                        kept.push(k);
                    }
                    self.write(place, new.as_bytes(), WriteHow::Replace)?;
                    count += n;
                    changed.push(rel.clone());
                }
                let mut out = json!({ "files_changed": changed, "replacements": count });
                if protected > 0 {
                    out["protected_skipped"] = json!(protected);
                }
                if !kept.is_empty() {
                    out["previous_kept_in"] = json!(kept);
                }
                Ok(out)
            }
            ToolCall::RenameBatch { path, glob, to } => {
                let at = self.place(path)?;
                let (plan, protected_skipped) = self.rename_plan(&at, glob, to)?;
                // Through temporary names, so a → b, b → c works.
                let mut staged = Vec::new();
                for (old, _) in &plan {
                    let src = Self::below(&at, old);
                    let tmp = Self::below(
                        &at,
                        &format!(
                            ".{old}.deskmage-{}.tmp",
                            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
                        ),
                    );
                    self.rename(&src, &tmp)?;
                    if let (Place::Workspace(a), Place::Workspace(b)) = (&src, &tmp) {
                        log.steps.push(UndoStep::Moved {
                            from: a.clone(),
                            to: b.clone(),
                        });
                    }
                    staged.push(tmp);
                }
                for ((_, new), tmp) in plan.iter().zip(&staged) {
                    let dest = Self::below(&at, new);
                    self.rename(tmp, &dest)?;
                    if let (Place::Workspace(a), Place::Workspace(b)) = (tmp, &dest) {
                        log.steps.push(UndoStep::Moved {
                            from: a.clone(),
                            to: b.clone(),
                        });
                    }
                }
                let renamed: Vec<Value> = plan
                    .iter()
                    .map(|(a, b)| json!({ "from": a, "to": b }))
                    .collect();
                let mut out = json!({ "renamed": renamed });
                if protected_skipped > 0 {
                    out["protected_skipped"] = json!(protected_skipped);
                }
                Ok(out)
            }
            ToolCall::CsvQuery {
                path,
                select,
                filter,
                sort,
                dedupe,
                limit,
                output,
            } => {
                let at = self.place(path)?;
                let format = Format::of(path).unwrap_or(super::table::Format::Csv);
                let table = format
                    .parse(&self.read_text(&at)?)
                    .map_err(|e| ToolError::Invalid(format!("{}: {e}", at.shown())))?;
                let q = Query {
                    select: select.clone(),
                    filter: filter.clone(),
                    sort: sort.clone(),
                    dedupe: *dedupe,
                    limit: limit.map(|l| l as usize),
                };
                let (result, matched) = super::table::query(&table, &q)
                    .map_err(|e| ToolError::Invalid(format!("{}: {e}", at.shown())))?;
                match output {
                    Some(o) => {
                        let dst = self.place(o)?;
                        let f = Format::of(o).ok_or_else(|| {
                            ToolError::Invalid(format!(
                                "{o:?}: the output's extension says its format (.csv, .tsv, .json or .jsonl)"
                            ))
                        })?;
                        self.write_new(&dst, f.write(&result).as_bytes(), log)?;
                        Ok(json!({
                            "rows_in": table.rows.len(),
                            "matched": matched,
                            "wrote": dst.shown(),
                            "rows_written": result.rows.len(),
                        }))
                    }
                    None => Ok(table_value(&result, table.rows.len(), matched)),
                }
            }
            ToolCall::Convert {
                from,
                to,
                overwrite,
            } => {
                let (src, dst) = (self.place(from)?, self.place(to)?);
                let fin = Format::of(from).ok_or_else(|| {
                    ToolError::Invalid(format!("{from:?}: not a table file by its extension"))
                })?;
                let fout = Format::of(to).ok_or_else(|| {
                    ToolError::Invalid(format!(
                        "{to:?}: its extension says the format (.csv, .tsv, .json or .jsonl)"
                    ))
                })?;
                let table = fin
                    .parse(&self.read_text(&src)?)
                    .map_err(|e| ToolError::Invalid(format!("{}: {e}", src.shown())))?;
                let text = fout.write(&table);
                let existed = self.meta(&dst)?.is_some();
                if existed && !overwrite {
                    return Err(ToolError::Exists(dst.shown()));
                }
                let mut out = json!({ "converted": src.shown(), "to": dst.shown(), "rows": table.rows.len() });
                if existed {
                    if let Some(k) = self.preserve(&dst, log)? {
                        out["previous_kept_in"] = json!(k);
                    }
                    self.write(&dst, text.as_bytes(), WriteHow::Replace)?;
                } else {
                    self.write_new(&dst, text.as_bytes(), log)?;
                }
                Ok(out)
            }
            ToolCall::JsonQuery { path, pointer } => {
                let at = self.place(path)?;
                let v: Value = serde_json::from_str(&self.read_text(&at)?).map_err(|e| {
                    ToolError::Invalid(format!("{}: not valid JSON: {e}", at.shown()))
                })?;
                let found = v.pointer(pointer).cloned().ok_or_else(|| {
                    ToolError::Invalid(format!("{}: nothing at {pointer:?}", at.shown()))
                })?;
                let text = found.to_string();
                if text.len() > super::DEFAULT_READ_BYTES as usize {
                    let cut: String = text
                        .chars()
                        .take(super::DEFAULT_READ_BYTES as usize)
                        .collect();
                    Ok(json!({ "json_text": cut, "truncated": true, "bytes": text.len() }))
                } else {
                    Ok(json!({ "value": found }))
                }
            }
            ToolCall::Undo {} => self.undo(),
            ToolCall::Shell { .. } => Err(ToolError::Invalid(
                "shell commands run through ShadowTools::run".into(),
            )),
        }
    }

    /// A new file, with its folders, recorded for undo.
    fn write_new(&self, at: &Place, data: &[u8], log: &mut CallLog) -> Result<(), ToolError> {
        if self.meta(at)?.is_some() {
            return Err(ToolError::Exists(at.shown()));
        }
        self.parents(at, log)?;
        self.write(at, data, WriteHow::CreateNew)?;
        if let Place::Workspace(p) = at {
            log.steps.push(UndoStep::Created(p.clone()));
        }
        Ok(())
    }

    /// The files a search or a replace covers: `at` itself if it is a
    /// file, else the files below it matching `glob` (default: all), and
    /// how many protected files ([`protected`]) were left out. A folder
    /// that is itself protected was named, and so approved: its files are
    /// not left out.
    fn files_at(
        &self,
        at: &Place,
        glob: Option<&str>,
    ) -> Result<(Vec<(String, Place)>, usize), ToolError> {
        let meta = self
            .meta(at)?
            .ok_or_else(|| ToolError::Missing(at.shown()))?;
        if !meta.is_dir {
            return Ok((vec![(at.shown(), at.clone())], 0));
        }
        let named = protected(Path::new(&at.shown()));
        let (items, _) = self.walk(at, true)?;
        let mut skipped = 0;
        let files = items
            .into_iter()
            .filter(|i| !i.is_dir && i.len <= MAX_SCAN_BYTES)
            .filter(|i| glob.is_none_or(|g| glob_match(g, &i.rel)))
            .filter(|i| {
                let keep = named || !protected(Path::new(&i.rel));
                skipped += usize::from(!keep);
                keep
            })
            .map(|i| {
                let p = Self::below(at, &i.rel);
                (i.rel, p)
            })
            .collect();
        Ok((files, skipped))
    }
}

/// A query's result, as returned to a model (at most a page of rows).
fn table_value(t: &Table, rows_in: usize, matched: usize) -> Value {
    let rows: Vec<&Vec<String>> = t.rows.iter().take(MAX_RETURNED_ROWS).collect();
    json!({
        "columns": t.columns,
        "rows": rows,
        "rows_in": rows_in,
        "matched": matched,
        "returned": rows.len(),
        "truncated": t.rows.len() > MAX_RETURNED_ROWS,
    })
}

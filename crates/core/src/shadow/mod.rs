//! Shadow tools: native file and data operations in one workspace folder,
//! so the agent never clicks through thirty spreadsheet cells or drags
//! fifteen files one by one (the "shadow interface" idea of Agent S4). One
//! `csv_query` replaces a scroll-select-copy loop; one `rename_batch`
//! replaces fifteen rename dialogs.
//!
//! A tool call is an action like any other (`{"op": "tool", "tool":
//! {"name": "read_file", "path": "notes.txt"}}`) and goes through the
//! runner the same way:
//!
//! 1. **Inspect.** Its paths are placed ([`ShadowTools::inspect`]): inside
//!    the workspace or outside it (the real place, links resolved), whether
//!    they exist, whether they hold credentials.
//! 2. **Classify.** The firewall judges those facts, never the model's
//!    words ([`crate::firewall::Firewall::classify_tool`]):
//!    * reading in the workspace is Green;
//!    * writing in the workspace is Yellow, and can be undone;
//!    * these are Red and wait for a human: deleting, any path outside the
//!      workspace, credentials files, a repository's internals, and any
//!      shell command (more so with the network, or with no sandbox).
//! 3. **Run**, if allowed. The tool checks first that the facts have not
//!    changed since they were judged.
//!
//! Confinement is the operating system's, not string checks: a workspace
//! path is opened beneath the workspace's directory handle
//! ([`cap_std::fs::Dir`]), component by component without following links
//! out, so neither `..` nor a symbolic link can leave it, and nothing can
//! change between a check and the open. A shell command runs under a
//! seatbelt profile on macOS ([`Sandbox`]).
//!
//! Yellow writes keep an undo record. Overwritten files are copied to
//! `.deskmage/undo/` first, and deleted files are moved to
//! `.deskmage/trash/` rather than erased. The `undo` tool puts back the
//! last call's changes.
//!
//! What a tool returns goes to a model, so secrets in it (API keys,
//! tokens, private keys) are replaced by `[redacted: …]`.

mod exec;
mod glob;
mod paths;
mod shell;
pub mod table;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio_util::sync::CancellationToken;

pub use glob::{glob_match, glob_valid};
pub use paths::{RESERVED, credentials_kind};
pub use shell::{Sandbox, bwrap, landlock_available, lsm_has_landlock};
use table::{RowFilter, SortKey};

/// The longest path a call may name.
pub const MAX_PATH_LEN: usize = 4096;
/// The most text one call may write.
pub const MAX_WRITE_BYTES: usize = 1 << 20;
/// What `read_file` returns by default, and at most.
pub const DEFAULT_READ_BYTES: u32 = 32 * 1024;
pub const MAX_READ_BYTES: u32 = 256 * 1024;
/// The largest file `search`, `replace_text` and the table tools read.
pub const MAX_SCAN_BYTES: u64 = 16 << 20;
/// The most files one call lists, searches, renames or rewrites.
pub const MAX_FILES: usize = 2_000;
/// Rows a query returns (a file written by a query has them all).
pub const MAX_RETURNED_ROWS: usize = 200;
/// Search matches returned.
pub const MAX_MATCHES: usize = 200;
/// Of each of a shell command's stdout and stderr.
pub const MAX_SHELL_OUTPUT: usize = 64 * 1024;
pub const DEFAULT_SHELL_TIMEOUT_MS: u32 = 30_000;
pub const MAX_SHELL_TIMEOUT_MS: u32 = 600_000;
/// Undo records kept.
pub const MAX_UNDO: usize = 50;

fn here() -> String {
    ".".into()
}
fn is_here(p: &String) -> bool {
    p == "."
}

/// One tool call. Unknown fields are refused, as for every action.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "name", rename_all = "snake_case", deny_unknown_fields)]
pub enum ToolCall {
    /// A text file (or its first `max_bytes`).
    ReadFile {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_bytes: Option<u32>,
    },
    /// A folder's entries; `recursive` walks below it; `glob` filters
    /// paths relative to it.
    ListDir {
        #[serde(default = "here", skip_serializing_if = "is_here")]
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        glob: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        recursive: bool,
    },
    /// Lines containing `pattern` (a regular expression with `regex`) in a
    /// file, or in the files below a folder that match `glob`.
    Search {
        #[serde(default = "here", skip_serializing_if = "is_here")]
        path: String,
        pattern: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        regex: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        glob: Option<String>,
    },
    /// Write a file; replacing an existing one needs `overwrite`.
    WriteFile {
        path: String,
        text: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        overwrite: bool,
    },
    AppendFile {
        path: String,
        text: String,
    },
    MakeDir {
        path: String,
    },
    /// A file, to a new path (or over one, with `overwrite`).
    Copy {
        from: String,
        to: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        overwrite: bool,
    },
    /// Move or rename a file or folder.
    Move {
        from: String,
        to: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        overwrite: bool,
    },
    /// Moves it to the workspace's trash (Red: a human approves).
    Delete {
        path: String,
    },
    /// Replace text in a file, or in the files below a folder that match
    /// `glob`. With `regex`, `replace` may use `$1`, `${name}`.
    ReplaceText {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        glob: Option<String>,
        find: String,
        replace: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        regex: bool,
    },
    /// Rename the files in a folder that match `glob`, by a template:
    /// `{name}`, `{stem}`, `{ext}`, `{n}` (1, 2, … in name order), `{n:03}`.
    RenameBatch {
        #[serde(default = "here", skip_serializing_if = "is_here")]
        path: String,
        glob: String,
        to: String,
    },
    /// Query a table file (CSV, TSV, JSON or JSON Lines). With `output`,
    /// the result is written there (its extension says the format).
    CsvQuery {
        path: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        select: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        filter: Vec<RowFilter>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        sort: Vec<SortKey>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        dedupe: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    /// A table file to another format, by the extensions.
    Convert {
        from: String,
        to: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        overwrite: bool,
    },
    /// The value at a JSON pointer (RFC 6901: `/items/0/name`).
    JsonQuery {
        path: String,
        #[serde(default)]
        pointer: String,
    },
    /// A shell command, in the workspace (Red: a human approves).
    Shell {
        command: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        network: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u32>,
    },
    /// Put back the last call's changes.
    Undo {},
}

/// What a call does to a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    Read,
    Write,
    Delete,
}

/// The tool names, in protocol order.
pub const TOOLS: [&str; 16] = [
    "read_file",
    "list_dir",
    "search",
    "write_file",
    "append_file",
    "make_dir",
    "copy",
    "move",
    "delete",
    "replace_text",
    "rename_batch",
    "csv_query",
    "convert",
    "json_query",
    "shell",
    "undo",
];

/// A glob's problem, naming the field.
fn glob_ok(g: &str) -> Result<(), String> {
    glob_valid(g).map_err(|e| format!("glob: {e}"))
}

impl ToolCall {
    pub fn name(&self) -> &'static str {
        let i = match self {
            ToolCall::ReadFile { .. } => 0,
            ToolCall::ListDir { .. } => 1,
            ToolCall::Search { .. } => 2,
            ToolCall::WriteFile { .. } => 3,
            ToolCall::AppendFile { .. } => 4,
            ToolCall::MakeDir { .. } => 5,
            ToolCall::Copy { .. } => 6,
            ToolCall::Move { .. } => 7,
            ToolCall::Delete { .. } => 8,
            ToolCall::ReplaceText { .. } => 9,
            ToolCall::RenameBatch { .. } => 10,
            ToolCall::CsvQuery { .. } => 11,
            ToolCall::Convert { .. } => 12,
            ToolCall::JsonQuery { .. } => 13,
            ToolCall::Shell { .. } => 14,
            ToolCall::Undo {} => 15,
        };
        TOOLS[i]
    }

    /// The paths it names, and what it does to each.
    pub fn accesses(&self) -> Vec<(&str, Access)> {
        use Access::*;
        match self {
            ToolCall::ReadFile { path, .. }
            | ToolCall::ListDir { path, .. }
            | ToolCall::Search { path, .. }
            | ToolCall::JsonQuery { path, .. } => vec![(path, Read)],
            ToolCall::WriteFile { path, .. }
            | ToolCall::AppendFile { path, .. }
            | ToolCall::MakeDir { path }
            | ToolCall::ReplaceText { path, .. }
            | ToolCall::RenameBatch { path, .. } => vec![(path, Write)],
            ToolCall::Copy { from, to, .. } | ToolCall::Convert { from, to, .. } => {
                vec![(from, Read), (to, Write)]
            }
            ToolCall::Move { from, to, .. } => vec![(from, Write), (to, Write)],
            ToolCall::Delete { path } => vec![(path, Delete)],
            ToolCall::CsvQuery { path, output, .. } => {
                let mut v = vec![(path.as_str(), Read)];
                if let Some(o) = output {
                    v.push((o, Write));
                }
                v
            }
            ToolCall::Shell { .. } | ToolCall::Undo {} => Vec::new(),
        }
    }

    /// Does it only read? (Guide mode allows those; anything else changes
    /// the machine, like input.)
    pub fn read_only(&self) -> bool {
        !matches!(self, ToolCall::Shell { .. } | ToolCall::Undo {})
            && self.accesses().iter().all(|(_, a)| *a == Access::Read)
    }

    /// Checks beyond the schema: sizes, patterns, templates, timeouts.
    pub fn validate(&self) -> Result<(), String> {
        for (p, _) in self.accesses() {
            if p.is_empty() {
                return Err("a path is empty".into());
            }
            if p.len() > MAX_PATH_LEN {
                return Err(format!("a path is longer than {MAX_PATH_LEN} bytes"));
            }
        }
        let size = |what: &str, s: &str| {
            if s.len() > MAX_WRITE_BYTES {
                Err(format!(
                    "{what} is {} bytes; one call writes at most {MAX_WRITE_BYTES}",
                    s.len()
                ))
            } else {
                Ok(())
            }
        };
        match self {
            ToolCall::ReadFile {
                max_bytes: Some(n), ..
            } if *n == 0 || *n > MAX_READ_BYTES => {
                Err(format!("max_bytes must be 1 to {MAX_READ_BYTES}"))
            }
            ToolCall::ListDir { glob: Some(g), .. } => glob_ok(g),
            ToolCall::Search {
                pattern,
                regex,
                glob,
                ..
            } => {
                if pattern.is_empty() {
                    return Err("the search pattern is empty".into());
                }
                if *regex {
                    regex::Regex::new(pattern).map_err(|e| format!("pattern: {e}"))?;
                }
                glob.as_deref().map_or(Ok(()), glob_ok)
            }
            ToolCall::WriteFile { text, .. } | ToolCall::AppendFile { text, .. } => {
                size("the text", text)
            }
            ToolCall::ReplaceText {
                find,
                replace,
                regex,
                glob,
                ..
            } => {
                if find.is_empty() {
                    return Err("`find` is empty".into());
                }
                size("`replace`", replace)?;
                if *regex {
                    regex::Regex::new(find).map_err(|e| format!("find: {e}"))?;
                }
                glob.as_deref().map_or(Ok(()), glob_ok)
            }
            ToolCall::RenameBatch { glob, to, .. } => {
                glob_ok(glob)?;
                exec::Template::parse(to).map(|_| ())
            }
            ToolCall::CsvQuery { limit: Some(0), .. } => Err("limit must be at least 1".into()),
            ToolCall::JsonQuery { pointer, .. }
                if !pointer.is_empty() && !pointer.starts_with('/') =>
            {
                Err(format!(
                    "{pointer:?} is not a JSON pointer: it starts with `/` (or is empty, for the whole document)"
                ))
            }
            ToolCall::Shell {
                command,
                timeout_ms,
                ..
            } => {
                if command.trim().is_empty() {
                    return Err("the command is empty".into());
                }
                size("the command", command)?;
                match timeout_ms {
                    Some(t) if *t == 0 || *t > MAX_SHELL_TIMEOUT_MS => {
                        Err(format!("timeout_ms must be 1 to {MAX_SHELL_TIMEOUT_MS}"))
                    }
                    _ => Ok(()),
                }
            }
            _ => Ok(()),
        }
    }
}

/// One path a call names, as the firewall sees it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PathFact {
    pub access: Access,
    /// Relative to the workspace inside it; the real absolute path outside.
    pub shown: String,
    pub inside: bool,
    pub exists: bool,
    /// What it holds, if it looks like credentials or keys.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credentials: Option<&'static str>,
    /// In a repository's `.git` folder.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub repository_internals: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ShellFacts {
    pub command: String,
    pub network: bool,
    pub sandboxed: bool,
}

/// Everything the firewall judges a call by, read from the file system
/// when it was inspected.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ToolFacts {
    pub tool: &'static str,
    pub paths: Vec<PathFact>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell: Option<ShellFacts>,
}

impl ToolFacts {
    /// One line for a human ("Delete old/report.csv"), with real paths.
    pub fn summary(&self, call: &ToolCall) -> String {
        let p = |i: usize| self.paths.get(i).map_or("?", |f| f.shown.as_str());
        let s = match call {
            ToolCall::ReadFile { .. } => format!("Read {}", p(0)),
            ToolCall::ListDir { .. } => format!("List {}", p(0)),
            ToolCall::Search { pattern, .. } => format!("Search {} for {pattern:?}", p(0)),
            ToolCall::WriteFile { .. } if self.paths.first().is_some_and(|f| f.exists) => {
                format!("Overwrite {}", p(0))
            }
            ToolCall::WriteFile { .. } => format!("Write {}", p(0)),
            ToolCall::AppendFile { .. } => format!("Append to {}", p(0)),
            ToolCall::MakeDir { .. } => format!("Make the folder {}", p(0)),
            ToolCall::Copy { .. } => format!("Copy {} to {}", p(0), p(1)),
            ToolCall::Move { .. } => format!("Move {} to {}", p(0), p(1)),
            ToolCall::Delete { .. } => format!("Delete {}", p(0)),
            ToolCall::ReplaceText { find, .. } => format!("Replace {find:?} in {}", p(0)),
            ToolCall::RenameBatch { glob, to, .. } => {
                format!("Rename {glob} in {} to {to}", p(0))
            }
            ToolCall::CsvQuery {
                output: Some(_), ..
            } => {
                format!("Query {} into {}", p(0), p(1))
            }
            ToolCall::CsvQuery { .. } => format!("Query {}", p(0)),
            ToolCall::Convert { .. } => format!("Convert {} to {}", p(0), p(1)),
            ToolCall::JsonQuery { .. } => format!("Read JSON from {}", p(0)),
            ToolCall::Shell { command, .. } => {
                let c: String = command.chars().take(160).collect();
                format!("Run `{c}` in the workspace")
            }
            ToolCall::Undo {} => "Undo the last tool call".into(),
        };
        let outside = self.paths.iter().any(|f| !f.inside);
        if outside {
            format!("{s} (outside the workspace)")
        } else {
            s
        }
    }
}

#[derive(Debug, Error, Clone, PartialEq)]
pub enum ToolError {
    #[error("{0}")]
    Path(String),
    #[error("{0} already exists; set `overwrite` to replace it")]
    Exists(String),
    #[error("{0} does not exist")]
    Missing(String),
    #[error("{0}")]
    Invalid(String),
    #[error("{path}: {message}")]
    Io { path: String, message: String },
    #[error("{0}")]
    Shell(String),
    #[error("the command did not finish in time and was stopped")]
    Timeout(Value),
    #[error("{0} changed after it was checked; nothing was done")]
    Changed(String),
    #[error("nothing to undo")]
    NothingToUndo,
    /// Its batch was stopped: a command was killed (with everything it
    /// started) before it ended, or a copy ended at its next chunk.
    #[error("stopped before it finished")]
    Cancelled,
}

/// The workspace and its tools: one per engine.
pub struct ShadowTools {
    root: PathBuf,
    dir: cap_std::fs::Dir,
    home: Option<PathBuf>,
    sandbox: Sandbox,
    journal: Mutex<exec::Journal>,
}

impl std::fmt::Debug for ShadowTools {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShadowTools")
            .field("root", &self.root)
            .field("sandbox", &self.sandbox)
            .finish_non_exhaustive()
    }
}

impl ShadowTools {
    /// Tools for the workspace folder `root` (it must exist). Shell
    /// commands get the best sandbox this system has, and `~` is `$HOME`.
    pub fn open(root: &Path) -> Result<Arc<Self>, ToolError> {
        let home = crate::dirs::home();
        Self::open_with(root, Sandbox::detect(), home.as_deref())
    }

    /// With a chosen sandbox, and `home`: what `~` means, and the folder a
    /// shell command may not read (except the workspace in it).
    pub fn open_with(
        root: &Path,
        sandbox: Sandbox,
        home: Option<&Path>,
    ) -> Result<Arc<Self>, ToolError> {
        let io = |e: std::io::Error| ToolError::Io {
            path: root.display().to_string(),
            message: e.to_string(),
        };
        let root = std::fs::canonicalize(root).map_err(io)?;
        if !root.is_dir() {
            return Err(ToolError::Path(format!(
                "the workspace {} is not a folder",
                root.display()
            )));
        }
        let dir =
            cap_std::fs::Dir::open_ambient_dir(&root, cap_std::ambient_authority()).map_err(io)?;
        let home = home.and_then(|h| std::fs::canonicalize(h).ok());
        Ok(Arc::new(Self {
            root,
            dir,
            home,
            sandbox,
            journal: Mutex::new(exec::Journal::default()),
        }))
    }

    /// The workspace, canonical.
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn sandbox(&self) -> &Sandbox {
        &self.sandbox
    }

    /// The facts the firewall judges `call` by. Errors are calls that can
    /// never run (a malformed path, the reserved folder, a missing source,
    /// a write over a file without `overwrite`).
    pub async fn inspect(self: &Arc<Self>, call: &ToolCall) -> Result<ToolFacts, ToolError> {
        let me = self.clone();
        let call = call.clone();
        tokio::task::spawn_blocking(move || me.inspect_now(&call))
            .await
            .unwrap_or_else(|e| Err(ToolError::Invalid(format!("the tool task failed: {e}"))))
    }

    /// Run `call`, first checking that its facts are still `checked` (what
    /// the firewall judged and a human may have approved). Once `stop` is
    /// cancelled, a command is killed with everything it started and
    /// reaped, and a copy ends at its next chunk: [`ToolError::Cancelled`]
    /// (the other tools are bounded, and end as they would have). Nothing
    /// runs on after this returns.
    pub async fn run(
        self: &Arc<Self>,
        call: &ToolCall,
        checked: &ToolFacts,
        stop: &CancellationToken,
    ) -> Result<Value, ToolError> {
        if let ToolCall::Shell {
            command,
            network,
            timeout_ms,
        } = call
        {
            let limit =
                Duration::from_millis(u64::from(timeout_ms.unwrap_or(DEFAULT_SHELL_TIMEOUT_MS)));
            return shell::run(
                &self.sandbox,
                &self.root,
                self.home.as_deref(),
                command,
                *network,
                limit,
                stop,
            )
            .await;
        }
        let me = self.clone();
        let call = call.clone();
        let checked = checked.clone();
        let token = stop.clone();
        let out = tokio::task::spawn_blocking(move || {
            // What runs is what was judged: the same places, each the same
            // (a new one, as a rename's new name or an undo's, counts).
            let now = me.inspect_now(&call)?;
            if now != checked {
                let changed = now
                    .paths
                    .iter()
                    .zip(&checked.paths)
                    .find(|(a, b)| a != b)
                    .map(|(a, _)| a)
                    .or_else(|| now.paths.get(checked.paths.len()))
                    .or_else(|| checked.paths.get(now.paths.len()))
                    .map_or_else(|| call.name().to_string(), |f| f.shown.clone());
                return Err(ToolError::Changed(changed));
            }
            me.execute(&call, token)
        })
        .await
        .unwrap_or_else(|e| Err(ToolError::Invalid(format!("the tool task failed: {e}"))));
        // A call that ended in an error after the stop ended because of it;
        // one that finished anyway reports what it did.
        match out {
            Err(_) if stop.is_cancelled() => Err(ToolError::Cancelled),
            out => out,
        }
    }
}

/// Replace secrets in every string of `v`; the kinds replaced.
pub fn redact_value(v: &mut Value) -> Vec<&'static str> {
    let mut kinds = Vec::new();
    match v {
        Value::String(s) => {
            let (clean, k) = crate::firewall::redact_secrets(s);
            if !k.is_empty() {
                *s = clean;
                kinds.extend(k);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|i| kinds.extend(redact_value(i))),
        Value::Object(o) => o.values_mut().for_each(|i| kinds.extend(redact_value(i))),
        _ => {}
    }
    kinds.sort_unstable();
    kinds.dedup();
    kinds
}

/// Test help: a symbolic link at `at` to `target`. False where this system
/// will not let the user make one (Windows refuses without Developer Mode
/// or administrator rights): the test then has nothing to check, and says
/// so.
#[cfg(test)]
pub(crate) fn test_symlink(target: impl AsRef<Path>, at: impl AsRef<Path>) -> bool {
    let (target, at) = (target.as_ref(), at.as_ref());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, at).unwrap();
        true
    }
    #[cfg(windows)]
    {
        // A relative target is relative to the link's folder, and Windows
        // resolves it only with its own separators.
        let target = PathBuf::from(target.to_string_lossy().replace('/', "\\"));
        let leads_to = at
            .parent()
            .map_or_else(|| target.clone(), |p| p.join(&target));
        let made = if leads_to.is_dir() {
            std::os::windows::fs::symlink_dir(&target, at)
        } else {
            std::os::windows::fs::symlink_file(&target, at)
        };
        match made {
            Ok(()) => true,
            // ERROR_PRIVILEGE_NOT_HELD
            Err(e) if e.raw_os_error() == Some(1314) => {
                eprintln!("skipped: this account may not make symbolic links ({e})");
                false
            }
            Err(e) => panic!("symbolic link {}: {e}", at.display()),
        }
    }
}

#[cfg(test)]
mod tests;

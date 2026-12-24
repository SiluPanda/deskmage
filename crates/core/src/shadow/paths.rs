//! Where a path a model gave lands: inside the workspace (and where), or
//! outside it (and the real place it names).
//!
//! This is the *classification* step. Confinement itself is the
//! operating system's: a workspace path is opened beneath the workspace's
//! directory handle, component by component, so a `..` or a symbolic link
//! met on the way cannot lead out ([`super::ShadowTools`]). Here a path is
//! only read lexically, plus the real location of the deepest part that
//! exists, so that an outside path is shown to a human as the place it
//! really names (`/Users/me/project/../.ssh` is `/Users/me/.ssh`).

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

use super::ToolError;

/// The folder inside the workspace that deskmage keeps for itself (undo
/// copies, the trash, the shell's temporary files). Tools never touch it.
pub const RESERVED: &str = ".deskmage";

/// Where a path lands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// Inside the workspace: a normal relative path, without `.` or `..`
    /// (empty for the workspace itself).
    Workspace(PathBuf),
    /// Outside it: the absolute path, its existing part resolved to the
    /// real location.
    Outside(PathBuf),
}

impl Place {
    /// How a human sees it: relative inside the workspace (see
    /// [`slashed`]), absolute outside.
    pub(crate) fn shown(&self) -> String {
        match self {
            Place::Workspace(p) if p.as_os_str().is_empty() => ".".into(),
            Place::Workspace(p) => slashed(p),
            Place::Outside(p) => p.display().to_string(),
        }
    }
}

/// A path in the workspace as the tools report it: its parts joined by
/// `/` on every system, so a model, and a playbook it writes, sees one
/// form. (On Unix a `\` is part of a name, and stays.)
pub(crate) fn slashed(rel: &Path) -> String {
    let mut out = String::new();
    for c in rel.components() {
        if !out.is_empty() {
            out.push('/');
        }
        out.push_str(&c.as_os_str().to_string_lossy());
    }
    out
}

/// Place `given` relative to the workspace `root` (canonical). `~` and
/// `~/…` mean `home`. Errors: an empty or overlong path, a NUL byte, or a
/// path into the reserved folder.
pub(crate) fn place(root: &Path, home: Option<&Path>, given: &str) -> Result<Place, ToolError> {
    if given.is_empty() {
        return Err(ToolError::Path("a path is empty".into()));
    }
    if given.len() > super::MAX_PATH_LEN {
        return Err(ToolError::Path(format!(
            "a path is longer than {} bytes",
            super::MAX_PATH_LEN
        )));
    }
    if given.contains('\0') {
        return Err(ToolError::Path("a path contains a NUL byte".into()));
    }
    let tilde = given == "~" || given.starts_with("~/");
    let joined = match (tilde, home) {
        (true, Some(h)) => h.join(given.trim_start_matches('~').trim_start_matches('/')),
        (true, None) => {
            return Err(ToolError::Path(format!(
                "{given:?}: there is no home folder to resolve `~` against"
            )));
        }
        (false, _) if Path::new(given).is_absolute() => PathBuf::from(given),
        (false, _) => root.join(given),
    };
    let lexical = normalize(&joined);
    // The real place: the deepest existing ancestor, with links resolved
    // (so `/tmp/x` and `/private/tmp/x` are one place), then the rest.
    let real = real_location(&lexical).map_err(|link| {
        ToolError::Path(format!(
            "{given:?} goes through a link ({}) to something that does not exist: \
             a write would create that, not this; name the real path instead",
            link.display()
        ))
    })?;
    let at = match real.strip_prefix(root) {
        Ok(rel) => Place::Workspace(rel.to_path_buf()),
        Err(_) => Place::Outside(real),
    };
    if let Place::Workspace(rel) = &at
        && is_reserved(rel)
    {
        return Err(ToolError::Path(format!(
            "{given:?} is inside {RESERVED}/, which deskmage keeps for itself"
        )));
    }
    Ok(at)
}

/// Is the workspace path `rel` the reserved folder or inside it (in any
/// spelling the file system takes for it)?
pub(crate) fn is_reserved(rel: &Path) -> bool {
    matches!(rel.components().next(), Some(Component::Normal(first)) if is_named(first, RESERVED))
}

/// Code points HFS+ ignores when it compares names (the list git uses
/// since CVE-2014-9390): there, `.g\u{200c}it` is `.git`.
fn hfs_ignorable(c: char) -> bool {
    matches!(
        c,
        '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{206a}'..='\u{206f}' | '\u{feff}'
    )
}

/// A file name as a file system that ignores case may match it (APFS and
/// HFS+ as macOS formats them, NTFS): case folded (upper then lower, so
/// `ſ` is `s` and the Kelvin sign is `k`), without the code points HFS+
/// ignores, and without what Windows drops (an alternate data stream's
/// `:…`, trailing dots and spaces). Matching folded names can only make a
/// check stricter on a file system that tells the spellings apart.
pub(crate) fn folded(name: &str) -> String {
    let name = name.split(':').next().unwrap_or_default();
    let kept: String = name.chars().filter(|c| !hfs_ignorable(*c)).collect();
    kept.trim_end_matches(['.', ' '])
        .to_uppercase()
        .to_lowercase()
}

/// Is `name` (one path component) `want` (lower case) as the file system
/// may see it?
pub(crate) fn is_named(name: &OsStr, want: &str) -> bool {
    folded(&name.to_string_lossy()) == want
}

/// `.` and `..` folded away lexically (`..` at the root stays at the root).
pub(crate) fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c.as_os_str()),
        }
    }
    out
}

/// `p` with its deepest existing ancestor replaced by that ancestor's real
/// (link-resolved) path. `Err` with the link, if a part of `p` is a link
/// that leads nowhere (or in a circle): a write through it would create
/// the link's target, a place `p` does not show.
fn real_location(p: &Path) -> Result<PathBuf, PathBuf> {
    let mut existing = p.to_path_buf();
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(real) = std::fs::canonicalize(&existing) {
            let mut out = real;
            for part in rest.iter().rev() {
                out.push(part);
            }
            return Ok(out);
        }
        if std::fs::symlink_metadata(&existing).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(existing);
        }
        match (existing.file_name(), existing.parent()) {
            (Some(name), Some(parent)) => {
                rest.push(name.to_os_string());
                existing = parent.to_path_buf();
            }
            _ => return Ok(p.to_path_buf()),
        }
    }
}

/// What a path is, if it holds credentials or keys: their folders and
/// files, by name. Reading one is Red, since its contents would reach a
/// model; writing one could plant a key.
pub fn credentials_kind(path: &Path) -> Option<&'static str> {
    const FOLDERS: &[(&str, &str)] = &[
        (".ssh", "SSH keys"),
        (".gnupg", "GnuPG keys"),
        (".aws", "AWS credentials"),
        (".azure", "Azure credentials"),
        (".kube", "Kubernetes credentials"),
        (".docker", "Docker credentials"),
        (".password-store", "a password store"),
        ("Keychains", "keychains"),
        ("gcloud", "Google Cloud credentials"),
        ("1Password", "a password manager"),
        ("Bitwarden", "a password manager"),
    ];
    const FILES: &[(&str, &str)] = &[
        (".netrc", "a .netrc login file"),
        (".npmrc", "an npm credentials file"),
        (".pypirc", "a PyPI credentials file"),
        (".git-credentials", "Git credentials"),
        (".pgpass", "a PostgreSQL password file"),
        ("id_rsa", "a private key"),
        ("id_dsa", "a private key"),
        ("id_ecdsa", "a private key"),
        ("id_ed25519", "a private key"),
        ("credentials", "a credentials file"),
        ("credentials.json", "a credentials file"),
        ("token.json", "a token file"),
        ("Cookies", "browser cookies"),
        ("Login Data", "saved browser passwords"),
    ];
    const EXTENSIONS: &[(&str, &str)] = &[
        ("pem", "a key or certificate file"),
        ("key", "a private key"),
        ("p12", "a key bundle"),
        ("pfx", "a key bundle"),
        ("keychain", "a keychain"),
        ("keychain-db", "a keychain"),
        ("kdbx", "a password database"),
    ];
    // Names as the file system may match them: on macOS and Windows
    // `.SSH` is `.ssh`.
    for c in path.components() {
        if let Component::Normal(name) = c {
            let name = folded(&name.to_string_lossy());
            if let Some((_, kind)) = FOLDERS.iter().find(|(f, _)| f.eq_ignore_ascii_case(&name)) {
                return Some(kind);
            }
        }
    }
    let name = folded(&path.file_name()?.to_string_lossy());
    if name == ".env" || name.starts_with(".env.") {
        return Some("an environment file");
    }
    if let Some((_, kind)) = FILES.iter().find(|(f, _)| f.eq_ignore_ascii_case(&name)) {
        return Some(kind);
    }
    let ext = Path::new(&name).extension()?.to_string_lossy();
    EXTENSIONS
        .iter()
        .find(|(e, _)| ext.eq_ignore_ascii_case(e))
        .map(|(_, kind)| *kind)
}

/// A repository's internals, where a write can make code run later (hooks,
/// `core.fsmonitor` in the config), in any spelling the file system takes
/// for `.git`.
pub(crate) fn is_repository_internals(path: &Path) -> bool {
    path.components()
        .any(|c| matches!(c, Component::Normal(n) if is_named(n, ".git")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let r = std::fs::canonicalize(t.path()).unwrap();
        (t, r)
    }

    #[test]
    fn relative_paths_stay_in_the_workspace_and_escapes_are_shown_for_real() {
        let (_t, r) = root();
        std::fs::create_dir(r.join("docs")).unwrap();
        let home = r.parent().unwrap().to_path_buf();
        let p = |g: &str| place(&r, Some(&home), g).unwrap();
        assert_eq!(p("a.txt"), Place::Workspace("a.txt".into()));
        assert_eq!(p("./docs/../a.txt"), Place::Workspace("a.txt".into()));
        assert_eq!(
            p("docs/new/x.csv"),
            Place::Workspace("docs/new/x.csv".into())
        );
        assert_eq!(p("."), Place::Workspace(PathBuf::new()));
        assert_eq!(p(".").shown(), ".");
        assert_eq!(p("docs/new/x.csv").shown(), "docs/new/x.csv");
        // Out by `..`, by an absolute path, by `~`: the real place.
        let up = home.join("secret.txt");
        assert_eq!(p("../secret.txt"), Place::Outside(up.clone()));
        assert_eq!(p("docs/../../secret.txt"), Place::Outside(up.clone()));
        assert_eq!(p("~/secret.txt"), Place::Outside(up.clone()));
        let sep = std::path::MAIN_SEPARATOR;
        let through = format!("{}{sep}docs{sep}..{sep}..{sep}secret.txt", r.display());
        assert_eq!(p(&through), Place::Outside(up));
        // Links on the way resolved too (on macOS, /etc is /private/etc).
        #[cfg(unix)]
        assert_eq!(p("/etc/../etc/hosts").shown(), {
            let real = std::fs::canonicalize("/etc/hosts").unwrap();
            real.display().to_string()
        });
        // An absolute path into the workspace is a workspace path.
        let abs = r.join("docs/x.csv");
        assert_eq!(
            p(abs.to_str().unwrap()),
            Place::Workspace("docs/x.csv".into())
        );
    }

    #[test]
    fn a_link_inside_the_workspace_is_placed_where_it_leads() {
        let (_t, r) = root();
        let outside = tempfile::tempdir().unwrap();
        let real_outside = std::fs::canonicalize(outside.path()).unwrap();
        if !crate::shadow::test_symlink(&real_outside, r.join("elsewhere")) {
            return;
        }
        let p = place(&r, None, "elsewhere/notes.txt").unwrap();
        assert_eq!(p, Place::Outside(real_outside.join("notes.txt")));
    }

    #[test]
    fn the_reserved_folder_and_malformed_paths_are_refused() {
        let (_t, r) = root();
        for bad in [
            ".deskmage/undo/1/a",
            "./.deskmage",
            "x/../.deskmage/trash",
            "",
            "a\0b",
        ] {
            assert!(place(&r, None, bad).is_err(), "{bad:?}");
        }
        assert!(place(&r, None, &"a/".repeat(3000)).is_err());
        assert!(
            place(&r, None, "~/x").is_err(),
            "no home to resolve against"
        );
        // A file merely named like the folder is fine.
        assert!(place(&r, None, "notes/.deskmage.txt").is_ok());
    }

    #[test]
    fn credentials_are_recognised_by_folder_file_and_extension() {
        for (p, kind) in [
            ("/Users/me/.ssh/config", "SSH keys"),
            ("keys/id_ed25519", "a private key"),
            ("app/.env", "an environment file"),
            ("app/.env.production", "an environment file"),
            ("certs/server.PEM", "a key or certificate file"),
            ("/Users/me/.aws/credentials", "AWS credentials"),
            ("Library/Keychains/login.keychain-db", "keychains"),
            ("deploy/.netrc", "a .netrc login file"),
        ] {
            assert_eq!(credentials_kind(Path::new(p)), Some(kind), "{p}");
        }
        for p in [
            "notes/env.md",
            "src/key_handler.rs",
            "report.csv",
            ".environment",
        ] {
            assert_eq!(credentials_kind(Path::new(p)), None, "{p}");
        }
        assert!(is_repository_internals(Path::new(
            "repo/.git/hooks/pre-commit"
        )));
        assert!(!is_repository_internals(Path::new("repo/.gitignore")));
    }
}

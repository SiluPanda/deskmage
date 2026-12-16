//! Workspace rules from CLAUDE.md that are checked by a test, not left to
//! convention.

use std::path::{Path, PathBuf};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .to_path_buf()
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let p = entry.unwrap().path();
        if p.is_dir() {
            if p.file_name()
                .is_some_and(|n| n != "target" && n != "proptest-regressions")
            {
                rust_files(&p, out);
            }
        } else if p.extension().is_some_and(|e| e == "rs") {
            out.push(p);
        }
    }
}

fn all_rust_files() -> Vec<PathBuf> {
    let mut out = Vec::new();
    rust_files(&workspace().join("crates"), &mut out);
    out.sort();
    assert!(out.len() > 40, "found only {} files", out.len());
    out
}

fn rel(p: &Path) -> String {
    p.strip_prefix(workspace())
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

/// Lines with `//` comments removed (good enough here: the patterns below
/// never appear inside string literals in this workspace, except in this
/// file, which is skipped).
fn code_lines(src: &str) -> impl Iterator<Item = (usize, &str)> {
    src.lines()
        .enumerate()
        .map(|(i, l)| (i + 1, l.split("//").next().unwrap_or("")))
}

fn is_this_file(p: &Path) -> bool {
    p.ends_with("bench/tests/workspace_policy.rs")
}

/// "Zero blind sleeps": agent code waits on events (AX notifications, frame
/// diffs, bus events), with at most a deadline. `sleep_until(deadline)` as
/// a timeout arm is fine; sleeping for a duration is not.
#[test]
fn no_blind_sleeps() {
    // The simulated desktop models how long a real app takes to react and
    // repaint: it is the world under test, not the agent.
    const ALLOWED: &[&str] = &["crates/bench/src/sim.rs"];
    let banned = [concat!("sleep", "("), concat!("park_", "timeout(")];
    let mut found = Vec::new();
    for f in all_rust_files() {
        if is_this_file(&f) || ALLOWED.contains(&rel(&f).as_str()) {
            continue;
        }
        let src = std::fs::read_to_string(&f).unwrap();
        for (n, line) in code_lines(&src) {
            if banned.iter().any(|b| line.contains(b)) {
                found.push(format!("{}:{n}: {}", rel(&f), line.trim()));
            }
        }
    }
    assert!(found.is_empty(), "blind sleeps:\n{}", found.join("\n"));
}

/// `unsafe` appears only in the macOS bridge's FFI module; every other
/// crate root forbids it.
#[test]
fn unsafe_code_lives_only_in_the_ffi_module() {
    const FFI: &str = "crates/platform-macos/src/ffi.rs";
    let mut problems = Vec::new();
    for krate in std::fs::read_dir(workspace().join("crates")).unwrap() {
        let dir = krate.unwrap().path();
        for root in ["src/lib.rs", "src/main.rs"] {
            let p = dir.join(root);
            let Ok(src) = std::fs::read_to_string(&p) else {
                continue;
            };
            let want = if dir.ends_with("platform-macos") {
                "#![deny(unsafe_code)]"
            } else {
                "#![forbid(unsafe_code)]"
            };
            if !src.contains(want) {
                problems.push(format!("{} lacks {want}", rel(&p)));
            }
        }
    }
    let keyword = concat!("unsafe", " ");
    for f in all_rust_files() {
        if is_this_file(&f) || rel(&f) == FFI {
            continue;
        }
        let src = std::fs::read_to_string(&f).unwrap();
        for (n, line) in code_lines(&src) {
            let l = line.trim_start();
            if (l.contains(keyword) || l.contains(concat!("unsafe", "{")))
                && !l.contains("unsafe_code")
                && !l.contains("unsafe_op_in_unsafe_fn")
            {
                problems.push(format!("{}:{n}: {}", rel(&f), l));
            }
        }
    }
    let ffi = std::fs::read_to_string(workspace().join(FFI)).unwrap();
    assert!(
        ffi.contains("#![allow(unsafe_code)]"),
        "the FFI module is the one place unsafe is allowed"
    );
    for (n, line) in code_lines(&ffi) {
        if line.contains(concat!("unsafe", " {")) {
            let prev = ffi.lines().take(n - 1).collect::<Vec<_>>();
            if !prev.iter().rev().take(4).any(|l| l.contains("SAFETY:")) {
                problems.push(format!("{FFI}:{n}: unsafe block without a SAFETY comment"));
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

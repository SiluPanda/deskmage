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

/// A path relative to the workspace, with `/` between its parts on every
/// OS, so it compares with the paths written in this file.
fn rel(p: &Path) -> String {
    p.strip_prefix(workspace())
        .unwrap()
        .to_string_lossy()
        .replace('\\', "/")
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

/// The modules that bind the operating systems' C and COM interfaces: the
/// only places `unsafe` may appear. Each allows it explicitly; its crate's
/// root denies it everywhere else, and every other crate forbids it.
const FFI_MODULES: &[&str] = &[
    "crates/platform-macos/src/ffi.rs",
    "crates/platform-win/src/ffi/a11y.rs",
    "crates/platform-win/src/ffi/audio.rs",
    "crates/platform-win/src/ffi/capture.rs",
    "crates/platform-win/src/ffi/com.rs",
    "crates/platform-win/src/ffi/cred.rs",
    "crates/platform-win/src/ffi/input.rs",
    "crates/platform-win/src/ffi/overlay.rs",
    "crates/platform-win/src/ffi/pipe.rs",
    "crates/platform-win/src/ffi/shell.rs",
    "crates/platform-win/src/ffi/system.rs",
];

/// `unsafe` appears only in the FFI modules, and every use there says why it
/// is sound: a `// SAFETY:` comment over each `unsafe` block and `unsafe
/// impl`, a `# Safety` section on each `unsafe fn`. (This reads the source,
/// so it holds for code built only on other OSes too.)
#[test]
fn unsafe_code_lives_only_in_ffi_modules_and_each_use_says_why() {
    let ffi_crates: Vec<&str> = FFI_MODULES
        .iter()
        .map(|m| m.split("/src/").next().unwrap())
        .collect();
    let mut problems = Vec::new();
    for krate in std::fs::read_dir(workspace().join("crates")).unwrap() {
        let dir = krate.unwrap().path();
        for root in ["src/lib.rs", "src/main.rs"] {
            let p = dir.join(root);
            let Ok(src) = std::fs::read_to_string(&p) else {
                continue;
            };
            let want = if ffi_crates.iter().any(|c| rel(&dir) == *c) {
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
        if is_this_file(&f) || FFI_MODULES.contains(&rel(&f).as_str()) {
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
    for module in FFI_MODULES {
        let src = std::fs::read_to_string(workspace().join(module)).unwrap();
        problems.extend(unjustified_unsafe(module, &src));
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// The `unsafe` uses in an FFI module's source that do not say why they
/// are sound (and the module itself, if it does not allow unsafe code).
fn unjustified_unsafe(module: &str, src: &str) -> Vec<String> {
    let mut problems = Vec::new();
    if !src.contains("#![allow(unsafe_code)]") {
        problems.push(format!(
            "{module}: an FFI module allows unsafe code explicitly"
        ));
    }
    let lines: Vec<&str> = src.lines().collect();
    let above = |n: usize, k: usize| lines[n.saturating_sub(k)..n].join("\n");
    for (n, line) in code_lines(src) {
        let i = n - 1;
        let here = lines[i];
        if line.contains(concat!("unsafe", " {")) || line.contains(concat!("unsafe", " impl")) {
            if !(here.contains("SAFETY:") || above(i, 4).contains("SAFETY:")) {
                problems.push(format!("{module}:{n}: `unsafe` without a SAFETY comment"));
            }
        } else if line.contains(concat!("unsafe", " fn"))
            && !line.contains(concat!("unsafe", " extern"))
            && !above(i, 12).contains("# Safety")
        {
            problems.push(format!(
                "{module}:{n}: `unsafe fn` without a # Safety section"
            ));
        }
    }
    problems
}

#[test]
fn the_safety_check_catches_an_unexplained_unsafe() {
    let good = "#![allow(unsafe_code)]\n\
                // SAFETY: the pointer is live for the call.\n\
                let x = unsafe { f(p) };\n\
                /// Reads it.\n///\n/// # Safety\n/// `p` is valid.\n\
                pub unsafe fn g(p: *const u8) {}\n\
                // SAFETY: only one thread uses it.\n\
                unsafe impl Send for T {}\n";
    assert_eq!(unjustified_unsafe("m.rs", good), Vec::<String>::new());
    let bad = "let x = unsafe { f(p) };\nunsafe impl Send for T {}\npub unsafe fn g() {}\n";
    let found = unjustified_unsafe("m.rs", bad);
    assert_eq!(found.len(), 4, "{found:#?}");
}

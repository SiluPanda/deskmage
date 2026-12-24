//! The packaging scripts' check that a binary names no path of the machine
//! that built it (`scripts/check-build-paths.sh`), run on fake binaries:
//! no build is needed. The Windows script's checks run in CI
//! (`scripts/test-sign-hook.ps1`).

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// The checkout, as the scripts see it (`cd … && pwd`: no symlinks).
fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .canonicalize()
        .unwrap()
}

/// Runs a script with bash, the variables it reads for paths set only as
/// given.
fn run(script: &Path, args: &[&Path], vars: &[(&str, &Path)]) -> Output {
    let mut c = Command::new("bash");
    c.arg(script).args(args);
    for k in ["HOME", "CARGO_HOME", "RUSTUP_HOME", "DESKMAGE_BIN"] {
        c.env_remove(k);
    }
    for (k, v) in vars {
        c.env(k, v);
    }
    c.output().unwrap()
}

fn said(o: &Output) -> String {
    format!(
        "{}\nstdout:\n{}\nstderr:\n{}",
        o.status,
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// A file of binary bytes that holds `text` among strings every Rust
/// binary has, the standard library's remapped paths among them.
fn binary(dir: &Path, name: &str, text: &str) -> PathBuf {
    let p = dir.join(name);
    let mut bytes = vec![0x7f, b'E', b'L', b'F', 2, 1, 1, 0, 0, 0xff];
    bytes.extend_from_slice(b"called `Option::unwrap()` on a `None` value");
    bytes.extend_from_slice(text.as_bytes());
    bytes.extend_from_slice(b"\0/rustc/0123456789abcdef/library/core/src/fmt/mod.rs\0\x01\x02");
    std::fs::write(&p, bytes).unwrap();
    p
}

#[test]
fn a_binary_that_names_a_path_of_this_machine_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, cargo, rustup) = (
        tmp.path().join("home"),
        tmp.path().join("cargo"),
        tmp.path().join("rustup"),
    );
    let root = workspace();
    let check = root.join("scripts/check-build-paths.sh");
    let all: [(&str, &Path); 3] = [
        ("HOME", &home),
        ("CARGO_HOME", &cargo),
        ("RUSTUP_HOME", &rustup),
    ];
    let leaks = [
        // The home folder.
        format!("{}/src/deskmage/crates/cli/src/main.rs", home.display()),
        // Cargo's and rustup's, outside the home folder (a container's).
        format!(
            "{}/registry/src/index.crates.io-0/aws-lc-sys-0.1.0/aws-lc/crypto/mem.c",
            cargo.display()
        ),
        format!(
            "{}/toolchains/stable/lib/rustlib/src/rust/library/std/src/lib.rs",
            rustup.display()
        ),
        // The checkout, outside the home folder: its sources and its builds.
        format!("{}/crates/cli/src/main.rs", root.display()),
        format!(
            "{}/target/package/cargo/release/build/x-0/out/y.rs",
            root.display()
        ),
    ];
    for (i, leak) in leaks.iter().enumerate() {
        let bin = binary(tmp.path(), &format!("leaky-{i}"), leak);
        let out = run(&check, &[&bin], &all);
        assert_eq!(out.status.code(), Some(1), "{leak}: {}", said(&out));
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(leak.as_str()),
            "the check names what it found: {}",
            said(&out)
        );
    }

    // The same paths remapped, as the scripts build them, and paths that only
    // begin like one: nothing to refuse.
    let clean = binary(
        tmp.path(),
        "clean",
        &format!(
            "/home/src/x.rs\0/cargo/registry/src/y.rs\0/rustup/toolchains/z\0\
             /deskmage/crates/cli/src/main.rs\0{}2/notes\0{}-old/x",
            home.display(),
            root.display()
        ),
    );
    let out = run(&check, &[&clean], &all);
    assert!(out.status.success(), "{}", said(&out));
    // A home of / is no folder to look for: not a match in every binary.
    let out = run(&check, &[&clean], &[("HOME", Path::new("/"))]);
    assert!(out.status.success(), "{}", said(&out));
    // And it needs a binary.
    let out = run(&check, &[], &all);
    assert_eq!(out.status.code(), Some(2), "{}", said(&out));
}

/// A checkout of the Linux packaging script and what it packs, in `dir`.
fn linux_checkout(dir: &Path) -> PathBuf {
    let root = workspace();
    std::fs::create_dir_all(dir.join("scripts")).unwrap();
    for f in [
        "scripts/package-linux.sh",
        "scripts/check-build-paths.sh",
        "scripts/deskmage.svg",
        "LICENSE-MIT",
        "LICENSE-APACHE",
        "THIRD-PARTY-NOTICES.md",
    ] {
        std::fs::copy(root.join(f), dir.join(f)).unwrap();
    }
    std::fs::write(
        dir.join("Cargo.toml"),
        "[workspace.package]\nversion = \"9.9.9\"\n",
    )
    .unwrap();
    dir.join("scripts/package-linux.sh")
}

/// A "deskmage" that says it is version 9.9.9, notes that it ran, and
/// holds `text`.
fn fake_deskmage(dir: &Path, ran: &Path, text: &str) -> PathBuf {
    let p = dir.join("deskmage");
    std::fs::write(
        &p,
        format!(
            "#!/bin/sh\n: > '{}'\ncase \"$1\" in\nversion) echo 'deskmage 9.9.9 (fake)' ;;\n\
             doctor) echo '{{\"version\": \"9.9.9\"}}' ;;\nesac\n# {text}\n",
            ran.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

#[test]
fn a_given_binary_is_checked_for_build_paths_before_it_is_packaged() {
    for leak in ["home", "checkout", "none"] {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let script = linux_checkout(&repo);
        let ran = tmp.path().join("ran");
        let text = match leak {
            "home" => format!("{}/src/deskmage/crates/cli/src/main.rs", home.display()),
            "checkout" => format!("{}/crates/cli/src/main.rs", repo.display()),
            _ => "/deskmage/crates/cli/src/main.rs".to_string(),
        };
        let bin = fake_deskmage(tmp.path(), &ran, &text);
        let out = run(&script, &[], &[("HOME", &home), ("DESKMAGE_BIN", &bin)]);
        let package = repo.join("target/package");
        let tarballs = std::fs::read_dir(&package)
            .map(|d| {
                d.filter_map(Result::ok)
                    .filter(|e| e.file_name().to_string_lossy().ends_with(".tar.gz"))
                    .count()
            })
            .unwrap_or(0);
        if leak == "none" {
            assert!(out.status.success(), "{}", said(&out));
            assert!(ran.exists(), "the binary was run before it was packaged");
            assert_eq!(tarballs, 1, "{}", said(&out));
        } else {
            assert!(!out.status.success(), "{leak}: {}", said(&out));
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(
                err.contains("build-machine paths") && err.contains(text.as_str()),
                "{leak}: {}",
                said(&out)
            );
            assert!(
                !ran.exists(),
                "{leak}: a binary that names a build path was run"
            );
            assert_eq!(tarballs, 0, "{leak}: {}", said(&out));
        }
    }
}

/// A release says the oldest glibc it runs on, so a binary that cannot
/// show what it needs is not packaged as one.
#[test]
fn a_glibc_limit_refuses_a_binary_that_cannot_be_read() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let script = linux_checkout(&repo);
    let bin = fake_deskmage(
        tmp.path(),
        &tmp.path().join("ran"),
        "a script, not a program",
    );
    let limit = PathBuf::from("2.35");
    let out = run(
        &script,
        &[],
        &[
            ("HOME", &home),
            ("DESKMAGE_BIN", &bin),
            ("DESKMAGE_MAX_GLIBC", &limit),
        ],
    );
    assert!(!out.status.success(), "{}", said(&out));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("could not read which glibc"), "{}", said(&out));
}

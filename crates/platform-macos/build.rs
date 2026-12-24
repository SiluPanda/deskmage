//! Compiles `swift/*.swift` into a static library with `swiftc` and links it,
//! and builds the `DeskmageFixture.app` test app (`fixture/`), whose path is
//! exported to the crate as `DESKMAGE_FIXTURE_APP`.
//!
//! Only the Command Line Tools are needed (no Xcode project, no SwiftPM).
//! The Swift runtime comes from the OS (`/usr/lib/swift`), as it has since
//! macOS 10.14.4, so nothing is bundled. On other targets this does nothing
//! and the crate compiles to an empty library.

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=swift");
    println!("cargo:rerun-if-changed=fixture");
    println!("cargo:rerun-if-env-changed=SWIFTC");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        Ok("x86_64") => "x86_64",
        other => panic!("unsupported macOS architecture {other:?}"),
    };
    // Keep in step with .cargo/config.toml (MACOSX_DEPLOYMENT_TARGET).
    let target = format!("{arch}-apple-macosx14.0");
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let swiftc = env::var("SWIFTC")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(xcrun(&["--find", "swiftc"])));
    let sdk = xcrun(&["--show-sdk-path"]);

    let mut sources: Vec<PathBuf> = std::fs::read_dir("swift")
        .expect("swift/ sources")
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "swift"))
        .collect();
    sources.sort();
    for s in &sources {
        println!("cargo:rerun-if-changed={}", s.display());
    }

    let lib = out.join("libdeskmage_bridge.a");
    let release = env::var("PROFILE").as_deref() == Ok("release");
    let mut cmd = Command::new(&swiftc);
    cmd.args([
        "-emit-library",
        "-static",
        "-parse-as-library",
        "-module-name",
        "DeskmageBridge",
        "-swift-version",
        "6",
    ])
    .args(["-target", &target, "-sdk", &sdk])
    .args(if release {
        &["-O", "-whole-module-optimization"][..]
    } else {
        &["-Onone", "-g"][..]
    })
    .arg("-module-cache-path")
    .arg(out.join("module-cache"))
    .arg("-o")
    .arg(&lib)
    .args(&sources);
    if release {
        // Release binaries do not carry where they were built (the
        // builder's home directory): source paths read /deskmage/….
        let crate_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
        if let Some(root) = crate_dir.parent().and_then(|p| p.parent()) {
            cmd.arg("-file-prefix-map")
                .arg(format!("{}=/deskmage", root.display()));
        }
    }
    let status = cmd
        .status()
        .unwrap_or_else(|e| panic!("running {}: {e}", swiftc.display()));
    assert!(status.success(), "swiftc failed ({status})");

    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=deskmage_bridge");
    // The Swift runtime's link stubs (the libraries themselves live in the OS)…
    println!("cargo:rustc-link-search=native={sdk}/usr/lib/swift");
    // …and the toolchain's static back-deployment shims.
    let toolchain = swiftc
        .parent()
        .and_then(Path::parent)
        .expect("toolchain root");
    println!(
        "cargo:rustc-link-search=native={}",
        toolchain.join("lib/swift/macosx").display()
    );
    for fw in [
        "ApplicationServices",
        "AVFoundation",
        "AudioToolbox",
        "CoreAudio",
        "CoreGraphics",
        "CoreMedia",
        "CoreVideo",
        "Foundation",
        "AppKit",
        "Carbon",
        "LocalAuthentication",
        "QuartzCore",
        "ScreenCaptureKit",
        "Security",
        "Speech",
        "Vision",
    ] {
        println!("cargo:rustc-link-lib=framework={fw}");
    }

    build_fixture(&swiftc, &sdk, &target, &out);
}

/// The fixture app the macOS tests and real-device benchmarks drive, so
/// they never touch the user's own apps.
fn build_fixture(swiftc: &Path, sdk: &str, target: &str, out: &Path) {
    let app = out.join("DeskmageFixture.app");
    let contents = app.join("Contents");
    let bin_dir = contents.join("MacOS");
    std::fs::create_dir_all(&bin_dir).expect("fixture bundle directory");
    let status = Command::new(swiftc)
        .args(["-swift-version", "6", "-O", "-target", target, "-sdk", sdk])
        .arg("-module-cache-path")
        .arg(out.join("module-cache"))
        .arg("-o")
        .arg(bin_dir.join("DeskmageFixture"))
        .arg("fixture/DeskmageFixture.swift")
        .status()
        .unwrap_or_else(|e| panic!("running {}: {e}", swiftc.display()));
    assert!(
        status.success(),
        "building DeskmageFixture failed ({status})"
    );
    std::fs::write(
        contents.join("Info.plist"),
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>dev.deskmage.fixture</string>
  <key>CFBundleName</key><string>DeskmageFixture</string>
  <key>CFBundleExecutable</key><string>DeskmageFixture</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleVersion</key><string>1</string>
  <key>CFBundleShortVersionString</key><string>1.0</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
"#,
    )
    .expect("fixture Info.plist");
    println!("cargo:rustc-env=DESKMAGE_FIXTURE_APP={}", app.display());
}

fn xcrun(args: &[&str]) -> String {
    let out = Command::new("xcrun")
        .args(args)
        .output()
        .expect("xcrun (install the Command Line Tools: xcode-select --install)");
    assert!(out.status.success(), "xcrun {args:?} failed");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

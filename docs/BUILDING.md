# Building deskmage

From source, as packages, and how the checks run.

## From source

Every OS needs Rust 1.94.1 or later ([rustup](https://rustup.rs)) and a C compiler, for
the TLS library (aws-lc):

| OS | also needed | package it | install it |
|---|---|---|---|
| macOS 14 or later, Apple Silicon | the Swift 6.3 toolchain. The Command Line Tools are enough; Xcode is not needed. | `scripts/package-macos.sh`: `Deskmage.app` and a disk image | open the disk image and drag Deskmage to Applications |
| Linux, X11 or Wayland | nothing to link: no `-dev` packages, no `cmake` | `scripts/package-linux.sh`: a tarball, and an AppImage if `appimagetool` is installed | `tar -xzf deskmage-*-linux-*.tar.gz -C ~/.local --strip-components=1` |
| Windows 10 1809 or later | the MSVC build tools (Visual Studio Build Tools, C++ workload), and NASM unless `AWS_LC_SYS_PREBUILT_NASM=1` is set (the script sets it) | `scripts\package-windows.ps1`: a zip | unzip it, and put its folder on your `PATH` |

The Linux tarball installs `~/.local/bin/deskmage`, its icon, and an app-launcher entry
that starts the daemon in a terminal (its other action runs the demo).

## Packaging

Each script builds with locked dependencies, in its own target directory. Each refuses to
package a binary that holds a path from the build machine, and checks that the binary
runs and reports its version.

### macOS

```sh
scripts/package-macos.sh
```

This builds `target/package/Deskmage.app` and `Deskmage-<version>.dmg`.

- **The app.** A menu-bar app (bundle ID `dev.deskmage.app`). Opened with no
  arguments it starts the daemon. If a permission is missing, it shows a window that leads
  to each switch in System Settings, and starts anew once they are on. Its executable is
  also the CLI: `Deskmage.app/Contents/MacOS/Deskmage doctor`.
- **Signing.** Without settings the build is signed ad-hoc: it runs on the Mac that
  built it, and Gatekeeper refuses it anywhere else.
  - Set `DEVELOPER_ID` and `NOTARY_PROFILE` to sign with Developer ID, notarize and
    staple.
  - Set `CODESIGN_IDENTITY` to a local code-signing certificate to keep macOS
    privacy grants across rebuilds.

  The script's header explains each setting.

### Linux

```sh
scripts/package-linux.sh
```

This builds `target/package/deskmage-<version>-linux-<arch>.tar.gz`, laid out like a
prefix:

- `bin/deskmage`;
- a desktop entry and an icon, under `share/`;
- the licences, under `share/doc/deskmage/`.

With `appimagetool` installed (or named by `APPIMAGETOOL`), it also makes an AppImage
that is the `deskmage` command: `./Deskmage-<version>-x86_64.AppImage demo`. The script
never downloads anything.

### Windows

```powershell
scripts\package-windows.ps1
```

This builds `target\package\deskmage-<version>-windows-<arch>.zip`, holding
`deskmage.exe` and the licences.

- **Signing.** Set `DESKMAGE_SIGN` to a command that signs one file, with `{file}` where
  its path goes, for example a `signtool sign` line. The script checks the signature
  afterwards. Unsigned, the zip makes SmartScreen warn on first run.
- **Paths.** C code (aws-lc) records the paths of its own source files, and MSVC, unlike
  gcc and clang, cannot rewrite them. Keep the crates outside your user folder
  (`$env:CARGO_HOME = 'C:\cargo'`), or the script stops and says why. CI does the same.

## Development

```sh
cargo test --workspace
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo fmt --all --check
scripts/xcheck.sh x86_64-unknown-linux-gnu   # type-check and lint for another OS
scripts/xcheck.sh x86_64-pc-windows-msvc
```

[CI](../.github/workflows/ci.yml) runs the first three on macOS, Linux and Windows, then
packages for each. A hosted Mac runner is a shared virtual Mac with no speaker, so there
the macOS desktop tests (a real window, real input, the speaker) print `skipped`. Set
`DESKMAGE_SKIP_DESKTOP_TESTS` to a reason to skip them the same way anywhere. Where `CI`
is set, as on every hosted runner, the browser form test still fills the form twelve times
and checks each, but leaves its 300 ms budget to a real machine: a shared virtual machine
stalls for hundreds of milliseconds at a time.

[Live](../.github/workflows/live.yml) carries out real requests in real apps with the
local model, on GitHub's own Macs and Windows machines: start it by hand, or push a branch
called `live/...`. It is no test that has to pass. Its summary shows which requests ended
as asked, and its artifacts hold each request's log and pictures of the screen. The scripts
behind it, `scripts/live-macos.sh` and `scripts/live-windows.ps1`, use the desktop they run
on, so they refuse to run anywhere but in CI.

`crates/bench/tests/workspace_policy.rs` enforces two project rules:

- **No blind sleeps.** No `sleep(` anywhere outside the simulator. A deadline raced
  against an event (`sleep_until` in a `select!`) is allowed.
- **`unsafe` is confined.** It may appear only in the FFI modules: the macOS backend's
  `ffi.rs` and the Windows backend's `ffi/` modules. Every block there needs a `SAFETY:`
  comment, and every `unsafe fn` a `# Safety` section.

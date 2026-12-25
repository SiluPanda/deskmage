# Contributing to deskmage

Thanks for helping make `deskmage` faster, safer, and genuinely cross-platform!

## Getting started

You need **Rust 1.94.1+** ([rustup](https://rustup.rs)) and a C compiler (for `aws-lc` TLS). On macOS, the Swift 6.3 Command Line Tools are enough (Xcode is not required).

```sh
git clone https://github.com/SiluPanda/deskmage.git
cd deskmage

# Run the zero-key, zero-permission interactive showcase
cargo run -p deskmage-cli --bin deskmage -- demo

# Run the full test suite and linters
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
```

[docs/INTERNALS.md](docs/INTERNALS.md) says what each crate does, and
[docs/BUILDING.md](docs/BUILDING.md) how to package.

On macOS, you can skip real-desktop tests (Accessibility, Screen Recording, speaker) on headless machines:

```sh
DESKMAGE_SKIP_DESKTOP_TESTS="headless" cargo test --workspace
```

### Cross-checking Linux & Windows from another OS

Before opening a PR that touches core crates or platform traits, verify Linux and Windows compilation without leaving your machine:

```sh
rustup target add x86_64-unknown-linux-gnu x86_64-pc-windows-msvc
scripts/xcheck.sh x86_64-unknown-linux-gnu
scripts/xcheck.sh x86_64-pc-windows-msvc
```

## Non-negotiable engineering rules

These are enforced automatically in `crates/bench/tests/workspace_policy.rs`:

1. **No blind sleeps.** Do not call `sleep(` outside the simulator. Wait on OS accessibility events, DevTools events, or GPU/frame-diff settle conditions (racing an event against a deadline with `sleep_until` in `tokio::select!` is allowed).
2. **`unsafe` is strictly confined.** All crates forbid `unsafe_code` except explicit OS-FFI modules (`crates/platform-macos/src/ffi.rs` and `crates/platform-win/src/ffi/*.rs`). Every `unsafe` block requires a `// SAFETY:` comment, and every `unsafe fn` requires a `# Safety` doc section.
3. **Code-enforced safety & privacy.** Never weaken the Risk Firewall (`Green` / `Yellow` / `Red`), `SecureFieldMask` pixel redaction, `Secret` memory zeroization, or `Esc×2` synchronous modifier release.
4. **Honest benchmarks.** Never hand-edit generated benchmark numbers in `BENCHMARKS.md`; regenerate them with `cargo run --release -p deskmage-bench -- --update-benchmarks-md BENCHMARKS.md` (and `--device` on macOS).
5. **No unprompted downloads or live-profile interference.** Tests must never attach to a user's live signed-in browser profile, prompt Keychain/Credential Manager, open the microphone by default, or download model weights automatically.

## High-impact areas for contributions

- **Live Linux validation:** testing `deskmage-platform-linux` on GNOME, KDE, Hyprland, and Xorg (see [PLATFORMS.md](PLATFORMS.md)).
- **Live Windows validation:** testing `deskmage-platform-win` on Windows 10/11 across Win32, WPF, WinUI, and Chromium apps. So far it has run on Windows 11 and Windows Server 2025, on GitHub's virtual machines (see [PLATFORMS.md](PLATFORMS.md)).
- **Learned VAD & local word-timed ASR plugins:** implementing `SpeechDetector` (e.g., Silero VAD) or local streaming ASR with word timings for `Pause::Quick`.
- **Native Wayland layer-shell overlay & Windows AppContainer shell sandbox.**

## Pull requests

- Keep PRs focused and commit history readable.
- Add tests for new behavior and bug fixes (property tests or deterministic protocol fakes where possible).
- Run `cargo fmt --all`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, and `cargo test --workspace` before submitting.
- All contributions are dual-licensed under `MIT OR Apache-2.0`.

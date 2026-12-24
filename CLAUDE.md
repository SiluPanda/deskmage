# CLAUDE.md — Engineering Guide for `deskmage`

Read `README.md`, `docs/INTERNALS.md`, `PLAN.md`, `PROTOCOL.md`, and `PLATFORMS.md` before designing or modifying core behavior.

## Architecture Overview
- **Single Rust workspace + thin macOS Swift 6.3 bridge:** 9 crates (`deskmage-core`, `deskmage-brain`, `deskmage-cdp`, `deskmage-mcp`, `deskmage-bench`, `deskmage-cli`, `deskmage-platform-macos`, `deskmage-platform-linux`, `deskmage-platform-win`). Dual-licensed `MIT OR Apache-2.0`. No Python, no Electron.
- **Cross-OS platform traits (`crates/core/src/platform.rs`):** `PlatformCapture`, `PlatformAccessibility`, `PlatformInput`, `PlatformAudio`, `PlatformOverlay`, and `SecretStore`.
- **5-Tier Cascade:** Tier 0 instant grammar & shadow tools (`cap-std` + OS sandbox) & compiled playbooks → Tier 1 semantic AX + Chromium CDP → Tier 2 local VLA grounder (`&MaskedFrame` only) & on-device OCR → Tier 3 1-pass calibrated decision gate → Tier 4 full-duplex live voice / streaming planners + budgeted Advisor escalation.

## Non-Negotiable Quality & Safety Rules
Enforced automatically in `crates/bench/tests/workspace_policy.rs`:
- **Zero blind sleeps:** Never call `sleep(` outside `crates/bench/src/sim.rs`. Wait on OS accessibility events, DevTools events, or frame-diff settle conditions (`sleep_until` in `tokio::select!` against an event is allowed).
- **`unsafe` strictly confined to FFI modules:** Every crate uses `#![forbid(unsafe_code)]` except `deskmage-platform-macos` (`src/ffi.rs`) and `deskmage-platform-win` (`src/ffi/*.rs`). Every `unsafe` block requires a `// SAFETY:` comment, and every `unsafe fn` requires a `# Safety` section.
- **Code-enforced safety only:** The Risk Firewall (`Green` / `Yellow` / `Red`), `SecureFieldMask` (`RawFrame` → `MaskedFrame`), zeroized `Secret`, physical-only review-card clicks, and synchronous `Esc×2` modifier release are enforced in Rust/Swift code—never left to model prompts.
- **Snapshot-bound element tokens:** Every AX/CDP element ref is bound to a monotonic snapshot generation (`s<gen>:<idx>`) with explicit staleness rejection.
- **Honest benchmarks:** Never edit generated tables in `BENCHMARKS.md` by hand; regenerate via `cargo run --release -p deskmage-bench -- --update-benchmarks-md BENCHMARKS.md` (and `--device` on macOS).
- **Safe tests:** Never attach automated CDP tests to a user's signed-in Chrome profile (always spawn a disposable headless profile), never prompt OS keychains, and never auto-download model weights.

## Verification Commands
```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo clippy -p deskmage-bench --lib --no-default-features -- -D warnings
cargo test --workspace
scripts/xcheck.sh x86_64-unknown-linux-gnu
scripts/xcheck.sh x86_64-pc-windows-msvc
```

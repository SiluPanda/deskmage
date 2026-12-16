# CLAUDE.md — Engineering Spec for `opendive`

Read `PLAN.md` in full before designing or writing code.

## Resolved Product & Architecture Decisions
1. **Project Name & License:** **`opendive`** — workspace crates `opendive-*` (`opendive-core`, `opendive-platform-macos`, `opendive-platform-win`, `opendive-platform-linux`, `opendive-cdp`, `opendive-brain`, `opendive-mcp`, `opendive-bench`, `opendive-cli`), binary name `opendive`, macOS app `OpenDive.app` (bundle ID `dev.opendive.app`). Dual-licensed `MIT OR Apache-2.0`.
2. **Platform Strategy:** **macOS-first (Apple Silicon, macOS 14+ / 26.0)** for Phases 0–3, built behind clean cross-OS Rust traits (`PlatformCapture`, `PlatformAccessibility`, `PlatformInput`, `PlatformAudio`, `PlatformOverlay`) so Windows (`DXGI` + `UIA`) and Linux (`PipeWire` + `AT-SPI2`) plug into `crates/platform-win` and `crates/platform-linux` in Phase 4 without touching core crates.
3. **Zero Runtime Bloat:** Single compiled **Rust** workspace + thin native **Swift 6.3** macOS bridge (for `ScreenCaptureKit`, `AXUIElement`, `CGEvent`/`CGEventTap`, Apple `Vision` OCR, `AVAudioEngine` `VoiceProcessingIO` AEC, and click-through `NSWindow` 120 fps overlay). **No Python `.venv`, no Electron.**
4. **Browser Fast-Path:** Native Chromium DevTools Protocol client (`crates/cdp`) targeting an existing opt-in Chromium/Chrome/Arc debugging endpoint for semantic DOM/a11y queries, element refs, and background web actions.
5. **Local Toolchain Note:** Apple Swift 6.3.3 (`arm64-apple-macosx26.0`), `git`, `uv`, Node 22, and Homebrew are pre-installed. If `cargo`/`rustc` are not on PATH, install stable Rust cleanly via `rustup` (non-interactive) and ensure `~/.cargo/bin` is on PATH.

## Non-Negotiable Quality Bar
- **No hollow stubs claiming completion:** Every crate, trait method, safety check, benchmark, and protocol state transition you mark complete must actually compile, execute real logic, and pass automated tests.
- **Code-enforced safety only:** The Risk Firewall (`Tier Green / Yellow / Red`), `SecureFieldMask` privacy redaction, and `CGEventTap` physical mouse yield + double-`Esc` instant abort (releasing all held modifier keys) must be enforced in deterministic Rust/Swift code, never left to LLM prompts.
- **Snapshot-bound element tokens:** Every AX/CDP element reference is tied to a monotonic snapshot generation (`s<gen>:<idx>`) with explicit staleness rejection—never blindly click stale coordinates or shifted elements.
- **Zero blind sleeps:** Event-driven `wait_for` / `expect` synchronization (AX notifications, CDP events, GPU frame-diff settle).
- **Measurable speed from Day 1:** Ship and run the 6-clock offline benchmark harness (`crates/bench`) and record reproducible latency tables (`endpoint`, `feedback`, `pointer`, `action`, `ui_settled`, `done`) in `BENCHMARKS.md`.
- **Clean git hygiene:** Commit logical milestones with passing `cargo test` and `cargo clippy --all-targets`.

## Execution Discipline
- Work systematically **Phase 0 → Phase 1 → Phase 2 → Phase 3** as laid out in `PLAN.md`.
- Keep changes scoped to this repository (`/Users/silupanda/.gemini/antigravity/scratch/skydive-oss`).
- Do **not** touch user personal files outside this workspace, never exfiltrate credentials/keys, and never trigger purchases or external messages.
- Whenever a genuine architectural ambiguity or OS permission/environment blocker arises, state it clearly and pause for supervisor guidance.

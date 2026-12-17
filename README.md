# opendive

A fast, local, open-source runtime for agents that use your Mac.

An agent (a voice assistant, an LLM planner, an MCP client) asks opendive what is on
screen and gets a compact list of elements, each with a token like `s12:4`. It then
sends a micro-batch of actions:

- focus the search field;
- type;
- press Return;
- wait until the UI reacts.

opendive resolves every target against live state and classifies every step with a
deterministic risk firewall. It runs the whole batch without a model round trip per
step, reporting each step as it finishes.

It is a single Rust workspace plus a thin Swift bridge for the macOS APIs. There is no
Python and no Electron.

> **Status: Phase 1 of 4, in progress.** The engine, protocol and safety layer run
> against a simulated desktop and, crate by crate, against the real Mac and a real
> Chrome. The native pieces each pass tests against `OpenDiveFixture`, a native test
> app, or a disposable headless Chrome:
>
> - accessibility and input;
> - capture with secure-field masking;
> - OCR;
> - the overlay and its review card;
> - the DevTools backend.
>
> `opendive daemon` runs them together on this Mac, with the menu-bar item, the
> ⌃⌥Space command bar and the Esc×2 kill switch. Packaging (`OpenDive.app`, a DMG) and
> the real-device benchmark table finish the phase. See [PLAN.md](PLAN.md) for the
> roadmap.

## What works today

| crate | state |
|---|---|
| `opendive-core` | **Phase 0 complete.** Everything that decides or acts on the screen: the protocol v1.0 state machine, the micro-batch runner and the safety layer. See [Inside opendive-core](#inside-opendive-core). |
| `opendive-bench` | **Phase 0 complete.** A deterministic simulated desktop and synthetic audio. It runs the 6-clock benchmark that writes [BENCHMARKS.md](BENCHMARKS.md). |
| `opendive-cli` | **Working.** The `opendive` binary: `doctor`, `check`, `firewall`, `run`, `daemon`, and `mcp`, an MCP server in front of the daemon. `daemon` and `run` drive this Mac (or, with `--sim`, the simulated desktop). |
| `opendive-brain` | **Tier 0 and skills done; the planner is Phase 2.** Three parts. A streaming plan parser that runs each action the moment its JSON object closes; it is chunking-invariant (property-tested). The Tier 0 grammar, which turns 33 kinds of command ("scroll down a lot", "new tab", "open github.com", "press command shift t") into actions in microseconds, with no model call. It also tells a partial transcript whether to keep listening. A [SKILL.md](https://agentskills.io/specification) loader with progressive disclosure, which never reads outside a skill's directory. |
| `opendive-platform-macos` | **Phase 1, tested on real macOS.** The Swift 6.3 bridge. Accessibility snapshots and semantic actions. Input scoped to one app and tagged as synthetic. The event-tap kill switch and mouse yield. ScreenCaptureKit capture that blacks out secure fields before the pixels leave it. Vision OCR. The click-through overlay with its review card. |
| `opendive-cdp` | **Phase 1, tested on Chrome 159.** A live DevTools client and page backend: accessibility snapshots, hit-tested trusted clicks, and text input. A browser-wide backend follows the tab the user is looking at; its refs name their tab, and a tab switch voids them. It attaches only to a validated loopback endpoint the user turned on, or to a disposable headless Chrome that it launches with a temporary profile. |
| `opendive-mcp` | **Phase 1.** An MCP server and client over stdio, speaking the current revision (2026-07-28) and the 2025 revisions, with cancellation and progress. |
| `opendive-platform-win`, `opendive-platform-linux` | **Placeholders for Phase 4.** Every capability reports `Unsupported`; none pretends to work. |

### Inside `opendive-core`

**Protocol and execution**

- The protocol v1.0 state machine.
- Snapshot-bound element tokens (`s<gen>:<idx>`) with staleness rejection.
- The micro-batch runner.
- Event-driven `wait_for` / `expect`, with no blind sleeps.

**Safety**

- The Green / Yellow / Red risk firewall, including shell-command analysis for
  terminals.
- `SecureFieldMask` privacy masking.
- The Esc×2 kill switch and the physical-mouse yield.

**Perception and telemetry**

- Busy-region-aware frame diffing.
- A noise-robust speech endpointer.
- 6-clock telemetry.

## Quick start

You need:

- macOS 14 or later;
- Rust 1.94.1 or later (the official Anthropic SDK needs it);
- the Swift 6.3 toolchain. The Command Line Tools are enough; Xcode is not needed.

```sh
cargo build --release
./target/release/opendive doctor                 # permissions, displays, browsers
echo '[{"op":"press","target":{"label":"New Note"}}]' \
  | ./target/release/opendive run --sim          # run a batch on the simulated desktop
./target/release/opendive firewall '{"op":"key","combo":"Return"}' \
  --app com.apple.Terminal --terminal-line 'rm -rf ~'   # → RED
./target/release/opendive daemon                 # drive this Mac (⌃⌥Space: command bar)
./target/release/opendive daemon --sim --socket /path/to/private-dir/d.sock
```

`opendive daemon` needs Accessibility, Input Monitoring (for the kill switch, which it
does not run without) and Screen Recording (`--no-capture` runs without it, minus
frame-diff waits). macOS grants these to the app that starts opendive, such as your
terminal. `opendive doctor` shows what is missing. To include a Chromium browser's
pages, turn on its remote debugging and pass `--cdp auto` or `--cdp <user-data-dir>`.
opendive never turns debugging on itself.

The daemon speaks newline-delimited JSON over a Unix socket that only your user can
reach. [PROTOCOL.md](PROTOCOL.md) documents every message.

### From an MCP client

`opendive mcp` serves [MCP](https://modelcontextprotocol.io) on stdio. Register it with
your client like this:

```json
{ "mcpServers": { "opendive": { "command": "/path/to/opendive", "args": ["mcp"] } } }
```

It offers three tools:

- `observe`: the screen as elements with refs;
- `run_batch`: 1–64 actions, with progress per step;
- `guide_highlight`: point at something without acting.

The tools forward to the running daemon, so an agent's actions meet the same firewall
as yours. A Red action waits for a human to approve it on screen, and the agent has no
way to approve it. Cancelling a call aborts its batch.

## Safety is code, not a prompt

Everything below is enforced in Rust, and each guarantee has tests that fail if it
breaks.

**Firewall and human approval**

- **Every step is classified before it runs.** The Risk Firewall marks each step Green,
  Yellow or Red, using:
  - the action;
  - the target element;
  - the app;
  - the URL;
  - for terminals, the command line a Return would execute.
- **Red steps need a human.** They wait for approval through the daemon's own
  confirmation gate.
- **An agent cannot approve its own Red steps.** The protocol has no approve message.
- **Look-alike labels are caught.** Labels are Unicode-normalised (NFKD) before
  matching, so tricks like `Sénd` are still recognised.

**Acting on the right thing**

- **Targets must still be what the agent saw.** An element token from an old snapshot,
  or an element that moved or changed, is rejected.
- **No clicking from memory.** opendive never clicks a coordinate it remembered.

**Privacy**

- **Secure field values never leave the snapshot.** Snapshots omit the values of
  password and other secure fields.
- **Pixels are masked by the type system.** Frames can only leave the capture layer
  after `SecureFieldMask` has blacked out secure fields.

**Human override**

- **Esc×2 is an instant kill switch.** Pressing Esc twice stops the running batch and
  releases every held key and mouse button before the handler returns. The offline
  benchmark measures p90 32 µs against the 5 ms gate. Input then stays fused until a
  human re-arms opendive.
- **The human always wins the mouse.** Moving the physical mouse while the agent is
  driving makes it let go and pause.

## Benchmarks

[BENCHMARKS.md](BENCHMARKS.md) is generated by the harness, not written by hand.

```sh
cargo run --release -p opendive-bench -- --update-benchmarks-md BENCHMARKS.md
```

It records six clocks per turn:

- `endpoint`
- `feedback`
- `pointer`
- `action`
- `ui_settled`
- `done`

They are measured under several scenarios: a quiet screen, an animated banner, fan
noise, a cough, and a mid-sentence pause. These numbers come from the simulator, with
modelled platform latencies and synthetic audio.

`--device` measures the real backends on a Mac instead. It acts only on
`OpenDiveFixture` and a disposable headless Chrome:

```sh
cargo run --release -p opendive-bench -- --device --update-benchmarks-md BENCHMARKS.md
```

On an M4 with a 60 Hz display:

| measurement | p90 |
|---|---:|
| semantic click (AXPress, the whole batch) | 13 ms |
| two-step browser form over DevTools, one batch | 29 ms |
| kill switch: second Esc → held keys released | 0.21 ms |
| screenshot with secure fields blacked out | 58 ms |
| overlay work per frame (p95) | 0.12 ms |

BENCHMARKS.md has the full tables.

## Building the app

```sh
scripts/package-macos.sh
```

This builds `target/package/OpenDive.app` and `OpenDive-<version>.dmg`.

- **The app.** A menu-bar app (bundle ID `dev.opendive.app`). Opened with no
  arguments it starts the daemon. On first launch it asks macOS for the permissions it
  is missing, then says where to turn them on. Its executable is also the CLI:
  `OpenDive.app/Contents/MacOS/OpenDive doctor`.
- **Signing.** Without settings the build is signed ad-hoc: it runs on the Mac that
  built it, and Gatekeeper refuses it anywhere else.
  - Set `DEVELOPER_ID` and `NOTARY_PROFILE` to sign with Developer ID, notarize and
    staple.
  - Set `CODESIGN_IDENTITY` to a local code-signing certificate to keep macOS
    privacy grants across rebuilds.

  The script's header explains each setting.
- **The build.** It uses locked dependencies and its own target directory, and
  refuses to package a binary that holds a path from the build machine.

## Development

```sh
cargo test --workspace
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo fmt --all --check
```

`crates/bench/tests/workspace_policy.rs` enforces two project rules:

- **No blind sleeps.** No `sleep(` anywhere outside the simulator. A deadline raced
  against an event (`sleep_until` in a `select!`) is allowed.
- **`unsafe` is confined.** It may appear only in `crates/platform-macos/src/ffi.rs`,
  and every block there needs a `SAFETY:` comment.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT), at your option.

The screenshots sent to live models are encoded with `jpeg-encoder`, which is
ported in part from the Independent JPEG Group's software: this software is
based in part on the work of the Independent JPEG Group. See
[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).

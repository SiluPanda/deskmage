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

> **Status: Phase 0 of 4.** The engine, protocol, safety layer and benchmark harness
> work and are tested, but they run against a *simulated* desktop. The native macOS
> backend (screen capture, accessibility, input, overlay) is Phase 1 and has not landed
> yet. See [PLAN.md](PLAN.md) for the roadmap.

## What works today

| crate | state |
|---|---|
| `opendive-core` | **Phase 0 complete.** Everything that decides or acts on the screen: the protocol v1.0 state machine, the micro-batch runner and the safety layer. See [Inside opendive-core](#inside-opendive-core). |
| `opendive-bench` | **Phase 0 complete.** A deterministic simulated desktop and synthetic audio. It runs the 6-clock benchmark that writes [BENCHMARKS.md](BENCHMARKS.md). |
| `opendive-cli` | **Working.** The `opendive` binary: `doctor`, `check`, `firewall`, `run --sim`, `daemon --sim`. |
| `opendive-brain` | **Foundation.** A streaming plan parser: each action runs the moment its JSON object closes. It is chunking-invariant (property-tested) and strict about bad input. The planner itself is Phase 2. |
| `opendive-platform-macos` | **Started.** The Swift 6.3 bridge builds and links through `build.rs` and reports permissions and displays. Capture, accessibility, input, Vision OCR and the overlay are Phase 1. |
| `opendive-cdp` | **Foundation.** Validates a local Chromium DevTools endpoint: loopback only, with tricks like `0x7f.1`, `127.1` and userinfo rejected. A strict wire codec. The live connection is Phase 1. |
| `opendive-mcp` | **Foundation.** A strict JSON-RPC 2.0 codec. The MCP server and client are Phase 1. |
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
- Rust 1.88 or later;
- the Swift 6.3 toolchain. The Command Line Tools are enough; Xcode is not needed.

```sh
cargo build --release
./target/release/opendive doctor                 # permissions, displays, browsers
echo '[{"op":"press","target":{"label":"New Note"}}]' \
  | ./target/release/opendive run --sim          # run a batch on the simulated desktop
./target/release/opendive firewall '{"op":"key","combo":"Return"}' \
  --app com.apple.Terminal --terminal-line 'rm -rf ~'   # → RED
./target/release/opendive daemon --sim --socket /path/to/private-dir/d.sock
```

The daemon speaks newline-delimited JSON over a Unix socket that only your user can
reach. [PROTOCOL.md](PROTOCOL.md) documents every message.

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
noise, a cough, and a mid-sentence pause. Phase 0 numbers come from the simulator, with
modelled platform latencies and synthetic audio. Real-device numbers arrive with
Phase 1.

## Development

```sh
cargo test --workspace
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo fmt --all --check
```

`crates/bench/tests/workspace_policy.rs` enforces two project rules:

- **No blind sleeps.** No `sleep(` anywhere outside the simulator.
- **`unsafe` is confined.** It may appear only in `crates/platform-macos/src/ffi.rs`,
  and every block there needs a `SAFETY:` comment.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT), at your option.

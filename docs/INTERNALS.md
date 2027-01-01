# Inside deskmage

What each part does, and how fast. [PLAN.md](../PLAN.md) has the design, [BENCHMARKS.md](../BENCHMARKS.md) every number.

## What works today

| crate | state |
|---|---|
| `deskmage-core` | **Phases 0–3.** Everything that decides or acts on the screen: the protocol v1.2 state machine, the micro-batch runner and the safety layer. See [Inside deskmage-core](#inside-deskmage-core). |
| `deskmage-bench` | **Phases 0–3.** A deterministic simulated desktop and synthetic audio. It runs the 6-clock benchmark, the endpointing sweeps and the Phase 3 scenarios that write [BENCHMARKS.md](../BENCHMARKS.md), and, with `--device`, measures the real backends on this Mac. |
| `deskmage-cli` | **Working.** The `deskmage` binary: `demo`, `doctor`, `check`, `firewall`, `run`, `task`, `daemon`, `voice`, `models`, `decide`, `playbook`, and `mcp`, an MCP server in front of the daemon. `daemon`, `run`, `task` and `voice` drive this Mac, Linux or Windows desktop (or, with `--sim`, the simulated desktop). |
| `deskmage-brain` | **Phases 2–3.** The Tier 0 grammar turns 36 kinds of command ("scroll down a lot", "new tab", "open Chrome and go to github.com", "press command shift t") into actions in microseconds, with no model call. It also tells a partial transcript whether to keep listening. A streaming plan parser runs each action the moment its JSON object closes, and is chunking-invariant (property-tested). Streaming turn-based planners: OpenAI, Anthropic, Gemini, Ollama, and any OpenAI-compatible server. Live model clients: `gemini-4-live` (BidiGenerateContent, with session resumption, GoAway handling and context compression) and `gpt-realtime-2.1`. The voice session joins a live model to the engine: barge-in, tool calls with masked screenshots, and instant commands that run once. A [SKILL.md](https://agentskills.io/specification) loader with progressive disclosure, which never reads outside a skill's directory. Phase 3: local grounding models (Deixis, Holo) that find described targets on the masked screen, behind llama.cpp's server, from a catalog of pinned models that are downloaded only on request. A 1-pass decision gate: bounded questions answered by one forward pass, with exact probabilities from log-probabilities (llama.cpp, Ollama, LM Studio, vLLM), the System One API (TypeSafe's Jev, llama.cpp's decision models) or OpenAI's Decisions API, and per-question temperature calibration (ECE, Brier, log loss). Advisor escalation to a frontier model, only when a task is stuck, within a strict budget. Tasks run down the cascade: a playbook or a built-in rule, else the planner, with each "done" checked. A transcript with word timings earns the quick pause. |
| `deskmage-platform-macos` | **Phase 2, tested on real macOS.** The Swift 6.3 bridge. Accessibility snapshots and semantic actions. Input scoped to one app and tagged as synthetic. The event-tap kill switch and mouse yield. ScreenCaptureKit capture that blacks out secure fields before the pixels leave it. Vision OCR. The click-through overlay with its review card. Voice audio through VoiceProcessingIO (echo cancellation, noise suppression), with playback that a barge-in silences. The keychain, read-only, for API keys. |
| `deskmage-cdp` | **Phase 2, tested on Chrome 159.** A live DevTools client and page backend: accessibility snapshots, hit-tested trusted clicks, text input, and keys (Return, Tab, shortcuts) as DevTools key events, never OS input. A browser-wide backend follows the tab the user is looking at; its refs name their tab, and a tab switch voids them. Page events void refs in wire order, before any reply that came after them is handled. It attaches only to a validated loopback endpoint the user turned on, or to a disposable headless Chrome that it launches with a temporary profile. |
| `deskmage-mcp` | **Phase 1.** An MCP server and client over stdio, speaking the current revision (2026-07-28) and the 2025 revisions, with cancellation and progress. |
| `deskmage-platform-linux` | **Phase 4: run live under GNOME, on X11 and on Wayland, with GTK, Qt 6 and Chrome, and under KDE Plasma 6 on both.** Safe Rust, with no C library linked. AT-SPI2 accessibility, with password fields never read, and on Wayland with places from GNOME's shell or KDE's KWin. XTEST input on X11, and the RemoteDesktop portal on Wayland. The kill switch and mouse yield: XInput2 on X11, `/dev/input` on Wayland. Server-scaled, damage-driven frames and masked screenshots on X11; portal screenshots on Wayland. Echo-cancelled voice through the PulseAudio tools, which PipeWire also serves. The overlay with its review card and a clickable resume pill. The Secret Service, read only. `deskmage doctor`. Each part is tested against a fake that speaks its real protocol: see [PLATFORMS.md](../PLATFORMS.md). |
| `deskmage-platform-win` | **Phase 4: run live on Windows 11 and Windows Server 2025; Windows 10 awaits a machine.** UI Automation accessibility, with password fields never read. `SendInput` tagged as synthetic. The kill switch and mouse yield through low-level hooks. Desktop Duplication frames, scaled on the GPU and driven by Windows' dirty rectangles, and masked screenshots. Windows OCR. Voice through WASAPI communications streams. The overlay with its review card and a clickable resume pill, kept out of capture. Credential Manager, read only. The daemon on a named pipe only the user may open. `deskmage doctor`. See [PLATFORMS.md](../PLATFORMS.md). |

### Inside `deskmage-core`

**Protocol and execution**

- The protocol v1.2 state machine.
- Snapshot-bound element tokens (`s<gen>:<idx>`) with staleness rejection.
- The micro-batch runner.
- Event-driven `wait_for` / `expect`, with no blind sleeps.
- Aim verification. A named target snaps to the real control, found by accessibility,
  DevTools or on-device text recognition, however far off the model's point is. Bare
  points are corrected by each screen's landmarks. A described target is found by a
  grounding model on the masked screen, and its answer is checked the same way.
- Playbooks ("muscle memory"): a task recorded from the batches that ran, replayed
  with new values and no model, through the firewall, and handed back when the screen
  drifts.
- Tasks: a request in words goes down the cascade (a playbook or a built-in rule, else a planner's turns),
  its "done" checked in one pass, an advisor woken only when it is stuck, and a drifted
  playbook healed by what the planner did. A step that sends a form waits once while fields of
  that are empty ([`empty`](../crates/brain/src/task/empty.rs)), whoever planned it.
- Shadow tools: files and data handled directly in a workspace folder, confined to it
  (and, for shell commands, by the OS sandbox: seatbelt on macOS, bubblewrap on
  Linux), with undo.

**Safety**

- The Green / Yellow / Red risk firewall, including shell-command analysis for
  terminals. An optional decision model double-checks Yellow steps and can only make
  them Red. What the request says of sending something counts as well
  ([`unsent`](../crates/brain/src/unsent/mod.rs) reads that). If it says not to, every step
  that could is Red. If it does not say to, "Submit", "Register" and the like are.
- The last look before a click: the system itself is asked what is at that place now. Another
  control, a tooltip or another app's window there stops the click. Scrolling and dragging
  are checked the same way.
- Keys and text without a target go only where the planner saw them go.
- `SecureFieldMask` privacy masking.
- The Esc×2 kill switch and the physical-mouse yield. After a person has used the mouse, what
  a step was judged by is read again.

**Perception and telemetry**

- Busy-region-aware frame diffing.
- A noise-robust speech endpointer behind a pluggable speech-detector trait, so a
  neural VAD can drop in. It takes per-hop speech probabilities, with two thresholds
  as learned detectors want. The streaming transcript shapes the pause. The wait is
  longer when the words look unfinished. It is shorter (150 ms, not 300 ms) after a
  command no more words can change ("new tab", unlike "scroll down"), but only when
  the recognizer gives word timings and its transcript has caught up with the speech.
  The live speech-to-speech APIs give no word timings, so with them the wait stays
  300 ms.
- Real-time audio rings: playback that a barge-in flushes within one device period.
- API keys from the environment or the keychain, held in memory only.
- 6-clock telemetry.

## Benchmarks

[BENCHMARKS.md](../BENCHMARKS.md) is generated by the harness, not written by hand.

```sh
cargo run --release -p deskmage-bench -- --update-benchmarks-md BENCHMARKS.md
```

It records six clocks per turn:

- `endpoint`
- `feedback`
- `pointer`
- `action`
- `ui_settled`
- `done`

They are measured under several scenarios: a quiet screen, an animated banner, fan
noise, a cough, a mid-sentence pause, an instant command, and a quick command with and
without word timings. These numbers come from the simulator, with modelled platform
latencies and synthetic audio.

The Phase 3 scenarios measure what each new layer saves, with scripted models (no
network, keys or weights). From the last run:

| layer | without it | with it |
|---|---|---|
| playbook ("find my Trip ideas note") | 2 planner calls, 4595 tokens | no model call, 0 tokens: 6.8× faster end to end with a modeled 600 ms per planner call; equal on the simulator alone |
| "done" check and advisor (3 tasks) | the advisor on all 9 turns | 3 advisor calls, none in the task that went to plan; the stuck task stopped at its budget (2 of 2) |
| aim on canvas text, the point 240–440 pt off | 0/20 on target | 20/20 by name, by on-device text, or by a grounding model (a stand-in); about 4 ms more to find the target |
| one edit to 12 notes | 36 GUI actions, 614.6 ms | 1 tool call, 70.5 ms (9×); 87% of it is flushing each file to the SSD |

`--device` measures the real backends on a Mac instead. It acts only on
`DeskmageFixture` and a disposable headless Chrome, and plays only silence:

```sh
cargo run --release -p deskmage-bench -- --device --update-benchmarks-md BENCHMARKS.md
```

On an M4 with a 60 Hz display:

| measurement | p90 |
|---|---:|
| semantic click (AXPress, the whole batch) | 13 ms |
| two-step browser form over DevTools, one batch | 28 ms |
| kill switch: second Esc → held keys released | 0.29 ms |
| screenshot with secure fields blacked out | 57 ms |
| barge-in: flush → silence at the speaker (p95) | 19.7 ms |
| overlay work per frame (p95) | 0.12 ms |

BENCHMARKS.md has the full tables.

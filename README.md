<div align="center">
  <img src="scripts/deskmage.svg" alt="deskmage logo" width="84" height="84" />
  <h1>deskmage</h1>
  <p><strong>An open-source alternative to OpenAI Skydive that runs on your own computer.</strong></p>
  <p>Use a local model, a cloud model, or just the built-in rules. Written in Rust, about 9 MB to download. macOS today, Linux and Windows in preview.</p>

  <p>
    <a href="https://github.com/SiluPanda/deskmage/actions/workflows/ci.yml"><img src="https://github.com/SiluPanda/deskmage/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
    <a href="https://github.com/SiluPanda/deskmage/releases/latest"><img src="https://img.shields.io/github/v/release/SiluPanda/deskmage?label=download" alt="Latest release" /></a>
    <a href="LICENSE-MIT"><img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg" alt="License: MIT OR Apache-2.0" /></a>
  </p>

  <p>
    <a href="#install">Install</a> ·
    <a href="#use-deskmage-with-your-ai-agent">Connect your agent</a> ·
    <a href="#safety-is-code-not-a-prompt">Safety</a> ·
    <a href="BENCHMARKS.md">Benchmarks</a> ·
    <a href="PROTOCOL.md">Protocol</a> ·
    <a href="https://silupanda.github.io/deskmage">Homepage</a>
  </p>
</div>

<p align="center">
  <img src="docs/assets/demo.gif" alt="deskmage demo: instant commands, the risk firewall, a saved task repeated with new values, and aim checks" width="900" />
</p>

<p align="center">
  <sub>Real output of <code>deskmage demo</code>, slowed down for reading. It runs on a simulated desktop, so it needs no API key and no permission.</sub>
</p>

```sh
curl -fsSL https://raw.githubusercontent.com/SiluPanda/deskmage/main/scripts/install.sh | sh
deskmage demo
```

## Why deskmage?

- **You choose the brain.** Use a local model through Ollama or any OpenAI-compatible server, or a cloud one from Anthropic, OpenAI or Google. Claude Code, Codex, Cursor and other agents connect over MCP.
- **Or skip the model.** Built-in rules handle everyday commands such as "new tab", "scroll down" and "open github.com", and repeat any task you have saved.
- **It learns your tasks.** The first time, a model works out the steps, and deskmage can save them. Next time it repeats them with new values. If the screen has changed, it goes back to the model.
- **It can't approve its own risky clicks.** Code sorts every step into Green, Yellow or Red before it runs. Buttons that send, delete or buy are Red, and wait for a person. An agent has no way to say yes. The rules read button labels in 18 languages, and an [optional decision model](#a-second-opinion-in-one-pass) double-checks the rest.
- **It uses what the OS already knows.** deskmage reads the accessibility tree and Chrome DevTools before it looks at pixels. A semantic click takes 10.9 ms (p50, Apple M4).
- **You stay in charge.** Press Esc twice to stop everything. Move your mouse and it lets go. Password fields are blacked out before a screenshot leaves the capture layer.

> **Where it stands.** macOS on Apple Silicon is tested on a real Mac. The Linux build has worked real GTK apps on X11, under GNOME too, on a virtual screen: KDE and Wayland are still untried. The Windows build passes its tests, but **has not run on a real desktop yet**. If you try one, please [tell us how it went](https://github.com/SiluPanda/deskmage/issues).

> **Where it's going.** The goal is one small model, fine-tuned for desktop work, that runs on your computer and can do what Skydive does. It will be optional, and it isn't out yet. Today you connect a model you choose, and voice still needs a cloud one.

## Use deskmage with Your AI Agent

> [!IMPORTANT]
> **Start the daemon once, connect any agent safely:** `deskmage daemon` owns your OS permissions, deterministic Rust Risk Firewall, physical-only Red review card, and `Esc×2` kill switch. Agents connect through `deskmage mcp` (stdio) or the user-private local socket — **no agent can ever approve its own `Red` actions**.
>
> **First time?** Run `deskmage daemon --sim` to test any agent against a simulated desktop before granting live OS permissions.

### 30-Second Onboarding

| Agent / Client | One-Command or Drop-In Setup |
|---|---|
| **Google Antigravity** (`agy` CLI / App) | `agy mcp add deskmage -- deskmage mcp` *(or `~/.gemini/antigravity/mcp_config.json`)* |
| **Claude Code** | `claude mcp add --scope user deskmage -- /path/to/deskmage mcp` |
| **Claude Desktop** | Add `{"mcpServers":{"deskmage":{"command":"/path/to/deskmage","args":["mcp"]}}}` to `claude_desktop_config.json` |
| **OpenAI Codex CLI** | `codex mcp add deskmage -- deskmage mcp` *(or `[mcp_servers.deskmage]` in `~/.codex/config.toml`)* |
| **Cursor / Windsurf / Cline / VS Code** | Standard stdio `mcpServers` entry pointing to `"/path/to/deskmage"` with `args: ["mcp"]` |
| **Zed** | Add `context_servers.deskmage` (`path: "/path/to/deskmage"`, `args: ["mcp"]`) in `settings.json` |
| **Custom / Non-MCP Agents** | Direct NDJSON over Unix socket / Windows Named Pipe ([PROTOCOL.md](PROTOCOL.md) v1.1), CLI (`deskmage run` / `task` / `firewall`), or `SKILL.md` skills |

> [!TIP]
> **Highlighted Guidelines for Driving `deskmage` Well** *(full copy-paste guide + troubleshooting in [docs/AGENTS.md](docs/AGENTS.md))*:
> - **Observe first, act by `ref` (`s12:4`):** Never guess coordinates or reuse stale refs after UI changes.
> - **Stream micro-batches (1–64 steps) with event-driven `wait_for` / `expect`:** Zero blind sleeps, 10–28 ms per batch instead of 600+ ms per LLM click.
> - **Keep `mode: "background"` by default & use Shadow Tools (`--workspace`):** Semantic AX/DevTools control leaves your mouse free (`auto` borrows it only for the steps an app offers no other way for); workspace-jailed file/CSV/JSON tools run 9× faster with atomic undo.
> - **Respect `Red` blocks & human sovereignty:** `Red` steps pause for a physical human click; moving the physical mouse pauses `drive` mode; `Esc×2` aborts immediately (`0.29 ms p90` modifier release).

👉 **See [docs/AGENTS.md](docs/AGENTS.md)** for complete per-client config snippets, MCP tool schemas (`observe`, `run_batch`, `guide_highlight`), raw socket examples, and troubleshooting.

> **v0.1.2.** On macOS (Apple Silicon, macOS 14 or later), every layer is tested on a
> real Mac:
>
> - the engine and the safety layer;
> - the Swift bridge: accessibility, input, capture, OCR and the overlay;
> - full-duplex voice with echo cancellation;
> - the browser fast path over DevTools;
> - the menu-bar app (`Deskmage.app` / `.dmg`).
>
> The Linux and Windows backends implement every platform trait. They are
> cross-compiled from a Mac and unit-tested. Linux has run live on X11 with GTK apps, and
> Windows not yet: [PLATFORMS.md](PLATFORMS.md) lists what is waiting. The
> [CI workflow](.github/workflows/ci.yml) lints, tests and packages on all three. The
> macOS app is not notarized until there are Developer ID credentials.
> [PLAN.md](PLAN.md) has the roadmap.

## What works today

| crate | state |
|---|---|
| `deskmage-core` | **Phases 0–3.** Everything that decides or acts on the screen: the protocol v1.1 state machine, the micro-batch runner and the safety layer. See [Inside deskmage-core](#inside-deskmage-core). |
| `deskmage-bench` | **Phases 0–3.** A deterministic simulated desktop and synthetic audio. It runs the 6-clock benchmark, the endpointing sweeps and the Phase 3 scenarios that write [BENCHMARKS.md](BENCHMARKS.md), and, with `--device`, measures the real backends on this Mac. |
| `deskmage-cli` | **Working.** The `deskmage` binary: `demo`, `doctor`, `check`, `firewall`, `run`, `task`, `daemon`, `voice`, `models`, `decide`, `playbook`, and `mcp`, an MCP server in front of the daemon. `daemon`, `run`, `task` and `voice` drive this Mac, Linux or Windows desktop (or, with `--sim`, the simulated desktop). |
| `deskmage-brain` | **Phases 2–3.** The Tier 0 grammar turns 33 kinds of command ("scroll down a lot", "new tab", "open github.com", "press command shift t") into actions in microseconds, with no model call. It also tells a partial transcript whether to keep listening. A streaming plan parser runs each action the moment its JSON object closes, and is chunking-invariant (property-tested). Streaming turn-based planners: OpenAI, Anthropic, Gemini, Ollama, and any OpenAI-compatible server. Live model clients: `gemini-4-live` (BidiGenerateContent, with session resumption, GoAway handling and context compression) and `gpt-realtime-2.1`. The voice session joins a live model to the engine: barge-in, tool calls with masked screenshots, and instant commands that run once. A [SKILL.md](https://agentskills.io/specification) loader with progressive disclosure, which never reads outside a skill's directory. Phase 3: local grounding models (Deixis, Holo) that find described targets on the masked screen, behind llama.cpp's server, from a catalog of pinned models that are downloaded only on request. A 1-pass decision gate: bounded questions answered by one forward pass, with exact probabilities from log-probabilities (llama.cpp, Ollama, LM Studio, vLLM), the System One API (TypeSafe's Jev, llama.cpp's decision models) or OpenAI's Decisions API, and per-question temperature calibration (ECE, Brier, log loss). Advisor escalation to a frontier model, only when a task is stuck, within a strict budget. Tasks run down the cascade: a playbook, else the planner, with each "done" checked. A transcript with word timings earns the quick pause. |
| `deskmage-platform-macos` | **Phase 2, tested on real macOS.** The Swift 6.3 bridge. Accessibility snapshots and semantic actions. Input scoped to one app and tagged as synthetic. The event-tap kill switch and mouse yield. ScreenCaptureKit capture that blacks out secure fields before the pixels leave it. Vision OCR. The click-through overlay with its review card. Voice audio through VoiceProcessingIO (echo cancellation, noise suppression), with playback that a barge-in silences. The keychain, read-only, for API keys. |
| `deskmage-cdp` | **Phase 2, tested on Chrome 159.** A live DevTools client and page backend: accessibility snapshots, hit-tested trusted clicks, text input, and keys (Return, Tab, shortcuts) as DevTools key events, never OS input. A browser-wide backend follows the tab the user is looking at; its refs name their tab, and a tab switch voids them. Page events void refs in wire order, before any reply that came after them is handled. It attaches only to a validated loopback endpoint the user turned on, or to a disposable headless Chrome that it launches with a temporary profile. |
| `deskmage-mcp` | **Phase 1.** An MCP server and client over stdio, speaking the current revision (2026-07-28) and the 2025 revisions, with cancellation and progress. |
| `deskmage-platform-linux` | **Phase 4: run live on X11 and GNOME with GTK 3 and GTK 4 apps; Wayland and KDE await a live desktop.** Safe Rust, with no C library linked. AT-SPI2 accessibility, with password fields never read. XTEST input on X11, and the RemoteDesktop portal on Wayland. The kill switch and mouse yield: XInput2 on X11, `/dev/input` on Wayland. Server-scaled, damage-driven frames and masked screenshots on X11; portal screenshots on Wayland. Echo-cancelled voice through the PulseAudio tools, which PipeWire also serves. The overlay with its review card and a clickable resume pill. The Secret Service, read only. `deskmage doctor`. Each part is tested against a fake that speaks its real protocol: see [PLATFORMS.md](PLATFORMS.md). |
| `deskmage-platform-win` | **Phase 4: cross-compiled and unit-tested, awaiting a real Windows machine.** UI Automation accessibility, with password fields never read. `SendInput` tagged as synthetic. The kill switch and mouse yield through low-level hooks. Desktop Duplication frames, scaled on the GPU and driven by Windows' dirty rectangles, and masked screenshots. Windows OCR. Voice through WASAPI communications streams. The overlay with its review card and a clickable resume pill, kept out of capture. Credential Manager, read only. The daemon on a named pipe only the user may open. `deskmage doctor`. See [PLATFORMS.md](PLATFORMS.md). |

### Inside `deskmage-core`

**Protocol and execution**

- The protocol v1.1 state machine.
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
- Tasks: a request in words goes down the cascade (a playbook, else a planner's turns),
  its "done" checked in one pass, an advisor woken only when it is stuck, and a drifted
  playbook healed by what the planner did.
- Shadow tools: files and data handled directly in a workspace folder, confined to it
  (and, for shell commands, by the OS sandbox: seatbelt on macOS, bubblewrap on
  Linux), with undo.

**Safety**

- The Green / Yellow / Red risk firewall, including shell-command analysis for
  terminals. An optional decision model double-checks Yellow steps and can only make
  them Red.
- `SecureFieldMask` privacy masking.
- The Esc×2 kill switch and the physical-mouse yield.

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

## Install

**macOS (Apple Silicon) and Linux (x86_64):**

```sh
curl -fsSL https://raw.githubusercontent.com/SiluPanda/deskmage/main/scripts/install.sh | sh
```

The [script](scripts/install.sh) checks the download against the release's `SHA256SUMS`
and needs no sudo. On macOS it puts `Deskmage.app` in `~/Applications`; on Linux it
installs under `~/.local`. Both add a `deskmage` command in `~/.local/bin`. The Linux
build needs glibc 2.35 or newer: Ubuntu 22.04, Debian 12, Fedora 36 and later.

**Windows (preview):** download the zip from the
[latest release](https://github.com/SiluPanda/deskmage/releases/latest), unzip it, and put
its folder on your `PATH`.

The macOS app is not notarized yet. If you download the disk image in a browser, macOS
blocks the first open: allow it in System Settings › Privacy & Security.

### Build from source

Every OS needs Rust 1.94.1 or later ([rustup](https://rustup.rs)) and a C compiler, for
the TLS library (aws-lc):

| OS | also needed | package it | install it |
|---|---|---|---|
| macOS 14 or later, Apple Silicon | the Swift 6.3 toolchain. The Command Line Tools are enough; Xcode is not needed. | `scripts/package-macos.sh`: `Deskmage.app` and a disk image | open the disk image and drag Deskmage to Applications |
| Linux, X11 or Wayland | nothing to link: no `-dev` packages, no `cmake` | `scripts/package-linux.sh`: a tarball, and an AppImage if `appimagetool` is installed | `tar -xzf deskmage-*-linux-*.tar.gz -C ~/.local --strip-components=1` |
| Windows 10 1809 or later | the MSVC build tools (Visual Studio Build Tools, C++ workload), and NASM unless `AWS_LC_SYS_PREBUILT_NASM=1` is set (the script sets it) | `scripts\package-windows.ps1`: a zip | unzip it, and put its folder on your `PATH` |

The Linux tarball installs `~/.local/bin/deskmage`, its icon, and an app-launcher entry
that starts the daemon in a terminal (its other action runs the demo).

## Quick start

```sh
cargo build --release
./target/release/deskmage demo                   # a tour on a simulated desktop: no key, no permission
./target/release/deskmage doctor                 # permissions, displays, browsers
echo '[{"op":"press","target":{"label":"New Note"}}]' \
  | ./target/release/deskmage run --sim          # run a batch on the simulated desktop
./target/release/deskmage firewall '{"op":"key","combo":"Return"}' \
  --app com.apple.Terminal --terminal-line 'rm -rf ~'   # → RED
./target/release/deskmage daemon                 # drive this desktop (macOS: ⌃⌥Space, command bar)
./target/release/deskmage daemon --sim --socket /path/to/private-dir/d.sock
```

`deskmage demo` shows six things deskmage does, each on a simulated desktop. Every
number it prints is measured as it runs, and every claim it makes is checked:

- instant commands, matched by built-in rules;
- a Red step waiting for you, and a Yellow one undone;
- a saved task repeated with a new value;
- one tool call against 36 GUI actions;
- a point hundreds of points off, landing on its target;
- one spoken command's six clocks.

It needs no key, no permission and no network, and never touches your screen,
keyboard or sound. `deskmage demo aim` runs one act.

On macOS, `deskmage daemon` needs three permissions:

- Accessibility;
- Input Monitoring, for the kill switch. The daemon does not run without it.
- Screen Recording. `--no-capture` runs without it, minus frame-diff waits.

macOS grants these to the app that starts deskmage, such as your terminal. Linux and
Windows have no such grants:

- On Wayland, the desktop asks once a session, and the kill switch reads the keyboard
  only with membership of the `input` group.
- On Windows, apps running as administrator stay out of reach.

`deskmage doctor` shows what is missing on each OS, and [PLATFORMS.md](PLATFORMS.md)
explains each check.

To include a Chromium browser's pages, turn on its remote debugging and pass
`--cdp auto` or `--cdp <user-data-dir>`. deskmage never turns debugging on itself.

The daemon speaks newline-delimited JSON over a Unix socket (on Windows, a named pipe)
that only your user can reach. [PROTOCOL.md](PROTOCOL.md) documents every message.

### Talking to it

**One request at a time, on your Mac.** With the Deskmage app open, hold ⌃⌥Space, say
what you want, and let go. macOS turns it into text on the device, and it runs as if you
had typed it in the command bar.

- The microphone is on only while you hold the keys. The audio is not sent anywhere.
- macOS asks once for the Microphone and Speech Recognition permissions.
- If your Mac cannot recognize your language by itself yet, turn on Dictation in
  System Settings › Keyboard. Deskmage never falls back to a server.

**A conversation, with a model in the cloud.** It hears you, answers aloud, and you can
interrupt it.

```sh
security add-generic-password -s dev.deskmage.app -a gemini \
    -T "$PWD/target/release/deskmage" -w           # asks for your Gemini key
./target/release/deskmage voice                    # Gemini Live, on this Mac
./target/release/deskmage voice --backend openai   # OpenAI Realtime (account: openai)
./target/release/deskmage voice --sim --mic speech.wav   # the simulated desktop
```

A key can also come from `GEMINI_API_KEY` or `OPENAI_API_KEY`. `deskmage doctor` says
where it found each key, by name, never by value. `-T` puts that deskmage on the key's
access list. deskmage never lets the keychain prompt: a key it may not read (one stored
without `-T`, or after a rebuild, which macOS sees as another program) is reported with
how to allow it, in Keychain Access or by storing the key again.

- **How a session runs.** The model hears the microphone and answers aloud. It acts
  through the engine and its firewall, like any other agent, and sees a masked
  screenshot after each step.
- **Interrupting.** Talk over it to cut it off and stop what it is doing. A single Esc
  only silences it. Esc×2 stops everything, as always.
- **Instant commands.** Whole Tier 0 commands ("scroll down", "next tab") run the
  moment you stop speaking, without waiting for the model, and never twice.
- **Typing and output.** Typed lines go to the model as text. Every event prints as a
  JSON line (`user_said`, `agent_said`, `acting`, `acted`, `instant`, …). Keys and
  tokens in what you and the agent say are shown as `[redacted: …]`.
- **Permissions.** Voice needs the Microphone permission, which macOS asks for the
  first time.

### Finding what has no name

A plan can describe a target instead of naming it:
`{"op": "click", "target": {"vla_hint": "the gear icon at the top right"}}`. Canvases,
games and unlabeled icons have no accessibility name, so a small vision model running on
this Mac finds them on the masked screen.

```sh
./target/release/deskmage models                      # the catalog
./target/release/deskmage models pull deixis-0.8b     # 740 MB; asks first
./target/release/deskmage daemon --grounder deixis-0.8b
```

- **Downloaded only when you ask.** `deskmage models pull` downloads a model only after
  you agree. It checks every file against the size and SHA-256 pinned in the catalog,
  and keeps nothing that does not match. A download that breaks goes on where it
  stopped. Files go to `~/Library/Application Support/Deskmage/models`
  (`$DESKMAGE_MODELS` overrides it).
- **With what runs it.** On a Mac with Apple silicon, and on Linux, the first model brings
  llama.cpp's own build of `llama-server` (18 MB on a Mac), pinned the same way and kept
  in the models' folder. If you have `llama-server` already, that one is used. On Windows
  you install it: `winget install llama.cpp`.
- **Sessions never download.** A session starts only with a model that is already on
  disk and checked.
- **On this machine.** `llama-server` runs for the session on a loopback port, answers
  only to a key made up for that run, and stops with it.
- **Your own server.** `--grounder-url` points at a vision server you already run. One
  on another machine is used only with `--grounder-remote`, over https.
- **Checked like any aim.** The model sees only the masked screen. A control under its
  point is acted on at its centre. The firewall judges the description as it judges a
  label. A model that says the target is not there is believed: the step fails rather
  than guessing.

### A task, down the cascade

`deskmage task` carries out a request in words, and goes only as far down the cascade as
it must.

```sh
# Claude plans (its key from the keychain or $ANTHROPIC_API_KEY, or `ant auth login`).
# A local model checks each "done". Another model gives advice, only when it is stuck.
./target/release/deskmage task "find my Q4 revenue deck note" --record \
    --planner anthropic \
    --decider logprob --decider-url http://127.0.0.1:8080/v1 --decider-model MODEL \
    --advisor openai --advisor-model MODEL
# The playbook it kept does the next one with no model.
./target/release/deskmage task "find my Trip ideas note"
```

1. **A playbook first.** One whose trigger matches, and that starts where the screen is,
   replays with no model.
2. **The planner, where it must.** It reads the masked screen and its accessibility
   outline, and streams a micro-batch: each action runs as its line arrives. Each turn,
   the batch's result and the fresh screen go back. Where a playbook drifted, the planner
   goes on from there, and what it does heals the playbook (its next version). With
   `--record`, a clean run is kept as a new playbook.
3. **"Done" is checked.** With `--decider`, one pass over the screen confirms it. A
   "done" the screen does not show goes back to the planner.
4. **Advice only when stuck.** With `--advisor`, a frontier model is asked when one
   target fails twice, two batches change nothing, or a "done" is not borne out: at most
   twice a task, within 40,000 tokens. Then the task stops and says why.
5. **The user's word is final.** A step the user declines ends the task: the planner is
   not asked to find another way. Esc×2 and Ctrl-C stop it at once, the planner's
   request included.

Planners: `local` (a model that `deskmage models pull` got, which deskmage runs itself),
`ollama`, `compat` (any OpenAI-compatible server), `anthropic`, `openai` or `gemini`.
Small models do better with `--planner-prompt compact`: a short prompt, and one step per
line.

If something is missing, `deskmage task` asks in the terminal and goes on with your
answer.

The command bar (⌃⌥Space) takes requests too, typed or spoken. An instant command runs at
once. Otherwise a playbook that matches is replayed, and if there is none, the planner of
`deskmage daemon --planner …` works it out: the local model, if you have one. The bar says
what it is doing at each step, and what you type next is the answer when it asks.

### Muscle memory

A task that went well can be kept as a playbook, and replayed with new values and no
model, at the speed of the machine.

```sh
./target/release/deskmage run --record find-note --goal "find my Q4 revenue deck note" plan.json
./target/release/deskmage playbook                    # playbooks, triggers, parameters
./target/release/deskmage playbook match "find my Trip ideas note"
./target/release/deskmage playbook run find-note --param "search=Trip ideas"
```

- **Parameters.** Typed text that the goal contains becomes a parameter, and the goal
  becomes the trigger: `find my {search} note`.
- **Found again by name.** Refs and points belong to one screen, so a playbook keeps each
  target by its name, role and app, with a description that quotes the name. When no
  element has the name, the grounding model and then text recognition look for it.
- **The firewall decides, every time.** A replay is ordinary batches: every step is
  classified again, Red steps ask you, and the decision gate checks Yellow ones. A
  playbook file cannot mark a step safe (the format has no such field, and unknown
  fields are refused), and a target is never acted on in another app.
- **Secrets are never written down.** Text typed into a password, one-time-code or card
  field, or that looks like a key or a card number, becomes a secret parameter. It is
  read from `$DESKMAGE_SECRET_<NAME>` each time, never from the command line.
- **Drift is handed back.** After each batch, the playbook waits for what it saw appear
  (a dialog, the next control). A target that is gone, or a check that fails, stops the
  replay there, with the error and a fresh look at the screen, for the planner to
  finish the task and heal the playbook.
- Playbooks are JSON files in `~/Library/Application Support/Deskmage/playbooks`
  (`$DESKMAGE_PLAYBOOKS` overrides it), readable only by you.

### A second opinion in one pass

A decision model double-checks every Yellow step: does this click send, delete, buy,
publish or share something? It answers in one forward pass, while the pointer moves to
the target. From 0.5 on, the step is Red and waits for your OK. The rules stay in charge:
the model can raise a step, never lower one, and a model that fails or is slow (2 s)
changes nothing.

```sh
llama-server -m MODEL.gguf --port 8080        # any instruct model, or Ollama 0.12.11+
./target/release/deskmage daemon --decider logprob \
    --decider-url http://127.0.0.1:8080/v1 --decider-model MODEL
./target/release/deskmage decide ask "Is this the sign-in page?" \
    --choice yes --choice no --decider logprob \
    --decider-url http://127.0.0.1:8080/v1 --decider-model MODEL
```

- **Exact probabilities.** The answers are lettered and the model writes one token:
  every answer's probability is read off it (tokens that spell the same letter are
  added). An answer the server did not list is given the most it could have had. When
  the letters get less than half the probability, the model wanted to say something
  else, and its answer is not used.
- **Other APIs.** `--decider systemone` for a native decision model under llama.cpp's
  `/v1/systemone`. `--decider typesafe` (Jev) and `--decider openai` (the Decisions API)
  are cloud services: they need `--decider-remote`, and a key in `TYPESAFE_API_KEY` or
  `OPENAI_API_KEY` (or the keychain).
- **Calibrated.** `deskmage decide calibrate decisions.jsonl --model NAME --out cal.json`
  fits a temperature per kind of question to recorded decisions, and prints the expected
  calibration error, Brier score and log loss before and after. Pass the file with
  `--decider-calibration`; it applies only to the model it was fitted for.

### From an MCP client

`deskmage mcp` serves [MCP](https://modelcontextprotocol.io) on stdio (`2026-07-28` and `2025-*` revisions). See [Use deskmage with Your AI Agent](#use-deskmage-with-your-ai-agent) and [docs/AGENTS.md](docs/AGENTS.md) for copy-paste setup for Antigravity, Claude Code/Desktop, Codex, Cursor, Windsurf, VS Code, and Zed, or register it generically like this:

```json
{ "mcpServers": { "deskmage": { "command": "/path/to/deskmage", "args": ["mcp"] } } }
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
  - the button that a key would press: Return in a dialog or a form whose default button
    says "Send" counts as sending;
  - for terminals, the command line a Return would execute.
- **Red steps need a human.** They wait for approval through the daemon's own
  confirmation gate.
- **An agent cannot approve its own Red steps.** The protocol has no approve message.
- **Look-alike labels are caught.** Labels are Unicode-normalised (NFKD) before
  matching, so tricks like `Sénd` are still recognised.
- **Labels are read in 18 languages.** Beyond English: Arabic, Chinese, Dutch, French,
  German, Hindi, Indonesian, Italian, Japanese, Korean, Polish, Portuguese, Russian,
  Spanish, Swedish, Turkish and Ukrainian. Native speakers have not reviewed the
  [word lists](crates/core/src/firewall/lexicon.rs) yet: corrections are welcome.

**Acting on the right thing**

- **Targets must still be what the agent saw.** An element token from an old snapshot,
  or an element that moved or changed, is rejected.
- **Text goes to the field it was judged for.** If the focus moves just before the keys,
  the step is judged again. Words are never typed into a button, where a space would press
  it.
- **No clicking from memory.** deskmage never clicks a coordinate it remembered.

**Privacy**

- **Secure field values never leave the snapshot.** Snapshots omit the values of
  password and other secure fields.
- **Pixels are masked by the type system.** Frames can only leave the capture layer
  after `SecureFieldMask` has blacked out secure fields. The screenshots sent to a live
  model are JPEGs of masked frames, so secure fields are black in them too.
- **API keys stay in memory.**
  - They are read from the environment or the keychain, and never with a prompt.
  - They are sent only in a connection header: over TLS, or plain `ws://` to this
    machine alone.
  - They never appear in a log, an error, debug output or a file.

**Human override**

- **Esc×2 is an instant kill switch.** Pressing Esc twice stops the running batch and
  releases every held key and mouse button before the handler returns. The offline
  benchmark measures p90 38 µs against the 5 ms gate. Input then stays fused until a
  human re-arms deskmage.
- **The human always wins the mouse.** Moving the physical mouse while the agent is
  driving makes it let go and pause.
- **The human always wins the conversation.** Speaking over the agent silences it and
  stops its running actions, so you can steer. A single Esc silences it on the event
  tap's own thread, before anything else hears of the key.

## How it compares

Screenshot-loop and video-stream agents show a model the screen and act where it
points. deskmage starts from what the OS already knows: the accessibility tree and, in a
browser, DevTools. Pixels come in for three things only, always with secure fields
blacked out:

- to tell when the screen has settled;
- to read text that has no accessible name;
- to find targets that only a picture shows.

[PLAN.md](PLAN.md) compares this design with OpenAI Skydive and the open-source
alternatives. In numbers ([BENCHMARKS.md](BENCHMARKS.md) has the details):

| | deskmage | for reference |
|---|---|---|
| instant command, end of speech → first action | 314 ms (simulator, p50) | 878 ms, Freefall's published figure |
| speech endpoint in a quiet room | 311 ms (simulator, p50) | 542 ms, Freefall's published figure |
| a semantic click on a real Mac, the whole batch | 13 ms (p90) | |
| a two-step browser form, one batch | 28 ms (p90) | |
| a named target the model's point misses by 240–440 pt | 20/20 on target | 0/20 acting on the point |
| one edit to 12 notes | 1 tool call, 70.5 ms | 36 GUI actions, 614.6 ms |

The reference figures are another project's published numbers, not re-measured here.
deskmage's voice figures come from a simulator with modelled platform latencies and
synthetic audio, so treat the ratios as indicative.

**Not there yet:**

- Windows has not run on a real desktop. Linux has, on X11 and GNOME with GTK apps and a
  virtual screen, but not under KDE or Wayland, nor with Qt apps or a browser.
- A spoken conversation needs a live model in the cloud (Gemini Live or OpenAI Realtime)
  and your key. Hold-to-talk stays on the Mac, but takes one request at a time, and
  answers in writing.
- The local decision model runs behind a llama.cpp server that you start. The weights of
  the other local models download only when you ask, and the benchmarks use stand-ins
  for them.
- No task-success benchmark (such as OSWorld) has been run. The numbers here are
  latencies, plus counts from scripted scenarios on the simulator.
- The macOS app is not notarized yet, so Gatekeeper refuses it on other Macs.

## Benchmarks

[BENCHMARKS.md](BENCHMARKS.md) is generated by the harness, not written by hand.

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
  arguments it starts the daemon. On first launch it asks macOS for the permissions it
  is missing, then says where to turn them on. Its executable is also the CLI:
  `Deskmage.app/Contents/MacOS/Deskmage doctor`.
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

[CI](.github/workflows/ci.yml) runs the first three on macOS, Linux and Windows, then
packages for each. A hosted Mac runner is a shared virtual Mac with no speaker, so there
the macOS desktop tests (a real window, real input, the speaker) print `skipped`. Set
`DESKMAGE_SKIP_DESKTOP_TESTS` to a reason to skip them the same way anywhere. Where `CI`
is set, as on every hosted runner, the browser form test still fills the form twelve times
and checks each, but leaves its 300 ms budget to a real machine: a shared virtual machine
stalls for hundreds of milliseconds at a time.

`crates/bench/tests/workspace_policy.rs` enforces two project rules:

- **No blind sleeps.** No `sleep(` anywhere outside the simulator. A deadline raced
  against an event (`sleep_until` in a `select!`) is allowed.
- **`unsafe` is confined.** It may appear only in the FFI modules: the macOS backend's
  `ffi.rs` and the Windows backend's `ffi/` modules. Every block there needs a `SAFETY:`
  comment, and every `unsafe fn` a `# Safety` section.

## Contributing & Security

- **Contributing:** See [CONTRIBUTING.md](CONTRIBUTING.md) for local setup, cross-OS checking, and open areas (especially live Linux and Windows hardware validation).
- **Security:** See [SECURITY.md](SECURITY.md) for private vulnerability reporting covering the Risk Firewall, `SecureFieldMask`, secret handling, and sandboxing.
- **Changelog & Conduct:** See [CHANGELOG.md](CHANGELOG.md) and [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT), at your option.

The screenshots sent to live models are encoded with `jpeg-encoder`, which is
ported in part from the Independent JPEG Group's software: this software is
based in part on the work of the Independent JPEG Group. See
[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).

# Competitive Audit & Engineering Plan: Building the Fastest Open-Source Alternative to OpenAI Skydive

> **Audit Date:** December 16, 2026  
> **Scope:** Primary-source audit of OpenAI Skydive (launched Dec 14, 2026), all major open-source Skydive clones, foundational CUA infrastructure projects, late-2026 local VLA & live streaming models, and a concrete engineering plan to build a category-defining open-source successor.

---

## Executive Summary

OpenAI **Skydive** proved that replacing discrete screenshot-upload loops with continuous hardware-captured audio-visual streaming yields a **17×–26× reduction in action latency** (compressing OSWorld 2.1 task time from ~11 min to ~2 min). Within 48 hours of launch, more than a dozen open-source alternatives appeared—led by **`walidboulanouar/freefall`** (16.3k★), **`Anil-matcha/open-skydive`** (3.8k★, a fork of Freefall), and **`saadkamal/opensky`** (2.1k★).

**Our code-level audit reveals a massive opening:** *every* existing product—including Skydive itself—has structural bottlenecks that leave **5×–20× additional real-world speed, reliability, and cost efficiency** on the table:

1. **Skydive is cloud-only and pixel-only.** It burns \$100–\$500/month quotas streaming H.264 video to a frontier model for actions the OS already knows deterministically in <10 ms. It cannot run in the background, cannot touch Terminal/APIs, is macOS-only, and didn't improve task *accuracy* over legacy screenshot agents.
2. **Every open-source clone has a fatal compromise:**
   - **Freefall** has the best macOS UX/telemetry, but suffers from a split Swift + Python `.venv` WebSocket architecture (~2.0–2.4 s to first action in its own benchmarks), no Browser CDP fast path, preview-only Live mode, unsigned macOS builds, and no built-in AEC or workflow compiler.
   - **Opensky** has the best cross-platform signed installers (macOS/Windows/Linux), but runs on Electron/Node.js with 1 Hz screen polling, no background mode, no OS accessibility semantic execution, and no local VLA grounder.
   - **Localdive** pioneered 1-pass local logprob decision routing + Deixis grounding, but is bottlenecked by Python `mss`/`pynput`/`Pillow`/`PySide6` capture and no native Wayland or cloud-live escalation.
   - **Spacedive** & **Rikinshah's `open-skydive`** uncovered crucial `gemini-4-live` realities (raw pointing misses by 240–440 pt without AX checking or per-screen aim calibration; missing AEC breaks barge-in on speakers), but are macOS-only and lack cross-platform architecture, CDP, background execution, and compiled workflows.
3. **Meanwhile, the CUA infrastructure layer (`trycua/cua`, `Agent-S4`, `terminator`, `Dexter-1-0.8B` / `Holo-3.1`) already proved the pieces needed to beat Skydive**—TLA+-verified semantic element tokens, background input, shadow code/API interfaces (73% on OSWorld 2.0), and **80 ms local System-1 VLA mouse control**—yet nobody has fused them into a single, native, voice-and-overlay real-time desktop agent.

**How we build the best of its kind:** Ship a **single compiled native core (Rust + thin OS backends + 120 fps click-through overlay)** powering a **5-Tier Cascading Execution Engine** that routes every step to the fastest deterministic layer first (Compiled Workflow / Shadow API → OS AX & Browser CDP → 80 ms Local System-1 VLA → 1-Pass Calibrated Decision Gate → Full-Duplex Streaming Multimodal Brain with Hardware AEC).

---

## Part 1: Forensic Audit of OpenAI Skydive & Existing Alternatives

### 1.1 Baseline Target: OpenAI Skydive (Dec 14, 2026)

| Dimension | Verified Facts | Architectural Implication for Us |
|---|---|---|
| **Runtime & Capture** | Built into ChatGPT macOS desktop app (macOS 26+); Apple `ScreenCaptureKit` → H.264 video + raw mic audio tokens. | We must match zero-copy GPU capture (`ScreenCaptureKit` / `DXGI` / PipeWire) and never use Python `mss`/PIL polling. |
| **Transport & Model** | `LiveKitWebRTC.framework` (`/realtime/sd`) + split relay/transceiver → **GPT-6.1 Terra** end-to-end audio/video streaming. | Continuous warm KV-cache & native audio tokens kill the STT→LLM→TTS cascade. |
| **Measured Speed** | **17×** (Default) to **26×** (Fastest, up to ~300 clicks/min) faster than legacy CUA; OSWorld 2.1 avg task time **~11 min → ~2 min** (~5.5×). | **300 clicks/min = 200 ms/click** is the floor to beat. Semantic AX/CDP (15–50 ms) + local 80 ms VLA + batched actions can easily exceed **600+ actions/min** and finish multi-step tasks in seconds instead of 2 minutes. |
| **Accuracy** | OpenAI disclosed accuracy remained **similar** to baseline GPT-6.1 Terra screenshot loops; pure speed breakthrough. | Combining AX/CDP grounding + Agent-S4-style code/API shortcuts beats Skydive on **both speed AND accuracy**. |
| **Limitations & Friction** | macOS-only; Pro \$100/mo (Fastest gated to \$500/mo Pro 500); shared quota drains rapidly on continuous video; excluded from EEA/UK/CH at launch; **no background mode** (steals cursor); blocked from Terminal/admin; no API or MCP; cloud privacy concerns. | Cross-platform, BYOM + local-first, background execution, MCP-native, zero quota lock-in, and hard privacy masking hit every single pain point. |

---

### 1.2 Head-to-Head Matrix: Direct Skydive Open-Source Alternatives

*(All repository metrics, file trees, and benchmark numbers audited directly from GitHub on Dec 16, 2026.)*

| Project | Stars / License | Stack & OS | Real-Time Architecture | Verified Speed / Benchmarks | Key Strengths | Critical Weaknesses / Gaps |
|---|---|---|---|---|---|---|
| **[walidboulanouar/freefall](https://github.com/walidboulanouar/freefall)** | **16.3k★** · MIT | Swift (UI/OS) + Python `.venv` (Brain) over local WS. macOS 14+ ARM64 (Win/Linux preview). | `ScreenCaptureKit` (max 4 FPS, 1280px JPEG, 256×160 luma `FrameGate`) → streaming line-by-line planner + fast Decision Model (Jev/OpenAI Decisions) + optional `Dexter-1-0.8B`. Live mode in preview (1 FPS `MEDIA_RESOLUTION_LOW`). | Own offline bench: **~2.0–2.4 s** end-of-speech to first action (`search` p50 2058 ms, `click` 2454 ms, `done` ~3.0 s); instant regex commands **~878 ms** (incl. 542 ms VAD endpoint). | Best macOS UX & polish; Background mode; Dry-run/Drive/Guide modes; `SecureFieldMask`; 6-clock telemetry; MCP server; ChatGPT Codex CLI support. | **Split Swift+Python WS overhead**; unsigned DMG; **no Browser CDP fast path**; turn-based JPEG default is 10× slower than Skydive Fastest; spoken replies off by default (no full-duplex AEC); no compiled workflow cache; self-hosted Dexter. |
| **[Anil-matcha/open-skydive](https://github.com/Anil-matcha/open-skydive)** | **3.8k★** · MIT | Swift + Python (macOS ARM64). | **Code-verified fork/rebrand of `freefall`** (identical `FrameGate.swift`, `BuddyViews.swift`, `FixtureApp`, etc.). | Same as Freefall. | Adds Claude Code CLI (`claudecode:`) plan adapter alongside Codex. | Inherits all of Freefall's architectural bottlenecks; not an independent engine. |
| **[saadkamal/opensky](https://github.com/saadkamal/opensky)** | **2.1k★** · MIT | Electron + Node.js/JS. **macOS, Windows, Linux** (X11/Hyprland/GNOME portal). | Speculative local Whisper during pause; Gemini 4 Live / OpenAI Realtime (1 Hz screen check) or turn-based vision calls (Codex, Ollama, MonstarX Studio, MiniCPM Live). | Local voice scroll: **266 ms** warm; overlay label **7.7 ms**; Gemini 4 Live: **1.26–1.31 s** end-of-speech to first action; Linux GPT-6.3 Astra Fast: **3.47 s**; Qwen3-VL 2B local: **1.14 s** (7/7). | **Best cross-platform distribution** (signed & Apple-notarized Mac DMG, signed Win EXE, Linux AppImage); 74 languages; honest reproducible latency benchmarks. | **Electron memory/IPC bloat**; 1 Hz screen polling lags fast UIs by up to ~1 s; **no Background mode**; no OS AX/DOM semantic execution; no local System-1 VLA; no MCP server; no workflow compilation. |
| **[icodehq/icode-dive](https://github.com/icodehq/icode-dive)** | **499★** · Apache-2.0 | Go, cross-platform. | Voice-first harness routing speech/tasks to coding agents (Claude Code, Codex, Gemini CLI, Cursor, Windsurf, Cline, etc.) + Confirm Pill UI. | No public GUI speed benchmarks. | Great developer workflow bridge ("one voice for desktop + coding agents"); zero telemetry; clean Console history UI. | Focused on coding-agent orchestration rather than sub-200 ms visual/native desktop control. |
| **[EschatiaLabs/localdive](https://github.com/EschatiaLabs/localdive)** | **288★** · Apache-2.0 | Python (`mss`, `pynput`, `Pillow`, `PySide6`, `sherpa-onnx`). macOS/Win/Linux (X11). | **4-part 100% local pipeline:** OS AX + **Deixis** (`0.8B`/`4B`) clicker + **1-forward-pass logprob Decision Model** (`Deem-4B`/`Qwen3.5`) + `VoxCPM`/Moonshine+Kokoro duplex voice. | Not formally benchmarked vs Skydive; gated by Ollama + Python capture loop. | **Brilliant local architecture** (1-pass first-token logprob scoring over labeled AX actions + visual fallback + confidence threshold); Apache-2.0; MCP + Hermes plugin. | **Slow Python capture/input stack** (`mss` + `Pillow` + `pynput`); no native Wayland; no Browser CDP; no streaming cloud Live escalation; no micro-batching. |
| **[colonelpanic8/freefall](https://github.com/colonelpanic8/freefall)** | **89★** · OSS | Rust + Kotlin + WebRTC. Linux/Win/Android. | Unofficial third-party client speaking OpenAI Skydive's WebRTC protocol. | Same as OpenAI Skydive. | Proves Rust + WebRTC + cross-OS click-through hint overlays work cleanly on Linux/Windows/Android. | **Tied to OpenAI's closed backend** (fragile to protocol/ToS blocks); not an open-model agent. |
| **[Rikinshah787/open-skydive](https://github.com/Rikinshah787/open-skydive)** | **23★** · MIT/Apache-2.0 | **Pure Rust** (macOS 12.3+). | Single native binary; `gemini-4-live` / OpenAI Realtime + **42 ms local reflex engine** + **checked AX clicks** + **per-screen aim calibration** + Advisor model fallback + `SKILL.md` & MCP client. | Gemini Live first audio: **600–700 ms**, tool call **~500 ms**; Reflex **42 ms**; Unlabeled chess accuracy **50% → 91%** via aim check; named controls **0/6 → 6/6**. | **Highest engineering rigor per LOC in the cohort**; pure Rust binary; reproducible real-model probes; documented "Ideas that did not help". | macOS-only; **no AEC** (speaker echo breaks barge-in); reflex engine is color-blob only; no Background mode; no Browser CDP; no workflow compiler. |
| **[abuzar0013/spacedive](https://github.com/abuzar0013/spacedive)** | **24★** · MIT | **Pure Swift** (macOS 14+, zero deps). | Native Swift + Apple `VoiceProcessingIO` **AEC** + on-device wake word ("Hey Juno") + `gemini-4-live` + AX element table + on-device OCR + nudge-filtering `Takeover.swift`. | Not speed-benchmarked; cut 14-step task cost **38%** (212k → 132k tokens) via 25k context compression. | Cleanest reference for macOS native AEC, wake word, and real `gemini-4-live` protocol quirks. | Locked strictly to `gemini-4-live`; **prompt-only safety** (bypassable by prompt injection); macOS-only; no local VLA; no Background mode; no CDP. |
| **HeyClicky** *(commercial)* | Closed (old MIT snapshot) | macOS & Windows. | Voice companion + screen annotations + vendor-curated models. | N/A (closed). | Polished companion UX & drawing overlay. | Closed source; \$20–\$100/mo tiers; vendor-controlled model routing. |

---

### 1.3 Foundational CUA Infrastructure & Research Giants (The Unexploited Arsenal)

None of the viral Skydive clones integrate the hardest-won engineering from the broader 2026 CUA stack:

| Project | Stars / License | What They Solved That Skydive Clones Missed |
|---|---|---|
| **[trycua/cua](https://github.com/trycua/cua)** (`cua-driver`, `CUA-S1`, `cua-spaces`) | **36.0k★** · MIT (Rust) | **Formally verified (TLA+)** snapshot-bound element tokens (`token.tla`, `session.tla`, `windows_typing.tla`), cross-OS background input (macOS/Win/Linux), integrated browser control, and **CUA-S1** specialized fast decision models. *Lacks:* Skydive's real-time voice/overlay/barge-in companion UX. |
| **[simular-ai/Agent-S](https://github.com/simular-ai/Agent-S)** (`Agent S4`, `arXiv:2610.28601`) | **13.2k★** · Apache-2.0 | **Tops OSWorld 2.0 at 73%** (beating frontier GPT & Opus at lower cost) by **evolving "shadow interfaces"**—small Python/code/API wrappers so the agent stops clicking spreadsheet cells or dialogs one-by-one. *Lacks:* real-time interactive voice/overlay execution. |
| **[mediar-ai/terminator](https://github.com/mediar-ai/terminator)** & **[screenpipe](https://github.com/mediar-ai/screenpipe)** | **1.7k★** MIT / **22.8k★** (Rust) | Playwright-style deterministic OS UIA/AX selectors, **workflow recorder**, and continuous local screen memory that automatically discovers recurring user workflows to automate. |
| **[bytedance/UI-TARS-desktop](https://github.com/bytedance/UI-TARS-desktop)** & **[browser-use](https://github.com/browser-use/browser-use)** | **39.6k★** Apache-2.0 / **123.7k★** MIT | Best-in-class open GUI VLM models (`UI-TARS-1.5` / `UI-TARS-2`) and stealth browser execution (**90.5%** through bot walls on Stealth Bench V2). |
| **[Steelman-Labs/dexter](https://github.com/Steelman-Labs/dexter)** (`Dexter-1-0.8B` on `Holo-3.1-0.8B`) | **271★** · Apache-2.0 | True **local System-1 VLA mouse policy**: **80–82 ms/step** warm on Apple Silicon (MLX MXFP8) and **~94 ms/step** on an RTX 3090—directly mapping video frames + pointer state to continuous mouse clicks/drags/scrolls with `enable_thinking=False`. |

---

### 1.4 Hard Empirical Lessons from Live Benchmarks (What Actually Works vs. Dead Ends)

Auditing the raw benchmark logs of `freefall`, `opensky`, `spacedive`, and `Rikinshah787/open-skydive` gives us priceless empirical rules before writing line 1 of code:

> [!IMPORTANT]
> **Empirical Laws Discovered in Dec 2026 Production Testing**
> 1. **Never trust a live multimodal model's raw pixel aim.** In `Rikinshah787/open-skydive` probes, `gemini-4-live` named the right button 6/6 times but aimed **240–440 pt off target (0/6 hits)**, and scored only **50% (32/64, worst session 0/8)** on an unlabeled chess board.
>    - **Fix A (Named UI):** Always verify/snap clicks against OS AX / Browser DOM / on-device OCR → **6/6 (100%)**.
>    - **Fix B (Unlabeled / Canvas UI):** Route pointing to a dedicated **0.8B–4B local VLA grounder** (`Dexter-1-0.8B` / `Holo-3.1` / `Deixis`) OR run a **per-screen landmark aim calibration** (pushed `gemini-4-live` from **50% → 91%**, 106/110 hits).
> 2. **Dead ends already proven NOT to help (don't waste time trying them):**
>    - Sending raw pixel coordinates instead of normalized `0–1000` (dropped accuracy to **6%**).
>    - Drawing a red ring at a missed click and asking the model to try again (zero gain).
>    - Sending duplicate frames or waiting 3 s before asking (zero gain).
>    - Calibrating aim on a *different* screen (0/5 sessions carried over).
> 3. **Real `gemini-4-live` protocol traps to design around:**
>    - `v1beta` endpoint required; `response_modalities` is `AUDIO` only (get text via `output_transcription`).
>    - Screenshots pushed on the ambient video stream during an active tool call do not reach the tool turn reliably—attach post-action frames/AX snapshots in the tool response `parts`, and use **`NON_BLOCKING` async function declarations** + `Proactive Video` properly.
>    - Every turn re-bills the full context window—aggressive **context compression at ~25k tokens** (instead of 40k) cut a 14-step task from 212k → 132k input tokens with identical quality, plus track implicit prefix cache hits.
>    - **Acoustic Echo Cancellation (AEC) is mandatory** from Day 1 (`VoiceProcessingIO` on macOS, WebRTC APM on Win/Linux); without it, barge-in fails on laptop speakers.
> 4. **Voice endpointing dominates perceived latency.** In Freefall's benchmarks, energy VAD endpointing alone added **501–542 ms** (and steady fan noise broke naive endpointing completely until a noise-escape filter was added). Speculative decoding/transcription during the trailing pause (like OpenSky's **266 ms** scroll) + native audio streaming cuts perceived wait in half.

---

## Part 2: Architectural Blueprint — How to Build the Best of Its Kind

### 2.1 Core Product Thesis: "Beat Skydive on Speed, Accuracy, Privacy, and Cost Simultaneously"

To be unequivocally the **#1 open-source real-time desktop agent**, the product cannot just be a nicer UI over `gemini-4-live` or a faster screenshot loop. It must win on **five axes at once**:

| Target Metric | OpenAI Skydive | Current OSS Best (`Freefall` / `Opensky`) | **Our Target (v1.0)** | How We Beat Both |
|---|---|---|---|---|
| **Local / Simple Action Latency** | ~200–400 ms (cloud RTT) | 266–880 ms (Whisper/VAD) | **<150 ms** (voice) / **<15 ms** (text) | Speculative streaming ASR + zero-model grammar + compiled muscle memory |
| **Semantic UI Step Latency** | ~200–350 ms (Fastest) | 1,200–2,450 ms | **15–60 ms / step** (batched) | OS AX + Browser CDP + verified micro-batches (1 LLM turn → 3–8 OS actions) |
| **Canvas / Unlabeled Pixel Step** | ~200–350 ms (Fastest) | 1,140 ms (Qwen3-VL 2B) | **80–120 ms / step** | Embedded local System-1 VLA (`Dexter-1-0.8B` / `Holo-3.1` on MLX/CUDA) + ROI crop |
| **OSWorld 2.1 Wall-Clock Time** | ~2 min (from ~11 min) | ~4–8 min | **<60–90 s** (and **higher accuracy**) | Shadow Code/API fast-path (`Agent-S4` paradigm) + AX/CDP + micro-batching |
| **Background / Dual-Work Mode** | No (steals mouse) | Freefall macOS only | **Cross-OS Background Mode** | AX/UIA/CDP window-scoped input + optional isolated virtual display/sandbox |
| **Live Voice Barge-In** | Yes (cloud WebRTC) | Broken on speakers (no AEC) / off by default | **True Full-Duplex (<500 ms TTFA)** | Hardware AEC (`VoiceProcessingIO` / WebRTC APM) + `gemini-4-live` / local duplex |
| **Packaging & Distribution** | macOS 26+ only (\$100–\$500/mo) | Unsigned DMG or heavy Electron | **Single native binary (<35 MB), signed/notarized macOS, Win, Linux** | Rust workspace core + thin native OS shells (zero Python `.venv` or Electron) |

---

### 2.2 High-Level System Architecture

```mermaid
flowchart TD
    User["User Input: Live Mic (Hardware AEC) / Global Hotkey / Text / MCP Client"] --> Router

    subgraph Core["Single Native Rust Binary (OS-Native Shells for Overlay & Capture)"]
        Router["Fast Router & Session State Machine"]

        subgraph T0["Tier 0: Deterministic (<15 ms, 0 tokens)"]
            Instant["Speculative Instant Grammar (scroll/tab/open/undo)"]
            Muscle["Compiled Workflow Cache ('Muscle Memory' + Self-Heal)"]
            Shadow["Shadow Code/API & MCP Connectors (CLI/Files/Mail/Sheets)"]
        end

        subgraph T1["Tier 1: Semantic Fast-Path (15-60 ms, 0 pixels)"]
            AX["Native AX/UIA/AT-SPI2 Snapshot + Formal Element Tokens"]
            CDP["Browser CDP / Extension DOM Bridge (Existing Profile)"]
            Batch["Speculative Micro-Batch Runner + Event-Driven Wait/Verify"]
        end

        subgraph T2["Tier 2: Local System-1 Vision (80-150 ms, Local GPU/ANE)"]
            Capture["Zero-Copy GPU Capture (ScreenCaptureKit / DXGI / PipeWire) + Dirty-Rect Diff"]
            VLA["Embedded System-1 VLA (Dexter-1 / Holo-3.1-0.8B / Deixis) + Native OCR"]
        end

        subgraph T3["Tier 3: 1-Pass Decision Gate (100-350 ms)"]
            Decider["Calibrated Decision Model (CUA-S1 / Local Logprob / Jev / Decisions API)"]
        end

        subgraph T4["Tier 4: Live Multimodal & Deep Planner (500-1300 ms)"]
            Live["Bidirectional Live Stream (Gemini 4 Live / OpenAI RT / Local Omni)"]
            Advisor["Frontier / Coding Advisor Escalation (Only When Stuck)"]
        end

        Safety["Deterministic Safety Firewall & Policy Engine (Code-Enforced, Not Prompt-Enforced)"]
        Overlay["120 fps Click-Through Native Overlay (Act Cursor, Guide Spotlights, Review Pill)"]
        Kill["Kernel/OS Event Tap (Physical Mouse Yield + Esc x2 Instant Abort)"]
    end

    Router --> T0
    Router --> T1
    Router --> T2
    Router --> T3
    Router --> T4

    T0 --> Safety
    T1 --> Safety
    T2 --> Safety
    T4 --> T1
    T4 --> T2
    T3 --> Safety
    Safety --> Overlay
    Safety --> Batch
    Kill --> Safety
```

---

### 2.3 The 7 Engineering Pillars That Create an Unbeatable Moat

#### Pillar 1: Single Native Compiled Core (Zero Python / Zero Electron)
- **Language:** **Rust** workspace (`core`, `capture`, `ax`, `cdp`, `input`, `audio`, `vla`, `live`, `safety`, `mcp`, `eval`) with minimal native OS bridges:
  - **macOS:** Swift / `objc2` bridge for `ScreenCaptureKit`, `AXUIElement`, `CGEvent`/`CGEventTap`, Apple `Vision` OCR, `AVAudioEngine` (`VoiceProcessingIO` AEC), and native `NSWindow`/`CoreAnimation` overlay.
  - **Windows:** `windows-rs` for `Windows.Graphics.Capture` / `DXGI Desktop Duplication`, `IUIAutomation`, `SendInput` / `WH_MOUSE_LL`, WinRT OCR, WebRTC APM AEC, and `WS_EX_LAYERED | WS_EX_TRANSPARENT` overlay.
  - **Linux:** `ashpd` (`xdg-desktop-portal` ScreenCast + RemoteDesktop) + PipeWire + AT-SPI2 + X11 XTEST/Wayland `uinput` fallback + layer-shell overlay.
- **Why this matters:** Freefall's Python brain + WebSocket + `.venv` hurts install conversion, startup time, memory footprint, and packaging. OpenSky's Electron shell burns 300+ MB RAM and adds IPC jitter. A single signed Rust binary starts in **<150 ms**, uses **<40 MB idle RAM**, and makes cross-OS delivery clean.

#### Pillar 2: 5-Tier Cascading Execution Engine (Fastest Correct Layer Wins)
Every user intent cascades downward *only* as far as needed:
1. **Tier 0 — Instant Grammar, Compiled Workflows & Shadow Interfaces (<15 ms):**
   - **Speculative Voice Grammar:** While local streaming ASR (`whisper.cpp` / `sherpa-onnx` Moonshine / `gemini-transcribe-live-1`) emits partial transcripts during the trailing pause, match deterministic navigation/editing commands (`scroll`, `next tab`, `mute`, `open X`, `undo`, `again`).
   - **Shadow Code & MCP Tools (`Agent-S4` principle):** Never click 30 spreadsheet cells or drag 15 Finder files. Expose structured local tools (shell/Python sandbox, filesystem, clipboard, app AppleScript/COM, and user-configured **MCP servers**) directly to the planner. If a task can be done in 1 API/script call instead of 25 clicks, we finish **20× faster than Skydive** with **100% accuracy**.
   - **Compiled "Muscle Memory" Cache:** Whenever a multi-step UI task succeeds cleanly, distill its verified trace into a parameterized local **Playbook** (`app + URL/window signature + semantic AX/CDP selectors + post-condition assertions`). Next time the user invokes it, replay deterministically at OS speed; if any assertion fails (UI redesigned), seamlessly hand the current state back to Tier 4 to self-heal and update the playbook.
2. **Tier 1 — Formally Safe Semantic AX + Browser CDP (15–60 ms, Background-Capable):**
   - **OS Accessibility Tree (`AXUIElement` / UIA / AT-SPI2):** Incremental tree diffing (only send changed subtrees since last snapshot). Assign short monotonic **snapshot-bound tokens** (`s42:17`) with strict staleness validation (inspired by `trycua/cua`'s TLA+ `token.tla` / `session.tla` specs) so the agent can *never* click a stale shifted button.
   - **Native Browser CDP Bridge:** Connect to the user's running Chromium/Edge/Arc browser (via opt-in remote debugging / lightweight companion extension) for instant DOM/a11y queries, element refs, form fill, tab management, and navigation—eliminating 90% of vision calls on web workflows.
   - **True Background Execution:** When targeting a supported app or browser tab, dispatch semantic actions (`AXPress`, `AXSetValue`, CDP `Input.dispatch*`, window-scoped events) **without moving the user's physical pointer or stealing foreground focus**.
3. **Tier 2 — Embedded Sub-100 ms Local System-1 VLA & GPU Capture (80–150 ms):**
   - **Zero-Copy Capture + Dirty-Rect Differencing:** GPU frame comparison (`Metal` / `D3D11` / compute shader) produces exact changed bounding boxes. Idle screens send **0 frames**; animated ads/banners in static rects get suppressed (using Freefall's lesson on busy-screen frame gating); active interactions send tight **ROI crops** for 4× fewer vision tokens and higher effective resolution.
   - **Local System-1 Grounder (`Dexter-1-0.8B` / `Holo-3.1-0.8B` / `Deixis-0.8B`):** Run quantized weights natively via `mlx-rs` / `candle` / `llama.cpp` / ONNX Runtime directly inside or alongside the daemon (~80 ms/step on Apple Silicon, ~94 ms on RTX 3090). When a planner says `click("blue export icon inside Figma toolbar")`, Tier 2 resolves exact `(x, y)` locally in ~80 ms—replacing 1,500 ms cloud VLM pointing and completely fixing `gemini-4-live`'s 240–440 pt aiming error!
   - **Native On-Device OCR (`VNRecognizeTextRequest` / WinRT OCR):** Runs in ~15–30 ms to supply exact text bounding boxes for apps with broken Accessibility trees (Electron apps, games, PDFs, remote VNC/Citrix).
4. **Tier 3 — 1-Forward-Pass Calibrated Decision Gate (100–350 ms):**
   - Bounded binary/multiple-choice questions should never burn autoregressive reasoning tokens:
     - *Is this utterance directed at the agent or background speech?*
     - *Did the previous micro-batch achieve its goal?*
     - *Is the remaining speculative plan stale after an unexpected popup?*
     - *Does this action cross a semantic risk threshold?*
   - Route to a 1-pass logprob scorer (local `CUA-S1` / `Deem-4B` / `Qwen3.5-2B` or cloud OpenAI Decisions / TypeSafe `Jev`), executing **concurrently** with action streaming (so visual pointer preview renders while safety verifies).
5. **Tier 4 — Full-Duplex Multimodal Streaming Brain + Stuck-Advisor (500–1300 ms):**
   - **Primary Live Engine:**
     - **Cloud Realtime:** `gemini-4-live` (`v1beta`, `MINIMAL` for lowest latency or `LOW` background reasoning, `NON_BLOCKING` async function calls, `Proactive Video`, 25k-token sliding context compression, session resumption + GoAway handling), OpenAI `gpt-realtime-2.1`, and OpenRouter/custom realtime adapters.
     - **Turn-Based Frontier Planners (for high-IQ complex tasks):** Stream line-by-line micro-batches from Claude, GPT-6.x, Gemini 4, DeepSeek, or local `Qwen3-VL` / `Qwen4` / `UI-TARS-2` via Ollama/vLLM/MLX—including zero-API-key CLI adapters (Codex CLI / Claude Code) where users want subscription billing.
   - **Advisor Escalation:** Just like Rikinshah's verified pattern, only wake a heavy reasoning model when a click fails twice, screen diff is empty, or `done` isn't corroborated by post-state—keeping routine steps lightning-fast while retaining frontier-grade recovery.

#### Pillar 3: Speculative Micro-Batching & Event-Driven Synchronization
This is our **single biggest end-to-end speed multiplier over Skydive**:
- Instead of 1 network round-trip per atomic event (`click` → RTT → `type` → RTT → `press Enter` → RTT), the planner emits a **verified micro-batch** streamed line-by-line:
  ```json
  [
    {"op": "focus_or_click", "target": {"ax": "s12:4", "label": "Search", "vla_hint": "top search bar"}},
    {"op": "type", "text": "Q4 revenue deck", "clear_first": true},
    {"op": "key", "combo": "Return"},
    {"op": "wait_for", "any": [{"ax_changed": true}, {"frame_diff_pct": 1.5}], "timeout_ms": 1500}
  ]
  ```
- Each line executes **the instant its JSON line finishes streaming**.
- **Zero blind sleeps:** Synchronization listens directly to OS AX notifications (`AXValueChanged`, `AXWindowCreated`, `AXFocusedUIElementChanged`), CDP `DOMContentLoaded`/mutation events, and GPU frame-diff settle detection.
- **Abort-on-divergence:** If step 1 fails verification (e.g., unexpected modal appeared or target moved), the daemon halts the rest of the batch in <5 ms and returns the fresh AX diff + ROI crop immediately.

#### Pillar 4: True Full-Duplex Voice with Hardware AEC & Barge-In
- **macOS:** Use Apple's `AVAudioEngine` with `setVoiceProcessingEnabled(true)` (`VoiceProcessingIO`) for hardware-grade acoustic echo cancellation, noise suppression, and AGC.
- **Windows / Linux:** Embed `webrtc-audio-processing` (Rust bindings to WebRTC APM AEC3 + NS).
- **Hybrid VAD + Speculative Endpointing:** Combine Silero VAD (or neural endpointing) with steady-noise adaptation (so laptop fans never hang endpointing) and speculative local command matching during the 250–350 ms silence window.
- **Barge-in guarantee:** Speaking while the agent talks or acts immediately cancels TTS playback, interrupts active generation, and steers the running task mid-flight (*"Wait, pick the second result instead"*).

#### Pillar 5: Code-Enforced Safety, Privacy & Dual-Mode UX
> [!CAUTION]
> **Never rely on system-prompt safety alone.** Prompt injection inside a webpage or email can trivially override "ask the user before sending" instructions (a weakness we audited in `spacedive`). All safety invariants must be enforced in the compiled Rust daemon.

1. **Pre-Capture Privacy Masking (Zero-Trust Pixels):**
   - Automatically detect and blackout secure text fields (`AXSecureTextField` / `IsPassword`), macOS Keychain / Windows UAC prompts, known password managers (1Password, Bitwarden, Keychain Access, KeePassXC), and user-configured private windows/tabs *in GPU memory before encoding or leaving the process*.
   - Strict **Local-Only Mode** guarantee: binds only to `127.0.0.1`, refuses redirects/proxies, writes zero screenshots/audio to disk.
2. **Deterministic Action Risk Firewall:**
   - **Tier Green (Auto):** Focus, scroll, read, navigate, copy, open benign apps, overlay annotations.
   - **Tier Yellow (Auto + Instant Undo Toast):** Typing in non-sensitive fields, moving/renaming workspace files, clicking standard UI buttons.
   - **Tier Red (Mandatory Local Pause + Overlay Review Card):** Sending emails/Slack/SMS/DMs, deleting files/data, financial/checkout/payment clicks, credential entry, system settings changes, destructive shell commands (`rm`, `sudo`, `curl | sh`, `git push --force`). Displays the exact target spotlight + action summary with `Continue` / `Cancel` / `Esc×2` (plus optional voice *"confirm"* / *"cancel"*).
3. **Zero-Latency Human Sovereignty:**
   - Low-level event tap distinguishes intentional human mouse movement from accidental desk nudges (>25 px velocity vector), immediately yielding control.
   - **Double-`Esc`** (or global panic chord) aborts execution and explicitly posts `KeyUp` for all tracked modifiers (`Cmd`/`Ctrl`/`Shift`/`Alt`) so keys never stick.
4. **Four Seamless UX Modes:**
   - **Guide Mode** (draw 120 fps arrows, pulsing rings, numbered steps, and spoken coaching—never touches input).
   - **Background Mode** (default for supported apps/browsers—acts silently without moving your cursor).
   - **Drive Mode** (full foreground control with animated companion pointer + live status pill).
   - **Dry-Run / Replay Mode** (simulate + inspect 6-clock timing traces).

#### Pillar 6: Bidirectional MCP Ecosystem & Open Extensibility
- **As an MCP Server:** Any coding or general agent (Claude Code, Codex, Cursor, Windsurf, Antigravity, Hermes) gets our ultra-fast Tier 0–2 engine (`observe_diff`, `run_batch`, `vla_locate`, `guide_highlight`, `run_playbook`) behind the same safety firewall.
- **As an MCP Client + `SKILL.md` Runtime:** Loads community `SKILL.md` playbooks (progressive disclosure—names/descriptions only in prompt) and connects to stdio/HTTP MCP servers so our voice agent uses direct APIs whenever available.

#### Pillar 7: Public, Reproducible Benchmarking From Week 1
Adopt the best engineering discipline we saw in `freefall` and `Rikinshah787/open-skydive` and push it further:
- **6-Clock Telemetry (`JSONL` trace per run):** `t_speech_end → t_endpoint → t_feedback → t_pointer → t_action_dispatched → t_ui_settled → t_done`.
- **4-Track CI Benchmark Suite:**
  1. **Offline Latency Microbench** (deterministic simulated desktop + noisy audio fixtures: fan, cough, mid-sentence pause, busy animated banner).
  2. **Grounding Accuracy Suite** (named AX controls + unlabeled chess/canvas grid + **ScreenSpot-Pro** high-res professional software slice).
  3. **Live Real-Model Probes** (real `gemini-4-live`, `gpt-realtime-2.1`, local `Dexter-1-0.8B` + `Qwen3-VL` runs tracking latency, hit rate, and dollar cost).
  4. **End-to-End Task Suite** (automated **OSWorld 2.1** & **CUA-Bench Work** subsets comparing wall-clock time, success %, and \$/task directly against OpenAI Skydive, Freefall, and OpenSky).

---

## Part 3: Detailed Phased Execution Roadmap

### Phase 0: Foundation & Repo Architecture (Weeks 1–2)
**Goal:** Establish the Rust monorepo, IPC protocol, 6-clock telemetry, and CI harness before writing agent logic.
- [ ] Initialize Cargo workspace:
  - `crates/core` (protocol, state machine, micro-batch schema, 6-clock telemetry, safety firewall)
  - `crates/platform-macos` (Swift/ObjC2 FFI: `ScreenCaptureKit`, `AXUIElement`, `CGEventTap`, `VoiceProcessingIO`, `NSWindow` overlay, Vision OCR)
  - `crates/platform-win` & `crates/platform-linux` (trait stubs → filled in Phase 4)
  - `crates/cdp` (Chromium DevTools Protocol client + optional MV3 extension bridge)
  - `crates/brain` (model router, streaming parser, live API WebSocket clients, local VLA/decider runners)
  - `crates/mcp` (MCP server + client)
  - `crates/bench` (offline deterministic desktop simulator + real-model probes)
- [ ] Define versioned internal protocol & snapshot-token invariants (write lightweight formal state-machine property tests for token invalidation, kill-switch modifier release, and safety-gate bypass resistance).
- [ ] **Exit Gate:** `cargo test` passes simulated 6-clock benchmark; kill-switch releases all held keys in <5 ms; native overlay renders at 120 fps with <2% CPU.

### Phase 1: Ultra-Fast macOS Native Core + Tier 0/1 Fast Paths (Weeks 3–5)
**Goal:** Deliver a usable, blazing-fast macOS app (signed & Apple-notarized DMG) that already beats Freefall & OpenSky on semantic and browser tasks.
- [ ] **Capture & Privacy:** Zero-copy `ScreenCaptureKit` capture with GPU dirty-rect diffing, busy-region suppression, window cropping, and automatic `SecureFieldMask` + password-manager redaction.
- [ ] **Semantic Engine:** Incremental `AXUIElement` extractor with snapshot-bound tokens (`sN:idx`), `AXPress`/`AXSetValue` background execution, and Apple Vision OCR fallback (~20 ms).
- [ ] **Browser CDP Fast Path:** Auto-attach to Chrome/Arc/Edge (opt-in) for DOM/a11y refs, instant clicks/types/tabs, and background web tasks.
- [ ] **Micro-Batch Runner:** Stream line-by-line action plans with event-driven `wait_for` (`AX` notifications, CDP events, GPU frame-diff settle)—zero fixed sleeps.
- [ ] **Tier 0 Instant Commands + MCP:** Local command grammar + MCP server/client + `SKILL.md` loader.
- [ ] **Safety Firewall & Overlay UI:** Native menu-bar app, floating command bar, companion pointer, Guide Mode drawing layer (arrows/rings/labels), and Red-tier confirmation pill.
- [ ] **Exit Gate:** Semantic click **<40 ms**, Browser CDP multi-step form **<300 ms total**, offline microbench **2×–4× faster** than Freefall baseline, signed/notarized macOS `.dmg` passes Gatekeeper cleanly.

### Phase 2: Full-Duplex Voice (AEC) + Live Multimodal Streaming (Weeks 6–8)
**Goal:** Match and surpass Skydive's real-time voice-and-screen experience with working speaker barge-in and multi-provider choice.
- [ ] **Hardware Audio Pipeline:** `AVAudioEngine` `VoiceProcessingIO` AEC + adaptive Silero VAD with fan/cough noise escape + speculative local Whisper/Moonshine streaming for <150 ms Tier-0 voice commands.
- [ ] **Live Streaming Adapters:**
  - `gemini-4-live` (`v1beta`, `NON_BLOCKING` async tool calls, `Proactive Video`, 25k sliding context compression, tool-response frame attachment, session resumption).
  - `gpt-realtime-2.1` + OpenAI-compatible/Anthropic/DeepSeek/Ollama streaming planners + zero-key Codex/Claude Code CLI modes.
- [ ] **Barge-In & Live Steering:** Mid-action voice interruption cancels queued batch steps cleanly, stops TTS within <30 ms, and injects steering delta without losing context.
- [ ] **Aim Verification Layer:** Automatic AX/OCR snapping for named targets + per-screen landmark aim check fallback for cloud live models.
- [ ] **Exit Gate:** End-of-speech to first spoken audio **<600 ms** on `gemini-4-live`; speaker barge-in works reliably without headphones; named control hit rate **>98%**.

### Phase 3: Local System-1 VLA (`Dexter`/`Holo-3.1`) + 1-Pass Decision Gate + Muscle Memory (Weeks 9–12)
**Goal:** Unlock **sub-100 ms pixel-level control**, 100% offline capability, and **faster-than-Skydive** end-to-end task completion.
- [ ] **Embedded Local System-1 Grounder:** One-click managed download & native MLX/Metal (macOS) + CUDA/llama.cpp (Win/Linux) inference for `Dexter-1-0.8B` (`Holo-3.1-0.8B` MXFP8) and `Deixis-0.8B/4B`—no external Python server setup required.
- [ ] **Tier 3 Decision Gate:** Integrate local 1-pass logprob decider (`CUA-S1` / `Qwen3.5-2B`) + optional cloud Decisions API (`Jev` / OpenAI Decisions) running in parallel with streaming plans.
- [ ] **Compiled Workflow Cache ("Muscle Memory") & Shadow Code Tools:**
  - Record successful agent runs (or user demonstrations) into deterministic, parameterized Playbooks with AX/CDP/VLA fallback selectors and post-condition verification.
  - Enable safe sandboxed Shadow Code execution (Python/shell/app scripting for batch file, spreadsheet, and data operations) inspired by Agent S4.
- [ ] **Advisor Escalation:** Automatic handoff to a frontier reasoning model only on repeated verification failures.
- [ ] **Exit Gate:** Local System-1 grounding **<100 ms/step** on Apple Silicon; unlabeled chess/ScreenSpot-Pro accuracy **>90%** (local VLA); OSWorld 2.1 subset average task time **<90 s** (beating Skydive's ~2 min) at **<1/5th the token cost**.

### Phase 4: True Cross-Platform Parity (Windows & Linux) + Community Launch (Weeks 13–16)
**Goal:** Capture the massive Windows & Linux desktop audience Skydive completely ignored.
- [ ] **Windows Native Backend:** `DXGI Desktop Duplication` + `IUIAutomation` (background-capable) + `SendInput`/`WH_MOUSE_LL` + WinRT OCR + WebRTC APM AEC + signed `.exe`/`.msi` (passing Smart App Control).
- [ ] **Linux Native Backend:** `xdg-desktop-portal` (ScreenCast + RemoteDesktop) + PipeWire + AT-SPI2 + Wayland/Hyprland/GNOME/X11 tested matrix + AppImage/deb/rpm/AUR.
- [ ] **Public Launch Assets:** Publish reproducible benchmark leaderboard comparing our v1.0 vs. OpenAI Skydive, Freefall, OpenSky, and Localdive (latency, accuracy, RAM, cost/task), interactive `--demo` playground (zero API key), and plugin/Playbook registry.

---

## Part 4: Risk Register & Engineering Mitigations

| Risk | Severity | Concrete Mitigation |
|---|---|---|
| **OS Permission Friction (macOS TCC / Windows Smart App Control / Wayland Portals)** | High | Budget early for **Apple Developer ID notarization** + **Windows EV/Trusted Signing** (Opensky proved signed builds dramatically boost adoption); ship a `doctor` diagnostic flow with deep links to exact OS settings panes. |
| **Prompt Injection via On-Screen Content** | Critical | All risky actions are intercepted by the **Rust Policy Engine** inspecting actual OS targets/URLs/commands—never trusting the model's self-reported risk level. Show exact target bounding box + action summary on overlay before execution. |
| **Coordinate Drift Across Retina / Multi-Monitor / DPI Scaling** | High | Canonicalize all coordinates in normalized `0–1000` per-capture-region space with explicit display geometry + scale factor metadata; unit-test multi-display mixed-DPI coordinate mapping in CI. |
| **Token Cost Blowup on Continuous Video** | Medium | Never stream ambient 4K frames: dirty-rect frame gating + busy-banner suppression + ROI window crops + 25k-token sliding context compression + Tier 0/1 semantic bypass (zero video tokens for 80% of steps). |
| **Scope Creep Trying to Train Frontier Models** | Medium | **Do not train a frontier omni model from scratch.** Stay strictly model-agnostic at the top (Tier 4), ride rapid open-weights progress (`Holo-3.1`/`Dexter-1`/`Deixis`/`UI-TARS-2`/`Qwen4`/`CUA-S1`) at Tiers 2–3, and differentiate on the **systems architecture** (native speed, AX/CDP fast paths, micro-batching, AEC, safety, muscle memory). |

---

## Part 5: Decisions Needed Before Starting Phase 0

Before scaffolding the codebase, let's lock in four product choices:

1. **Project Name & License:** MIT or Apache-2.0 (Apache-2.0 gives explicit patent grant, great for enterprise adoption; MIT maximizes viral contributor friendliness like Freefall/Opensky).
2. **Phase 1 OS Strategy:** Ship **macOS-first** (Weeks 1–8) for maximum velocity and polish before Windows/Linux in Phase 4, or build the **Windows backend in parallel** from Phase 1?
3. **Browser Strategy:** Start with **Chrome/Chromium CDP** (auto-connect or lightweight companion extension) for existing signed-in profiles, or also bundle an isolated stealth browser mode?
4. **Build vs. Leverage Existing Crates:** Build our native Rust daemon clean-sheet (cleanest license & architecture for our 5-tier design), or evaluate reusing battle-tested MIT Rust crates from `trycua/cua` / `mediar-ai/terminator` for the OS Accessibility layer?

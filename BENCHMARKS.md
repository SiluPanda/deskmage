# opendive benchmarks

Reproducible latency numbers, regenerated with:

```sh
cargo run --release -p opendive-bench -- --update-benchmarks-md BENCHMARKS.md
```

The command writes everything between the `BEGIN GENERATED` / `END GENERATED` markers
below. To change those numbers, change the harness (`crates/bench`) or the product code,
never the text. Every run is also written as JSON Lines to `bench-results/latest.jsonl`.

## The six clocks

Every turn records six timestamps. A voice turn measures from the true end of speech; a
typed command measures from the moment it is submitted.

| clock | when it is marked |
|---|---|
| `endpoint` | the endpointer decides the user has finished speaking |
| `feedback` | the first visible response: the overlay pill switches to Act / Guide |
| `pointer` | the companion pointer lands on the first target (equals `action` in background mode) |
| `action` | the first action is dispatched to the OS |
| `ui_settled` | the screen has stopped changing after the last action (frame-diff quiescence) |
| `done` | the batch result is returned |

## What is real and what is modelled (Phase 0)

Every component that decides or acts runs the same code the daemon runs:

- the micro-batch runner;
- the risk firewall;
- snapshot-token checks;
- event-driven `wait_for` / `expect`;
- the dirty-tile frame pipeline with busy-region suppression;
- the noise-robust endpointer;
- the Esc×2 kill switch.

Their inputs are modelled:

- **Desktop.** A deterministic simulated app with modelled accessibility latencies, app
  reaction time and a 60 Hz repaint. The values are listed in the generated section.
- **Microphone.** Synthetic formant speech, calibrated to its active speech level, over
  room noise, a steady fan, or a cough.
- **ASR and planner.** Partial transcripts lag the audio by a fixed delay, and the planner
  round trip is a fixed constant.

So these numbers measure opendive's own overhead and decisions under modelled conditions.
They are not end-to-end timings on real apps; those arrive with the Phase 1 macOS backend.
Comparisons with other projects' published numbers are indicative only, because they
come from different harnesses.
<!-- BEGIN GENERATED: opendive-bench -->
_Generated 2026-12-16 20:38 UTC by `cargo run --release -p opendive-bench -- --update-benchmarks-md BENCHMARKS.md` on Apple M4 · macOS 26.7.3 · rustc 1.100.1 (20ddd0171 2026-11-25) · release build · 20 runs per variant, 100 per sweep level · seed 1._

### 6-clock turn latency

Milliseconds after the **true end of speech**, `p50 / p90` over successful runs.

| scenario | variant | endpoint | feedback | pointer | action | ui_settled | done | ok |
|---|---|---:|---:|---:|---:|---:|---:|---|
| `quiet_screen` | opendive | 311.2 / 317.4 | 311.3 / 317.4 | 314.6 / 320.7 | 314.6 / 320.7 | 499.8 / 511.3 | 499.8 / 511.3 | 20/20 |
| `busy_banner` | opendive | 313.5 / 316.3 | 313.6 / 316.4 | 316.8 / 320.6 | 316.8 / 320.6 | 498.1 / 515.2 | 498.1 / 515.2 | 20/20 |
| `busy_banner` | no busy-region suppression | 313.6 / 316.3 | 313.6 / 316.4 | 317.1 / 321.0 | 317.0 / 321.0 | — | 1824.2 / 1828.7 | 20/20 |
| `fan_endpointing` | opendive | 307.1 / 313.3 | 307.1 / 313.3 | 312.6 / 318.2 | 312.5 / 318.2 | 500.2 / 509.6 | 500.2 / 509.6 | 20/20 |
| `fan_endpointing` | naive energy VAD (-40 dBFS, 300 ms hangover) | — | — | — | — | — | — | 0/20 (20× no_endpoint) |
| `cough_endpointing` | opendive | 311.3 / 319.8 | 311.3 / 319.8 | 316.0 / 322.9 | 316.0 / 322.9 | 496.1 / 514.7 | 496.1 / 514.7 | 20/20 |
| `cough_endpointing` | naive energy VAD (-40 dBFS, 300 ms hangover) | 533.3 / 539.3 | 533.3 / 539.3 | 537.3 / 544.0 | 537.3 / 544.0 | 723.2 / 728.9 | 723.2 / 728.9 | 20/20 |
| `mid_sentence_pause` | opendive | 238.9 / 257.2 | 238.9 / 257.2 | 242.0 / 260.4 | 242.0 / 260.4 | 438.3 / 457.2 | 438.3 / 457.2 | 20/20 |
| `mid_sentence_pause` | naive energy VAD (-40 dBFS, 300 ms hangover) | — | — | — | — | — | — | 0/20 (20× premature) |

`—` = no successful run reached that clock (see **ok**); in the `ui_settled` column alone it means the screen never settled before the 1.5 s final-settle timeout, so the turn ended on the timeout.

- `quiet_screen` — "click new note" in a quiet room on a static screen (Tier 0 plan: press the New Note button in the background)
- `busy_banner` — same command while an animated banner changes every frame; ui_settled must ignore the banner
- `fan_endpointing` — same command over a steady -38 dBFS fan
- `cough_endpointing` — same command, then a cough 80 ms after the last word
- `mid_sentence_pause` — "search for … trip ideas" with a 600 ms thinking pause after "for" (4-step batch: focus, type, Return, wait_for)

### Endpointing margin under a steady fan

"click new note" at a -24 dBFS active speech level (±2 dB per run) over a steady fan, 100 runs per row, identical audio for both VADs. **ok** = the turn ended after the speaker finished · **early** = it ended while they were still talking (cut off) · **never** = it never ended. Latency is the decision time after the true end of speech in sample time (no microphone buffer or processing time).

| fan | nominal SNR | opendive ok / early / never | opendive p50 / p90 | naive VAD ok / early / never |
|---:|---:|---|---:|---|
| -50 dBFS | 26 dB | 100 / 0 / 0 | 301.9 / 312.9 ms | 100 / 0 / 0 |
| -44 dBFS | 20 dB | 100 / 0 / 0 | 301.0 / 309.4 ms | 100 / 0 / 0 |
| -41 dBFS | 17 dB | 100 / 0 / 0 | 299.4 / 308.4 ms | 3 / 0 / 97 |
| -38 dBFS | 14 dB | 100 / 0 / 0 | 299.4 / 307.2 ms | 0 / 0 / 100 |
| -35 dBFS | 11 dB | 100 / 0 / 0 | 297.7 / 306.1 ms | 0 / 0 / 100 |
| -32 dBFS | 8 dB | 100 / 0 / 0 | 294.2 / 302.7 ms | 0 / 0 / 100 |
| -29 dBFS | 5 dB | 100 / 0 / 0 | 289.4 / 299.8 ms | 0 / 0 / 100 |
| -26 dBFS | 2 dB | 99 / 1 / 0 | 284.9 / 296.7 ms | 0 / 0 / 100 |

opendive ended all 100 turns correctly at every level down to 5 dB nominal SNR. At 2 dB it cut the speaker off in 1/100 runs — the voicing detector loses syllables in the noise; a learned VAD is the planned fix (PLAN.md Pillar 4). The naive VAD never ended a single turn at any fan level from -38 dBFS up (its threshold is a fixed -40 dBFS).

### Kill switch (Esc×2 → modifiers released)

Simulated physical Esc×2 — fed to the same watchdog entry point the CGEventTap callback uses — during a drive-mode drag holding Option and the left button. Wall-clock; the release is synchronous, so every key-up and button-up is posted before the second Esc's handler returns.

| metric | p50 | p90 | max | gate |
|---|---:|---:|---:|---|
| second Esc → every held key & button released | 27.2 µs | 32.4 µs | 100.5 µs | < 5 ms ✅ |
| second Esc → running batch returned `aborted` | 0.07 ms | 0.08 ms | 0.21 ms | — |

Runs passing every check (all released, no pointer events after the release, batch aborted with `double_escape`, next agent batch refused until a human re-arms): 20/20.

### Micro-batch execution

The PLAN.md 4-step batch (focus_or_click by ref, type, Return, wait_for ax_changed | frame_diff_pct), against the simulated desktop, from batch start (`t=0`).

| metric | p50 | p90 |
|---|---:|---:|
| first action dispatched | 3.9 ms | 5.4 ms |
| batch done (4 steps, then the final UI settle) | 200.0 ms | 204.8 ms |

With a **modeled** 600 ms planner round trip: one round trip for the batch ≈ 800 ms vs one per step ≈ 2600 ms (3.3× faster).
Successful runs: 20/20.

### Against published reference numbers

Freefall's figures are from its own published benchmark as quoted in the competitive audit (PLAN.md §1); they are **not** re-measured here. opendive's figures come from the offline simulator above — modeled platform latencies and synthetic audio — so treat the ratios as indicative until real-device measurements land in Phase 1.

| metric | Freefall (published) | opendive (this run, p50) | ratio |
|---|---:|---:|---:|
| instant command: end of speech → first action | 878 ms | 315 ms | 2.8× faster |
| endpoint detection (quiet room) | 542 ms | 311 ms | 1.7× faster |
| endpoint under steady fan noise | naive endpointing hung until a noise-escape filter was added | 307 ms | — |
| multi-step search (end of speech → first action) | 2058 ms (`search` p50, LLM-planned) | 242 ms (Tier 0 plan) | not like-for-like |

<details><summary>Modeled inputs for this run</summary>

| parameter | value |
|---|---|
| microphone buffer latency (added to every endpoint) | 10 ms |
| streaming-ASR partial lag (drives the semantic hold) | 150 ms |
| AX tree walk | 2ms + 20µs/element |
| AX attribute round trip | 300µs |
| AXPress / AXSetValue round trip | 1ms |
| app reaction before the UI changes | 16ms |
| UI animation after a structural change | 120ms |
| simulated display refresh | 60 Hz |
| planner round trip (micro-batch comparison only) | 600 ms |

</details>
<!-- END GENERATED: opendive-bench -->

//! Markdown / JSONL reporting.

use std::fmt::Write as _;

use deskmage_core::telemetry::{Clock, LatencyStats};

use crate::scenarios::{BenchConfig, QuickRow, ScenarioReport, SweepOutcome, SweepRow, Variant};
use crate::sim::SimConfig;

pub const BEGIN_MARKER: &str = "<!-- BEGIN GENERATED: deskmage-bench -->";
pub const END_MARKER: &str = "<!-- END GENERATED: deskmage-bench -->";

/// Published reference numbers (not re-measured here).
pub const FREEFALL_INSTANT_COMMAND_MS: f64 = 878.0;
pub const FREEFALL_VAD_ENDPOINT_MS: f64 = 542.0;
pub const FREEFALL_SEARCH_P50_MS: f64 = 2058.0;

#[derive(Clone, Debug, Default)]
pub struct Environment {
    pub machine: String,
    pub os: String,
    pub rustc: String,
    pub profile: &'static str,
    pub date: String,
}

fn cmd(program: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new(program)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Civil date from days since the Unix epoch (Howard Hinnant's algorithm).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

impl Environment {
    pub fn detect() -> Self {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let (y, m, d) = civil(secs.div_euclid(86_400));
        let tod = secs.rem_euclid(86_400);
        let machine = cmd("sysctl", &["-n", "machdep.cpu.brand_string"])
            .or_else(|| cmd("uname", &["-m"]))
            .unwrap_or_else(|| "unknown".into());
        let os = match (
            cmd("sw_vers", &["-productName"]),
            cmd("sw_vers", &["-productVersion"]),
        ) {
            (Some(n), Some(v)) => format!("{n} {v}"),
            _ => cmd("uname", &["-sr"]).unwrap_or_else(|| "unknown".into()),
        };
        Self {
            machine,
            os,
            rustc: cmd("rustc", &["--version"]).unwrap_or_else(|| "unknown".into()),
            profile: if cfg!(debug_assertions) {
                "debug"
            } else {
                "release"
            },
            date: format!(
                "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
                tod / 3600,
                (tod % 3600) / 60
            ),
        }
    }
}

fn ms(us: i64) -> f64 {
    us as f64 / 1000.0
}

fn clock_stats(v: &Variant, c: Clock) -> Option<LatencyStats> {
    let samples: Vec<f64> = v
        .records
        .iter()
        .filter(|r| r.notes.get("status").and_then(|s| s.as_str()) == Some("ok"))
        .filter_map(|r| r.get(c))
        .map(ms)
        .collect();
    LatencyStats::from_samples(&samples)
}

fn note_stats(v: &Variant, key: &str) -> Option<LatencyStats> {
    let samples: Vec<f64> = v
        .records
        .iter()
        .filter_map(|r| r.notes.get(key).and_then(|x| x.as_f64()))
        .collect();
    LatencyStats::from_samples(&samples)
}

pub(crate) fn cell(s: Option<LatencyStats>) -> String {
    match s {
        Some(s) => format!("{:.1} / {:.1}", s.p50, s.p90),
        None => "—".into(),
    }
}

fn status_summary(v: &Variant) -> String {
    let n = v.records.len();
    let ok = v.successes();
    if ok == n {
        return format!("{ok}/{n}");
    }
    let mut kinds: Vec<(String, usize)> = Vec::new();
    for r in &v.records {
        let s = r
            .notes
            .get("status")
            .and_then(|x| x.as_str())
            .unwrap_or("?")
            .to_string();
        if s != "ok" {
            match kinds.iter_mut().find(|(k, _)| *k == s) {
                Some((_, c)) => *c += 1,
                None => kinds.push((s, 1)),
            }
        }
    }
    let detail: Vec<String> = kinds.iter().map(|(k, c)| format!("{c}× {k}")).collect();
    format!("{ok}/{n} ({})", detail.join(", "))
}

fn scenario<'a>(reports: &'a [ScenarioReport], name: &str) -> Option<&'a ScenarioReport> {
    reports.iter().find(|r| r.name == name)
}

fn outcome(o: &SweepOutcome) -> String {
    format!("{} / {} / {}", o.ok, o.early, o.never)
}

/// Endpointing noise-sweep section; its conclusions are computed from the
/// rows, never written by hand.
fn sweep_section(s: &mut String, rows: &[SweepRow]) {
    let Some(first) = rows.first() else { return };
    let _ = writeln!(s, "\n### Endpointing margin under a steady fan\n");
    let _ = writeln!(
        s,
        "\"click new note\" at a {:.0} dBFS active speech level (±2 dB per run) over a steady fan, {} runs per row, identical audio for both VADs. \
         **ok** = the turn ended after the speaker finished · **early** = it ended while they were still talking (cut off) · **never** = it never ended. \
         Latency is the decision time after the true end of speech in sample time (no microphone buffer or processing time).\n",
        crate::scenarios::SWEEP_SPEECH_DBFS,
        first.runs
    );
    let _ = writeln!(
        s,
        "| fan | nominal SNR | deskmage ok / early / never | deskmage p50 / p90 | naive VAD ok / early / never |"
    );
    let _ = writeln!(s, "|---:|---:|---|---:|---|");
    for r in rows {
        let _ = writeln!(
            s,
            "| {:.0} dBFS | {:.0} dB | {} | {} ms | {} |",
            r.fan_dbfs,
            r.snr_db,
            outcome(&r.ours),
            cell(LatencyStats::from_samples(&r.ours.latency_ms)),
            outcome(&r.naive)
        );
    }
    let mut sorted: Vec<&SweepRow> = rows.iter().collect();
    sorted.sort_by(|a, b| b.snr_db.total_cmp(&a.snr_db));
    let reliable = sorted
        .iter()
        .take_while(|r| r.ours.ok == r.runs)
        .last()
        .map(|r| r.snr_db);
    let mut notes = Vec::new();
    match reliable {
        Some(snr) => notes.push(format!(
            "deskmage ended all {} turns correctly at every level down to {snr:.0} dB nominal SNR.",
            first.runs
        )),
        None => notes.push("deskmage missed turns even at the highest SNR tested.".to_string()),
    }
    for r in sorted
        .iter()
        .filter(|r| r.ours.early > 0 || r.ours.never > 0)
    {
        let mut what = Vec::new();
        if r.ours.early > 0 {
            what.push(format!(
                "cut the speaker off in {}/{} runs",
                r.ours.early, r.runs
            ));
        }
        if r.ours.never > 0 {
            what.push(format!(
                "never ended the turn in {}/{} runs",
                r.ours.never, r.runs
            ));
        }
        notes.push(format!(
            "At {:.0} dB it {} — the voicing detector loses syllables in the noise; a learned VAD is the planned fix (PLAN.md Pillar 4).",
            r.snr_db,
            what.join(" and ")
        ));
    }
    let hung = |r: &&SweepRow| r.naive.never == r.runs;
    if let Some(lowest) = rows
        .iter()
        .filter(hung)
        .map(|r| r.fan_dbfs)
        .reduce(f32::min)
    {
        let from_there_up = rows
            .iter()
            .filter(|r| r.fan_dbfs >= lowest)
            .all(|r| r.naive.never == r.runs);
        let levels: Vec<String> = rows
            .iter()
            .filter(hung)
            .map(|r| format!("{:.0}", r.fan_dbfs))
            .collect();
        notes.push(if from_there_up {
            format!("The naive VAD never ended a single turn at any fan level from {lowest:.0} dBFS up (its threshold is a fixed -40 dBFS).")
        } else {
            format!("The naive VAD never ended a single turn at fan levels {} dBFS.", levels.join(", "))
        });
    }
    let _ = writeln!(s, "\n{}", notes.join(" "));
}

/// What the quick pause costs; its conclusions are computed from the rows.
fn quick_section(s: &mut String, rows: &[QuickRow], cfg: &BenchConfig) {
    let Some(first) = rows.first() else { return };
    let _ = writeln!(s, "\n### The quick pause, and what it costs\n");
    let _ = writeln!(
        s,
        "With word timings, a command no more words can change (`quick_command` above) ends on a 150 ms pause instead of 300 ms. \
         The cost: a user who pauses after such a command and then goes on is cut off sooner. \
         Here they say \"new tab\", pause, then \"and reload\", in a quiet room, {} runs per row, with the transcript {:.0} ms behind the audio. \
         **cut** = the turn ended in the pause.\n",
        first.runs, cfg.asr_lag_ms
    );
    let _ = writeln!(
        s,
        "| pause after \"new tab\" | cut: transcript without word timings | cut: with word timings |"
    );
    let _ = writeln!(s, "|---:|---:|---:|");
    for r in rows {
        let _ = writeln!(
            s,
            "| {} ms | {}/{} | {}/{} |",
            r.pause_ms, r.words.early, r.runs, r.timed.early, r.runs
        );
    }
    // The shortest pause that cut most turns, for each.
    let most = |f: fn(&QuickRow) -> u32| {
        rows.iter()
            .find(|r| 2 * f(r) > r.runs)
            .map_or("no pause tested".to_string(), |r| {
                format!("{} ms", r.pause_ms)
            })
    };
    let _ = writeln!(
        s,
        "\nThe shortest pause that cut most turns: {} without word timings, {} with them.",
        most(|r| r.words.early),
        most(|r| r.timed.early)
    );
}

/// The generated BENCHMARKS.md section.
pub fn markdown(
    reports: &[ScenarioReport],
    sweep: &[SweepRow],
    quick: &[QuickRow],
    extra: &str,
    cfg: &BenchConfig,
    sim: &SimConfig,
    env: &Environment,
) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "{BEGIN_MARKER}");
    let _ = writeln!(
        s,
        "_Generated {} by `cargo run --release -p deskmage-bench -- --update-benchmarks-md BENCHMARKS.md` on {} · {} · {} · {} build · {} runs per variant, {} per sweep level · seed {}._\n",
        env.date, env.machine, env.os, env.rustc, env.profile, cfg.runs, cfg.sweep_runs, cfg.seed
    );
    let _ = writeln!(s, "### 6-clock turn latency\n");
    let _ = writeln!(
        s,
        "Milliseconds after the **true end of speech**, `p50 / p90` over successful runs.\n"
    );
    let _ = writeln!(
        s,
        "| scenario | variant | endpoint | feedback | pointer | action | ui_settled | done | ok |"
    );
    let _ = writeln!(s, "|---|---|---:|---:|---:|---:|---:|---:|---|");
    for r in reports
        .iter()
        .filter(|r| r.name != "kill_switch" && r.name != "micro_batch")
    {
        for v in &r.variants {
            let _ = writeln!(
                s,
                "| `{}` | {} | {} | {} | {} | {} | {} | {} | {} |",
                r.name,
                v.name,
                cell(clock_stats(v, Clock::Endpoint)),
                cell(clock_stats(v, Clock::Feedback)),
                cell(clock_stats(v, Clock::Pointer)),
                cell(clock_stats(v, Clock::Action)),
                cell(clock_stats(v, Clock::UiSettled)),
                cell(clock_stats(v, Clock::Done)),
                status_summary(v),
            );
        }
    }
    let _ = writeln!(
        s,
        "\n`—` = no successful run reached that clock (see **ok**); in the `ui_settled` column alone it means the screen never settled before the {:.1} s final-settle timeout, so the turn ended on the timeout.\n",
        deskmage_core::runner::EngineConfig::default()
            .final_settle_timeout
            .map_or(0.0, |d| d.as_secs_f64())
    );
    for r in reports
        .iter()
        .filter(|r| r.name != "kill_switch" && r.name != "micro_batch")
    {
        let _ = writeln!(s, "- `{}` — {}", r.name, r.description);
    }

    sweep_section(&mut s, sweep);
    quick_section(&mut s, quick, cfg);
    s.push_str(extra);

    if let Some(k) = scenario(reports, "kill_switch") {
        let v = &k.variants[0];
        let _ = writeln!(s, "\n### Kill switch (Esc×2 → modifiers released)\n");
        let _ = writeln!(
            s,
            "{}. Wall-clock; the release is synchronous, so every key-up and button-up is posted before the second Esc's handler returns.\n",
            k.description
        );
        let _ = writeln!(s, "| metric | p50 | p90 | max | gate |");
        let _ = writeln!(s, "|---|---:|---:|---:|---|");
        if let Some(st) = note_stats(v, "release_us") {
            let gate = if st.max < 5_000.0 {
                "< 5 ms ✅"
            } else {
                "< 5 ms ❌"
            };
            let _ = writeln!(
                s,
                "| second Esc → every held key & button released | {:.1} µs | {:.1} µs | {:.1} µs | {gate} |",
                st.p50, st.p90, st.max
            );
        }
        if let Some(st) = note_stats(v, "abort_us") {
            let _ = writeln!(
                s,
                "| second Esc → running batch returned `aborted` | {:.2} ms | {:.2} ms | {:.2} ms | — |",
                st.p50 / 1000.0,
                st.p90 / 1000.0,
                st.max / 1000.0
            );
        }
        let _ = writeln!(
            s,
            "\nRuns passing every check (all released, no pointer events after the release, batch aborted with `double_escape`, next agent batch refused until a human re-arms): {}.",
            status_summary(v)
        );
    }

    if let Some(m) = scenario(reports, "micro_batch") {
        let v = &m.variants[0];
        let _ = writeln!(s, "\n### Micro-batch execution\n");
        let _ = writeln!(
            s,
            "{}, against the simulated desktop, from batch start (`t=0`).\n",
            m.description
        );
        let _ = writeln!(s, "| metric | p50 | p90 |");
        let _ = writeln!(s, "|---|---:|---:|");
        let _ = writeln!(
            s,
            "| first action dispatched | {} |",
            cell(clock_stats(v, Clock::Action)).replace(" / ", " ms | ") + " ms"
        );
        let _ = writeln!(
            s,
            "| batch done (4 steps, then the final UI settle) | {} |",
            cell(clock_stats(v, Clock::Done)).replace(" / ", " ms | ") + " ms"
        );
        if let (Some(b), Some(p)) = (
            note_stats(v, "modeled_batched_ms"),
            note_stats(v, "modeled_per_step_ms"),
        ) {
            let _ = writeln!(
                s,
                "\nWith a **modeled** {:.0} ms planner round trip: one round trip for the batch ≈ {:.0} ms vs one per step ≈ {:.0} ms ({:.1}× faster).",
                cfg.planner_rtt_ms,
                b.p50,
                p.p50,
                p.p50 / b.p50
            );
        }
        let _ = writeln!(s, "Successful runs: {}.", status_summary(v));
    }

    let _ = writeln!(s, "\n### Against published reference numbers\n");
    let _ = writeln!(
        s,
        "Freefall's figures are from its own published benchmark as quoted in the competitive audit (PLAN.md §1); they are **not** re-measured here. \
         deskmage's figures come from the offline simulator above — modeled platform latencies and synthetic audio — so treat the ratios as indicative. The real-device section further down measures the backends themselves.\n"
    );
    let _ = writeln!(
        s,
        "| metric | Freefall (published) | deskmage (this run, p50) | ratio |"
    );
    let _ = writeln!(s, "|---|---:|---:|---:|");
    if let Some(q) = scenario(reports, "quiet_screen") {
        let v = &q.variants[0];
        if let Some(a) = clock_stats(v, Clock::Action) {
            let _ = writeln!(
                s,
                "| instant command: end of speech → first action | {FREEFALL_INSTANT_COMMAND_MS:.0} ms | {:.0} ms | {:.1}× faster |",
                a.p50,
                FREEFALL_INSTANT_COMMAND_MS / a.p50
            );
        }
        if let Some(e) = clock_stats(v, Clock::Endpoint) {
            let _ = writeln!(
                s,
                "| endpoint detection (quiet room) | {FREEFALL_VAD_ENDPOINT_MS:.0} ms | {:.0} ms | {:.1}× faster |",
                e.p50,
                FREEFALL_VAD_ENDPOINT_MS / e.p50
            );
        }
    }
    if let Some(f) = scenario(reports, "fan_endpointing")
        && let Some(e) = clock_stats(&f.variants[0], Clock::Endpoint)
    {
        let _ = writeln!(
            s,
            "| endpoint under steady fan noise | naive endpointing hung until a noise-escape filter was added | {:.0} ms | — |",
            e.p50
        );
    }
    if let Some(p) = scenario(reports, "mid_sentence_pause")
        && let Some(a) = clock_stats(&p.variants[0], Clock::Action)
    {
        let _ = writeln!(
            s,
            "| multi-step search (end of speech → first action) | {FREEFALL_SEARCH_P50_MS:.0} ms (`search` p50, LLM-planned) | {:.0} ms (Tier 0 plan) | not like-for-like |",
            a.p50
        );
    }
    let _ = writeln!(
        s,
        "\n<details><summary>Modeled inputs for this run</summary>\n"
    );
    let _ = writeln!(s, "| parameter | value |");
    let _ = writeln!(s, "|---|---|");
    let _ = writeln!(
        s,
        "| microphone buffer latency (added to every endpoint) | {:.0} ms |",
        cfg.mic_buffer_ms
    );
    let _ = writeln!(
        s,
        "| streaming-ASR partial lag (drives the semantic hold) | {:.0} ms |",
        cfg.asr_lag_ms
    );
    let _ = writeln!(
        s,
        "| AX tree walk | {:?} + {:?}/element |",
        sim.ax_snapshot_base, sim.ax_snapshot_per_element
    );
    let _ = writeln!(s, "| AX attribute round trip | {:?} |", sim.ax_call);
    let _ = writeln!(
        s,
        "| AXPress / AXSetValue round trip | {:?} |",
        sim.ax_perform
    );
    let _ = writeln!(
        s,
        "| app reaction before the UI changes | {:?} |",
        sim.app_reaction
    );
    let _ = writeln!(
        s,
        "| UI animation after a structural change | {:?} |",
        sim.animation
    );
    let _ = writeln!(s, "| simulated display refresh | {} Hz |", sim.fps);
    let _ = writeln!(
        s,
        "| planner round trip (micro-batch comparison only) | {:.0} ms |",
        cfg.planner_rtt_ms
    );
    let _ = writeln!(s, "\n</details>");
    let _ = writeln!(s, "{END_MARKER}");
    s
}

/// Replace the generated section of `doc` (or append it).
pub fn splice(doc: &str, generated: &str) -> String {
    splice_between(doc, BEGIN_MARKER, END_MARKER, generated)
}

/// Replace the text from `begin` through `end` (markers included) with
/// `generated`, or append `generated` if the markers are missing.
pub fn splice_between(doc: &str, begin: &str, end: &str, generated: &str) -> String {
    match (doc.find(begin), doc.find(end)) {
        (Some(b), Some(e)) if e > b => {
            let stop = e + end.len();
            let rest = doc[stop..].strip_prefix('\n').unwrap_or(&doc[stop..]);
            format!("{}{}{}", &doc[..b], generated, rest)
        }
        _ => format!("{}\n{}", doc.trim_end(), generated),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_dates() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(-1), (1969, 12, 31));
        // 1970→2025 is 55×365 + 14 leap days = 20 089; + 350 → 17 December.
        assert_eq!(civil(20_439), (2025, 12, 17));
        assert_eq!(civil(20_438), (2025, 12, 16));
        assert_eq!(civil(20_803), (2026, 12, 16));
        assert_eq!(civil(11_016), (2000, 2, 29));
    }

    #[test]
    fn splice_replaces_only_the_generated_block() {
        let doc = format!("# T\nintro\n{BEGIN_MARKER}\nold\n{END_MARKER}\noutro\n");
        let new = format!("{BEGIN_MARKER}\nnew\n{END_MARKER}\n");
        let out = splice(&doc, &new);
        assert_eq!(
            out,
            format!("# T\nintro\n{BEGIN_MARKER}\nnew\n{END_MARKER}\noutro\n")
        );
        assert!(splice("# T", &new).ends_with(&new));
    }
}

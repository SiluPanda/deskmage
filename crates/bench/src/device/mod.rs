//! Real-device benchmarks: the Phase 1 backends on this Mac, measured
//! against `OpenDiveFixture` and a disposable headless Chrome.
//!
//! Nothing here touches the user's own apps or browser:
//! - input goes only to the fixture's process;
//! - capture covers only its window;
//! - Chrome runs headless on a temporary profile, with local pages.
//!
//! The overlay draws on screen, click-through, for a few seconds.
//!
//! Each measurement first checks the effect it times: the fixture's own
//! log, the page's state, black password pixels. So a number here is never
//! the latency of something that did not happen. A section that cannot run
//! (a permission not granted, no Chrome) says so instead of failing the run.

use std::fmt::Write as _;

use serde::Serialize;

use crate::report::Environment;

#[cfg(target_os = "macos")]
pub mod macos;

pub const BEGIN_MARKER: &str = "<!-- BEGIN GENERATED: opendive-bench --device -->";
pub const END_MARKER: &str = "<!-- END GENERATED: opendive-bench --device -->";
pub const COMMAND: &str =
    "cargo run --release -p opendive-bench -- --device --update-benchmarks-md BENCHMARKS.md";

/// The unit of a row's numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    Ms,
    Us,
    Percent,
    Count,
}

impl Unit {
    pub fn format(self, v: f64) -> String {
        match self {
            Unit::Ms if v < 10.0 => format!("{v:.2} ms"),
            Unit::Ms => format!("{v:.1} ms"),
            Unit::Us if v >= 1000.0 => format!("{:.2} ms", v / 1000.0),
            Unit::Us => format!("{v:.1} µs"),
            Unit::Percent => format!("{v:.2} %"),
            Unit::Count => format!("{v:.0}"),
        }
    }
}

/// The statistic a gate applies to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stat {
    P50,
    P90,
    P95,
    /// The one value of a row that is not a distribution.
    Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Gate {
    pub stat: Stat,
    /// The gate holds when the statistic is strictly below this.
    pub below: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Row {
    pub metric: String,
    pub unit: Unit,
    pub n: usize,
    /// The median, or the one value of a single-value row.
    pub p50: f64,
    pub p90: Option<f64>,
    pub p95: Option<f64>,
    pub max: Option<f64>,
    pub gate: Option<Gate>,
    /// Every sample, sorted, when the row was built from samples.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub samples: Vec<f64>,
}

/// Nearest-rank percentile of sorted, non-empty samples.
pub fn percentile(sorted: &[f64], p: f64) -> f64 {
    let i = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[i.min(sorted.len() - 1)]
}

impl Row {
    /// A distribution. Panics without samples: a measurement that took
    /// none must fail before it gets here.
    pub fn from_samples(metric: impl Into<String>, unit: Unit, mut samples: Vec<f64>) -> Row {
        assert!(!samples.is_empty(), "a row needs samples");
        samples.sort_by(f64::total_cmp);
        Row {
            metric: metric.into(),
            unit,
            n: samples.len(),
            p50: percentile(&samples, 0.5),
            p90: Some(percentile(&samples, 0.9)),
            p95: Some(percentile(&samples, 0.95)),
            max: samples.last().copied(),
            gate: None,
            samples,
        }
    }

    /// A distribution summarized where it was measured (p50, p95, max).
    pub fn summary(
        metric: impl Into<String>,
        unit: Unit,
        n: usize,
        p50: f64,
        p95: f64,
        max: f64,
    ) -> Row {
        Row {
            metric: metric.into(),
            unit,
            n,
            p50,
            p90: None,
            p95: Some(p95),
            max: Some(max),
            gate: None,
            samples: Vec::new(),
        }
    }

    /// One value, such as a count or a share.
    pub fn single(metric: impl Into<String>, unit: Unit, value: f64) -> Row {
        Row {
            metric: metric.into(),
            unit,
            n: 1,
            p50: value,
            p90: None,
            p95: None,
            max: None,
            gate: None,
            samples: Vec::new(),
        }
    }

    pub fn gate(mut self, stat: Stat, below: f64) -> Row {
        self.gate = Some(Gate { stat, below });
        self
    }

    pub fn value(&self, stat: Stat) -> Option<f64> {
        match stat {
            Stat::P50 | Stat::Value => Some(self.p50),
            Stat::P90 => self.p90,
            Stat::P95 => self.p95,
        }
    }

    /// Whether the row meets its gate; `None` without one.
    pub fn passes(&self) -> Option<bool> {
        let g = self.gate?;
        Some(self.value(g.stat).is_some_and(|v| v < g.below))
    }

    fn gate_cell(&self) -> String {
        let Some(g) = self.gate else {
            return String::new();
        };
        let stat = match g.stat {
            Stat::P50 => "p50 ",
            Stat::P90 => "p90 ",
            Stat::P95 => "p95 ",
            Stat::Value => "",
        };
        let mark = if self.passes() == Some(true) {
            "✅"
        } else {
            "❌"
        };
        format!("{stat}< {} {mark}", self.unit.format(g.below))
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Section {
    pub title: String,
    /// How it was measured.
    pub how: String,
    /// The rows, or why the section could not run.
    pub result: Result<Vec<Row>, String>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct DeviceReport {
    /// Facts about the setup for the header (display, browser).
    pub setup: Vec<String>,
    pub sections: Vec<Section>,
}

/// The generated section of BENCHMARKS.md, markers included.
pub fn markdown(r: &DeviceReport, env: &Environment, runs: usize) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "{BEGIN_MARKER}");
    let mut facts = vec![env.machine.clone(), env.os.clone()];
    facts.extend(r.setup.iter().cloned());
    facts.push(format!("{} build", env.profile));
    facts.push(format!(
        "{runs} runs per measurement unless a row says otherwise"
    ));
    let _ = writeln!(
        s,
        "_Generated {} by `{COMMAND}` on {}._",
        env.date,
        facts.join(" · ")
    );

    let gated: Vec<(&Section, &Row)> = r
        .sections
        .iter()
        .filter_map(|sec| sec.result.as_ref().ok().map(|rows| (sec, rows)))
        .flat_map(|(sec, rows)| {
            rows.iter()
                .filter(|r| r.gate.is_some())
                .map(move |r| (sec, r))
        })
        .collect();
    if !gated.is_empty() {
        let _ = writeln!(s, "\n### Gates on this machine\n");
        let _ = writeln!(s, "| section | metric | measured | gate |");
        let _ = writeln!(s, "|---|---|---:|---|");
        for (sec, row) in gated {
            let stat = row.gate.map_or(Stat::Value, |g| g.stat);
            let measured = row.value(stat).map_or("—".into(), |v| row.unit.format(v));
            let _ = writeln!(
                s,
                "| {} | {} | {measured} | {} |",
                sec.title,
                row.metric,
                row.gate_cell()
            );
        }
    }
    let unmeasured = r.sections.iter().filter(|s| s.result.is_err()).count();
    if unmeasured > 0 {
        let _ = writeln!(
            s,
            "\n{unmeasured} section(s) could not run on this machine; each says why below."
        );
    }

    for sec in &r.sections {
        let _ = writeln!(s, "\n### {}\n\n{}\n", sec.title, sec.how);
        match &sec.result {
            Err(why) => {
                let _ = writeln!(s, "_Not measured: {why}._");
            }
            Ok(rows) => {
                let _ = writeln!(s, "| metric | n | p50 | p90 | p95 | max | gate |");
                let _ = writeln!(s, "|---|---:|---:|---:|---:|---:|---|");
                for row in rows {
                    let cell = |v: Option<f64>| v.map_or("—".into(), |v| row.unit.format(v));
                    let n = if row.samples.is_empty() && row.p90.is_none() && row.p95.is_none() {
                        "—".to_string()
                    } else {
                        row.n.to_string()
                    };
                    let _ = writeln!(
                        s,
                        "| {} | {n} | {} | {} | {} | {} | {} |",
                        row.metric,
                        row.unit.format(row.p50),
                        cell(row.p90),
                        cell(row.p95),
                        cell(row.max),
                        row.gate_cell()
                    );
                }
            }
        }
    }
    let _ = writeln!(s, "{END_MARKER}");
    s
}

/// Replace this module's generated section of `doc`, or append one.
pub fn splice(doc: &str, generated: &str) -> String {
    crate::report::splice_between(doc, BEGIN_MARKER, END_MARKER, generated)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> Environment {
        Environment {
            machine: "Test M0".into(),
            os: "macOS 99".into(),
            rustc: "rustc 1".into(),
            profile: "release",
            date: "2026-12-16 12:00 UTC".into(),
        }
    }

    #[test]
    fn rows_summarize_their_samples_and_judge_their_gate() {
        let r = Row::from_samples("click", Unit::Ms, (1..=10).rev().map(f64::from).collect());
        assert_eq!(r.n, 10);
        assert_eq!(r.samples.first(), Some(&1.0), "sorted");
        assert_eq!((r.p50, r.p90, r.max), (6.0, Some(9.0), Some(10.0)));
        assert_eq!(r.clone().gate(Stat::P90, 9.5).passes(), Some(true));
        assert_eq!(
            r.clone().gate(Stat::P90, 9.0).passes(),
            Some(false),
            "strict"
        );
        assert_eq!(r.passes(), None);
        let idle = Row::single("idle CPU", Unit::Percent, 0.04).gate(Stat::Value, 1.0);
        assert_eq!(idle.passes(), Some(true));
        assert_eq!(idle.gate_cell(), "< 1.00 % ✅");
        assert_eq!(Unit::Us.format(426.6), "426.6 µs");
        assert_eq!(Unit::Us.format(5_000.0), "5.00 ms", "large µs read as ms");
        let paced = Row::summary("interval", Unit::Ms, 180, 16.7, 17.1, 18.0).gate(Stat::P90, 20.0);
        assert_eq!(
            paced.passes(),
            Some(false),
            "a missing statistic never passes"
        );
    }

    #[test]
    fn the_section_lists_gates_and_says_what_was_not_measured() {
        let report = DeviceReport {
            setup: vec!["60 Hz display".into()],
            sections: vec![
                Section {
                    title: "Semantic actions".into(),
                    how: "On the fixture.".into(),
                    result: Ok(vec![
                        Row::from_samples("press", Unit::Ms, vec![5.0, 6.0, 7.0])
                            .gate(Stat::P90, 40.0),
                        Row::single("dropped", Unit::Count, 0.0),
                    ]),
                },
                Section {
                    title: "Browser".into(),
                    how: "Headless Chrome.".into(),
                    result: Err("no Chrome installed".into()),
                },
            ],
        };
        let md = markdown(&report, &env(), 20);
        assert!(md.starts_with(BEGIN_MARKER) && md.trim_end().ends_with(END_MARKER));
        assert!(md.contains("Test M0 · macOS 99 · 60 Hz display · release build"));
        assert!(md.contains("| Semantic actions | press | 7.00 ms | p90 < 40.0 ms ✅ |"));
        assert!(md.contains("| dropped | — | 0 | — | — | — |  |"));
        assert!(md.contains("_Not measured: no Chrome installed._"));
        assert!(md.contains("1 section(s) could not run"));
    }

    #[test]
    fn splicing_leaves_the_simulated_section_alone() {
        let sim = format!(
            "{}\nsimulated\n{}\n",
            crate::report::BEGIN_MARKER,
            crate::report::END_MARKER
        );
        let doc =
            format!("# Title\n{sim}\n## Real device\n{BEGIN_MARKER}\nold\n{END_MARKER}\ntail\n");
        let new = format!("{BEGIN_MARKER}\nnew\n{END_MARKER}\n");
        let out = splice(&doc, &new);
        assert!(out.contains(&sim), "{out}");
        assert!(out.contains("\nnew\n") && !out.contains("old"), "{out}");
        assert!(out.ends_with("tail\n"), "{out}");
        // Without markers yet, the section is appended.
        let out = splice("# Title\n", &new);
        assert_eq!(out, format!("# Title\n{new}"));
        // And the simulated splice does not mistake the device markers.
        let sim_new = format!(
            "{}\nresimulated\n{}\n",
            crate::report::BEGIN_MARKER,
            crate::report::END_MARKER
        );
        let out = crate::report::splice(&doc, &sim_new);
        assert!(
            out.contains("resimulated") && out.contains("\nold\n"),
            "{out}"
        );
    }
}

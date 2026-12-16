//! `opendive-bench`: run the offline 6-clock benchmark.
//!
//! ```text
//! cargo run --release -p opendive-bench -- --runs 20 --update-benchmarks-md BENCHMARKS.md
//! ```

#![forbid(unsafe_code)]

use std::io::Write;
use std::path::PathBuf;

use clap::Parser;
use opendive_bench::report::{self, Environment};
use opendive_bench::scenarios::{self, BenchConfig};
use opendive_bench::sim::SimConfig;
use opendive_core::telemetry::JsonlWriter;

#[derive(Parser, Debug)]
#[command(
    name = "opendive-bench",
    version,
    about = "opendive offline 6-clock latency benchmark"
)]
struct Args {
    /// Runs per scenario variant.
    #[arg(long, default_value_t = 20)]
    runs: u32,
    /// Fixture seed.
    #[arg(long, default_value_t = 1)]
    seed: u64,
    /// Runs per fan level of the endpointing noise sweep (audio only).
    #[arg(long, default_value_t = 100)]
    sweep_runs: u32,
    /// Write every run as JSON Lines to this file.
    #[arg(long, default_value = "bench-results/latest.jsonl")]
    jsonl: PathBuf,
    /// Replace the generated section of this markdown file.
    #[arg(long)]
    update_benchmarks_md: Option<PathBuf>,
}

fn main() -> std::io::Result<()> {
    let args = Args::parse();
    let cfg = BenchConfig {
        runs: args.runs.max(1),
        seed: args.seed,
        sweep_runs: args.sweep_runs.max(1),
        ..BenchConfig::default()
    };
    let sim = SimConfig::default();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let started = std::time::Instant::now();
    let reports = rt.block_on(scenarios::run_all(&cfg, &sim));
    let sweep = scenarios::endpoint_sweep(&cfg);
    eprintln!(
        "ran {} scenarios + a {}-level noise sweep in {:.1} s",
        reports.len(),
        sweep.len(),
        started.elapsed().as_secs_f64()
    );

    if let Some(dir) = args.jsonl.parent()
        && !dir.as_os_str().is_empty()
    {
        std::fs::create_dir_all(dir)?;
    }
    let mut w = JsonlWriter::new(std::io::BufWriter::new(std::fs::File::create(&args.jsonl)?));
    for r in &reports {
        for v in &r.variants {
            for rec in &v.records {
                let line = serde_json::json!({ "variant": v.name, "record": rec });
                w.write(&line)?;
            }
        }
    }
    for row in &sweep {
        w.write(&serde_json::json!({ "variant": "endpoint_sweep", "row": row }))?;
    }
    eprintln!("wrote {}", args.jsonl.display());

    let md = report::markdown(&reports, &sweep, &cfg, &sim, &Environment::detect());
    match args.update_benchmarks_md {
        Some(path) => {
            let doc = std::fs::read_to_string(&path).unwrap_or_default();
            std::fs::write(&path, report::splice(&doc, &md))?;
            eprintln!("updated {}", path.display());
        }
        None => {
            std::io::stdout().write_all(md.as_bytes())?;
        }
    }
    Ok(())
}

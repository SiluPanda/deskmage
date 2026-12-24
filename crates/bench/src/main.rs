//! `deskmage-bench`: run the offline 6-clock benchmark, or with `--device`
//! measure the real backends on this Mac.
//!
//! ```text
//! cargo run --release -p deskmage-bench -- --runs 20 --update-benchmarks-md BENCHMARKS.md
//! cargo run --release -p deskmage-bench -- --device --update-benchmarks-md BENCHMARKS.md
//! ```

#![forbid(unsafe_code)]

use std::io::Write;
use std::path::PathBuf;

use clap::Parser;
use deskmage_bench::phase3;
use deskmage_bench::report::{self, Environment};
use deskmage_bench::scenarios::{self, BenchConfig};
use deskmage_bench::sim::SimConfig;
use deskmage_core::telemetry::JsonlWriter;

#[derive(Parser, Debug)]
#[command(
    name = "deskmage-bench",
    version,
    about = "deskmage offline 6-clock latency benchmark"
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
    /// Measure the real backends on this Mac instead of the simulator:
    /// DeskmageFixture, a disposable headless Chrome, and the overlay.
    #[arg(long)]
    device: bool,
    /// With --device, also measure voice processing (echo cancellation),
    /// which opens the microphone for a few seconds.
    #[arg(long, requires = "device")]
    microphone: bool,
}

fn main() -> std::io::Result<()> {
    let args = Args::parse();
    if args.device {
        return device_main(&args);
    }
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
    let quick = scenarios::quick_sweep(&cfg);
    let phase3 = rt.block_on(phase3::run_all(&cfg, &sim));
    eprintln!(
        "ran {} scenarios, a {}-level noise sweep, a {}-level pause sweep and the Phase 3 scenarios in {:.1} s",
        reports.len(),
        sweep.len(),
        quick.len(),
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
    for row in &quick {
        w.write(&serde_json::json!({ "variant": "quick_sweep", "row": row }))?;
    }
    w.write(&serde_json::json!({ "variant": "phase3", "row": &phase3 }))?;
    eprintln!("wrote {}", args.jsonl.display());

    let md = report::markdown(
        &reports,
        &sweep,
        &quick,
        &phase3.markdown(&cfg),
        &cfg,
        &sim,
        &Environment::detect(),
    );
    publish(&md, args.update_benchmarks_md.as_ref(), report::splice)
}

/// Writes `md` into `path`'s generated section, or prints it.
fn publish(
    md: &str,
    path: Option<&PathBuf>,
    splice: impl Fn(&str, &str) -> String,
) -> std::io::Result<()> {
    match path {
        Some(path) => {
            let doc = std::fs::read_to_string(path).unwrap_or_default();
            std::fs::write(path, splice(&doc, md))?;
            eprintln!("updated {}", path.display());
        }
        None => std::io::stdout().write_all(md.as_bytes())?,
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn device_main(args: &Args) -> std::io::Result<()> {
    use deskmage_bench::device;
    use deskmage_platform_macos::overlay::{self, MacOverlay, OverlayFeatures, run_main_loop};

    let runs = args.runs.max(1) as usize;
    let microphone = args.microphone;
    let started = std::time::Instant::now();
    // Subscribed before the loop starts, so "ready" is not missed.
    let events = MacOverlay::shared().events();
    let worker = std::thread::spawn(move || {
        let report = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            device::macos::run(runs, &events, microphone)
        }));
        overlay::quit();
        report
    });
    // AppKit owns the main thread until the worker is done.
    if !run_main_loop(OverlayFeatures {
        status_item: false,
        hotkey: false,
        regular_app: false,
    }) {
        return Err(std::io::Error::other(
            "the device benchmark must run on the main thread",
        ));
    }
    let report = match worker.join() {
        Ok(Ok(report)) => report,
        _ => return Err(std::io::Error::other("the device benchmark panicked")),
    };
    eprintln!(
        "measured {} sections on this Mac in {:.1} s",
        report.sections.len(),
        started.elapsed().as_secs_f64()
    );

    let jsonl = args.jsonl.with_file_name("device.jsonl");
    if let Some(dir) = jsonl.parent()
        && !dir.as_os_str().is_empty()
    {
        std::fs::create_dir_all(dir)?;
    }
    let mut w = JsonlWriter::new(std::io::BufWriter::new(std::fs::File::create(&jsonl)?));
    for section in &report.sections {
        w.write(section)?;
    }
    eprintln!("wrote {}", jsonl.display());

    let md = device::markdown(&report, &Environment::detect(), runs);
    publish(&md, args.update_benchmarks_md.as_ref(), device::splice)
}

#[cfg(not(target_os = "macos"))]
fn device_main(_: &Args) -> std::io::Result<()> {
    Err(std::io::Error::other(
        "--device measures the macOS backends; Windows and Linux arrive in Phase 4",
    ))
}

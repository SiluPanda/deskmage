//! `opendive` — see `opendive --help`.

#![forbid(unsafe_code)]

use std::io::Read;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use opendive_bench::rig::Rig;
use opendive_bench::sim::SimConfig;
use opendive_cli::{check, daemon, doctor, inspect, parse_mode};
use opendive_core::telemetry::{Clock, TurnClocks};

#[derive(Parser)]
#[command(
    name = "opendive",
    version,
    about = "Fast, safe computer use: a native agent runtime with a code-enforced risk firewall"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Print version and protocol information.
    Version,
    /// Check permissions, displays and browsers.
    Doctor {
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Validate a batch or planner output (file, or stdin) without running it.
    Check {
        file: Option<PathBuf>,
        /// Override the batch's mode: background, drive, guide or dry-run.
        #[arg(long)]
        mode: Option<String>,
    },
    /// Show how the risk firewall classifies one action.
    Firewall {
        /// The action, as JSON (e.g. '{"op":"key","combo":"Return"}').
        action: String,
        /// Bundle id of the app the action lands in.
        #[arg(long)]
        app: Option<String>,
        /// Display name of that app.
        #[arg(long)]
        app_name: Option<String>,
        /// Page URL (browsers).
        #[arg(long)]
        url: Option<String>,
        /// Label of the element the action lands on.
        #[arg(long)]
        label: Option<String>,
        /// Its accessibility role (AXButton, AXTextField, …).
        #[arg(long)]
        role: Option<String>,
        /// The element is a secure (password) field.
        #[arg(long)]
        secure: bool,
        /// The field's autocomplete hint (web), e.g. one-time-code or cc-number.
        #[arg(long)]
        autocomplete: Option<String>,
        /// The field's input type (web), e.g. password or email.
        #[arg(long)]
        input_type: Option<String>,
        /// Terminals: the current input line.
        #[arg(long)]
        terminal_line: Option<String>,
        /// Execution mode: background, drive, guide or dry-run.
        #[arg(long, default_value = "background")]
        mode: String,
        /// Print the verdict as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Serve the protocol on a Unix socket.
    Daemon {
        /// Drive the built-in simulated desktop instead of this Mac.
        #[arg(long)]
        sim: bool,
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    /// Serve MCP on stdin/stdout, so other agents can use opendive. Tool
    /// calls go to the running daemon, through its firewall.
    Mcp {
        /// The daemon's socket (default: the one `opendive daemon` uses).
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    /// Run one batch and print its result and six clocks.
    Run {
        file: Option<PathBuf>,
        /// Run against the built-in simulated desktop.
        #[arg(long)]
        sim: bool,
        #[arg(long)]
        mode: Option<String>,
    },
}

const NO_NATIVE_BACKEND: &str =
    "the native macOS backend lands in Phase 1; pass --sim to use the simulated desktop";

fn read_input(file: Option<PathBuf>) -> Result<String, String> {
    match file {
        Some(p) if p.as_os_str() != "-" => {
            std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))
        }
        _ => {
            let mut s = String::new();
            std::io::stdin()
                .read_to_string(&mut s)
                .map_err(|e| format!("stdin: {e}"))?;
            Ok(s)
        }
    }
}

fn main() -> ExitCode {
    match run(Cli::parse().cmd) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("opendive: {e}");
            ExitCode::from(2)
        }
    }
}

fn run(cmd: Cmd) -> Result<ExitCode, String> {
    match cmd {
        Cmd::Version => {
            let v = opendive_core::protocol::ProtocolVersion::CURRENT;
            println!(
                "opendive {} (protocol {}.{})",
                opendive_core::VERSION,
                v.major,
                v.minor
            );
        }
        Cmd::Doctor { json } => {
            let r = doctor::gather();
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&r).map_err(|e| e.to_string())?
                );
            } else {
                print!("{}", doctor::render(&r));
            }
        }
        Cmd::Check { file, mode } => {
            let mode = mode.as_deref().map(parse_mode).transpose()?;
            match check::check(&read_input(file)?, mode) {
                Ok(c) => print!("{}", check::render(&c)),
                Err(e) => {
                    println!("{e}");
                    return Ok(ExitCode::from(1));
                }
            }
        }
        Cmd::Firewall {
            action,
            app,
            app_name,
            url,
            label,
            role,
            secure,
            autocomplete,
            input_type,
            terminal_line,
            mode,
            json,
        } => {
            let s = inspect::Situation {
                app_bundle: app,
                app_name,
                url,
                label,
                role,
                secure,
                autocomplete,
                input_type,
                terminal_line,
                mode: parse_mode(&mode)?,
            };
            let v = inspect::classify(&action, &s)?;
            if json {
                println!(
                    "{}",
                    serde_json::json!({"tier": v.tier, "reasons": v.reasons})
                );
            } else {
                print!("{}", inspect::render(&v));
            }
        }
        Cmd::Daemon { sim, socket } => {
            if !sim {
                return Err(NO_NATIVE_BACKEND.into());
            }
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?;
            rt.block_on(async {
                let path = socket.unwrap_or_else(daemon::default_socket_path);
                let (listener, owner) = daemon::bind(&path).await.map_err(|e| e.to_string())?;
                let mut rig = Rig::basic(SimConfig::default());
                rig.start_frames();
                eprintln!(
                    "opendive daemon (simulated desktop) listening on {}",
                    path.display()
                );
                let shutdown = async {
                    let _ = tokio::signal::ctrl_c().await;
                };
                let served = daemon::serve(listener, owner, rig.engine.clone(), shutdown).await;
                let _ = std::fs::remove_file(&path);
                served.map_err(|e| e.to_string())
            })?;
        }
        Cmd::Mcp { socket } => {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?;
            let served = rt.block_on(opendive_cli::mcp::serve_stdio(
                socket.unwrap_or_else(daemon::default_socket_path),
            ));
            // Stdin's reader thread cannot be interrupted: do not wait on it.
            rt.shutdown_timeout(std::time::Duration::from_millis(100));
            served.map_err(|e| e.to_string())?;
        }
        Cmd::Run { file, sim, mode } => {
            if !sim {
                return Err(NO_NATIVE_BACKEND.into());
            }
            let mode = mode.as_deref().map(parse_mode).transpose()?;
            let checked = check::check(&read_input(file)?, mode)?;
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?;
            let (result, clocks) = rt.block_on(async {
                let mut rig = Rig::basic(SimConfig::default());
                rig.start_frames();
                rig.wait_frames(2).await;
                let clocks = Arc::new(TurnClocks::new(tokio::time::Instant::now()));
                // Typed input: the command is complete the moment it is submitted.
                clocks.mark(Clock::Endpoint);
                let result = rig
                    .engine
                    .run_batch(checked.batch, Some(clocks.clone()), None)
                    .await;
                (result, clocks.record("run", 0))
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&result).map_err(|e| e.to_string())?
            );
            eprintln!(
                "{}",
                serde_json::to_string(&clocks).map_err(|e| e.to_string())?
            );
            if !result.is_completed() {
                return Ok(ExitCode::from(1));
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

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
    /// Serve the protocol on a Unix socket, driving this Mac: the overlay,
    /// the menu-bar item, the ⌃⌥Space command bar and the Esc×2 kill switch
    /// come with it.
    Daemon {
        /// Drive the built-in simulated desktop instead of this Mac.
        #[arg(long)]
        sim: bool,
        #[arg(long)]
        socket: Option<PathBuf>,
        #[command(flatten)]
        native: NativeArgs,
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
        #[command(flatten)]
        native: NativeArgs,
    },
}

/// How to drive this Mac (ignored with --sim).
#[derive(clap::Args, Debug, Clone)]
struct NativeArgs {
    /// Do not capture the screen: no Screen Recording needed, but no
    /// frame-diff waits (`frame_diff_pct`, `ui_settled`) either.
    #[arg(long)]
    no_capture: bool,
    /// Also drive a Chromium browser over DevTools: `auto`, or the
    /// user-data directory of the browser to use. Its remote debugging
    /// must be on; opendive only uses an endpoint you turned on.
    #[arg(long, value_name = "DIR|auto")]
    cdp: Option<String>,
    /// Observe and act only in this process (testing, or "work in this
    /// app only").
    #[arg(long, value_name = "PID")]
    scope_pid: Option<i32>,
    /// Behave as OpenDive.app: ask macOS for missing permissions.
    #[arg(long, hide = true)]
    app: bool,
}

/// Started as OpenDive.app: the bundle's executable is `OpenDive` and it
/// gets no arguments (old macOS versions may add a `-psn_…` one). A CLI
/// invocation, under any name, has a subcommand.
fn launched_as_app(args: &[std::ffi::OsString]) -> bool {
    let named_app = args
        .first()
        .and_then(|a| std::path::Path::new(a).file_name())
        .is_some_and(|n| n == "OpenDive");
    named_app
        && args
            .iter()
            .skip(1)
            .all(|a| a.to_string_lossy().starts_with("-psn_"))
}

#[cfg(target_os = "macos")]
fn native_options(a: &NativeArgs, shell: bool) -> opendive_cli::native::NativeOptions {
    use opendive_cli::native::{BrowserChoice, NativeOptions};
    NativeOptions {
        capture: !a.no_capture,
        browser: a.cdp.as_deref().map(|c| match c {
            "auto" => BrowserChoice::Auto,
            dir => BrowserChoice::Profile(PathBuf::from(dir)),
        }),
        scope_pid: a.scope_pid,
        shell,
        ask: a.app,
    }
}

#[cfg(not(target_os = "macos"))]
const NO_NATIVE_BACKEND: &str =
    "this OS has no native backend yet (Windows and Linux arrive in Phase 4); pass --sim";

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

/// Ctrl-C or SIGTERM: either way, shut down cleanly (abort and release
/// input, remove the socket).
async fn interrupted() {
    #[cfg(unix)]
    let term = async {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        () = term => {}
    }
}

fn main() -> ExitCode {
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let app = launched_as_app(&args);
    let cmd = if app {
        Cmd::Daemon {
            sim: false,
            socket: None,
            native: NativeArgs {
                no_capture: false,
                cdp: None,
                scope_pid: None,
                app: true,
            },
        }
    } else {
        Cli::parse().cmd
    };
    match run(cmd) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("opendive: {e}");
            // An app has no terminal to read this in.
            #[cfg(target_os = "macos")]
            if app {
                opendive_platform_macos::system::alert("OpenDive could not start", &e);
            }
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
        Cmd::Daemon {
            sim: false,
            socket,
            native,
        } => {
            let path = socket.unwrap_or_else(daemon::default_socket_path);
            native_daemon(path, &native)?;
        }
        Cmd::Daemon {
            sim: true, socket, ..
        } => {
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
                let served =
                    daemon::serve(listener, owner, rig.engine.clone(), interrupted()).await;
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
        Cmd::Run {
            file,
            sim: false,
            mode,
            native,
        } => {
            let mode = mode.as_deref().map(parse_mode).transpose()?;
            let checked = check::check(&read_input(file)?, mode)?;
            let (result, clocks) = native_run(checked.batch, &native)?;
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
        Cmd::Run {
            file,
            sim: true,
            mode,
            ..
        } => {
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

#[cfg(target_os = "macos")]
fn native_daemon(path: PathBuf, args: &NativeArgs) -> Result<(), String> {
    use opendive_cli::native::{self, Native};
    native::run(
        native_options(args, true),
        Box::new(move |n: Native| {
            Box::pin(async move {
                let (listener, owner) = daemon::bind(&path).await.map_err(|e| e.to_string())?;
                eprintln!(
                    "opendive daemon listening on {}{}",
                    path.display(),
                    n.browser
                        .as_ref()
                        .map(|b| format!(" (with {} over DevTools)", b.name))
                        .unwrap_or_default()
                );
                let quit = n.quit.clone();
                let shutdown = async move {
                    tokio::select! {
                        () = interrupted() => {}
                        () = quit.cancelled() => {}
                    }
                };
                let served = daemon::serve(listener, owner, n.engine.clone(), shutdown).await;
                let _ = std::fs::remove_file(&path);
                served.map_err(|e| e.to_string())
            })
        }),
    )
}

#[cfg(not(target_os = "macos"))]
fn native_daemon(_: PathBuf, _: &NativeArgs) -> Result<(), String> {
    Err(NO_NATIVE_BACKEND.into())
}

type RunOutput = (
    opendive_core::runner::BatchResult,
    opendive_core::telemetry::ClockRecord,
);

#[cfg(target_os = "macos")]
fn native_run(batch: opendive_core::action::Batch, args: &NativeArgs) -> Result<RunOutput, String> {
    use opendive_cli::native::{self, Native};
    use opendive_core::runner::BatchCancel;
    use opendive_core::sovereignty::AbortCause;
    native::run(
        native_options(args, false),
        Box::new(move |n: Native| {
            Box::pin(async move {
                let clocks = Arc::new(TurnClocks::new(tokio::time::Instant::now()));
                clocks.mark(Clock::Endpoint);
                let cancel = BatchCancel::new();
                let run =
                    n.engine
                        .run_batch_with(batch, Some(clocks.clone()), None, cancel.clone());
                tokio::pin!(run);
                // Ctrl-C or SIGTERM stops the batch the safe way: held
                // input is released.
                let result = tokio::select! {
                    r = &mut run => r,
                    () = interrupted() => {
                        cancel.cancel(AbortCause::ClientRequest);
                        run.await
                    }
                };
                Ok((result, clocks.record("run", 0)))
            })
        }),
    )
}

#[cfg(not(target_os = "macos"))]
fn native_run(_: opendive_core::action::Batch, _: &NativeArgs) -> Result<RunOutput, String> {
    Err(NO_NATIVE_BACKEND.into())
}

#[cfg(test)]
mod tests {
    use super::launched_as_app;
    use std::ffi::OsString;

    fn args(a: &[&str]) -> Vec<OsString> {
        a.iter().map(OsString::from).collect()
    }

    #[test]
    fn the_app_bundle_starts_the_daemon_and_the_cli_does_not() {
        assert!(launched_as_app(&args(&[
            "/Applications/OpenDive.app/Contents/MacOS/OpenDive"
        ])));
        assert!(launched_as_app(&args(&["OpenDive", "-psn_0_1234"])));
        assert!(!launched_as_app(&args(&["OpenDive", "doctor"])));
        assert!(!launched_as_app(&args(&["/usr/local/bin/opendive"])));
        assert!(!launched_as_app(&args(&["opendive", "daemon"])));
        assert!(!launched_as_app(&args(&[])));
    }
}

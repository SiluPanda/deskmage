//! `deskmage` — see `deskmage --help`.
//!
//! Everything is in the library: what stood here as well would be in the
//! program twice, the engine and the planners with it.

#![forbid(unsafe_code)]

fn main() -> std::process::ExitCode {
    deskmage_cli::app::main()
}

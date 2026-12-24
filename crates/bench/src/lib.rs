//! # deskmage-bench
//!
//! The offline 6-clock latency benchmark: a deterministic simulated desktop
//! ([`sim`]), synthetic noisy audio fixtures ([`audio`]), the scenarios
//! ([`scenarios`], and `phase3` for what each Phase 3 layer saves), the
//! tasks they share with `deskmage demo` ([`tasks`]) and the report
//! generator ([`report`]).
//!
//! Everything that is deskmage's own code (endpointer, runner, firewall,
//! frame pipeline, settle detection, kill switch) runs for real; the desktop,
//! the apps' reaction times and the audio are modeled and documented as such.
//!
//! [`device`] measures the real backends instead, on this Mac (`--device`).

#![forbid(unsafe_code)]

pub mod audio;
pub mod device;
#[cfg(feature = "phase3")]
pub mod phase3;
pub mod report;
pub mod rig;
pub mod rng;
pub mod scenarios;
pub mod sim;
pub mod tasks;

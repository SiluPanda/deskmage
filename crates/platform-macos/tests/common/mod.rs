//! Shared setup for the macOS integration tests: a real engine wired to
//! the real backends, scoped to one fixture process.

#![allow(dead_code)]

use std::sync::Arc;

use opendive_core::firewall::Firewall;
use opendive_core::gate::DenyAllGate;
use opendive_core::platform::{ObserveScope, PlatformInput};
use opendive_core::runner::{Engine, EngineConfig, EngineParts};
use opendive_core::snapshot::{ElementSource, RawElement, RawSnapshot, Role};
use opendive_platform_macos::ax::MacAccessibility;
use opendive_platform_macos::input::MacInput;
use opendive_platform_macos::system;

pub fn visible() -> ObserveScope {
    ObserveScope {
        visible_only: true,
        ..Default::default()
    }
}

pub fn find<'a>(s: &'a RawSnapshot, label: &str, role: Role) -> &'a RawElement {
    s.elements
        .iter()
        .find(|e| e.label == label && e.role == role)
        .unwrap_or_else(|| {
            let all: Vec<String> = s
                .elements
                .iter()
                .map(|e| format!("{:?} {:?}", e.role, e.label))
                .collect();
            panic!("no {role:?} {label:?} among {all:#?}")
        })
}

/// An engine acting only in `pid`, with real AX and real input.
pub fn engine_for(pid: i32, input: Arc<dyn PlatformInput>) -> (Arc<Engine>, Arc<MacAccessibility>) {
    let ax = Arc::new(MacAccessibility::scoped_to(pid));
    let screen = system::displays().expect("displays")[0].frame;
    let engine = Engine::new(EngineParts {
        primary: ax.clone(),
        primary_source: ElementSource::Ax,
        extra: Vec::new(),
        input,
        overlay: None,
        audio: None,
        capture: None,
        tools: None,
        grounder: None,
        decisions: None,
        gate: Arc::new(DenyAllGate),
        firewall: Firewall::default(),
        config: EngineConfig {
            screen,
            ..Default::default()
        },
    });
    ax.attach(engine.router().clone());
    (engine, ax)
}

pub fn default_engine(pid: i32) -> (Arc<Engine>, Arc<MacAccessibility>) {
    engine_for(pid, Arc::new(MacInput::new()))
}

pub fn percentile(sorted: &[f64], p: f64) -> f64 {
    let i = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[i.min(sorted.len() - 1)]
}

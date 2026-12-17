//! A simulated desktop wired to a real engine.

use std::sync::Arc;

use opendive_core::events::UiEventKind;
use opendive_core::firewall::Firewall;
use opendive_core::gate::{ConfirmationGate, DenyAllGate};
use opendive_core::platform::{PlatformAudio, PlatformCapture, PlatformOverlay};
use opendive_core::runner::{Engine, EngineConfig, EngineParts};
use opendive_core::shadow::ShadowTools;
use opendive_core::snapshot::ElementSource;
use tokio::sync::broadcast::error::RecvError;

use crate::sim::{SimConfig, SimDesktop};

pub struct Rig {
    pub sim: Arc<SimDesktop>,
    pub engine: Arc<Engine>,
    frames: Option<tokio::task::JoinHandle<()>>,
}

impl Rig {
    pub fn new(
        sim_cfg: SimConfig,
        engine_cfg: EngineConfig,
        gate: Arc<dyn ConfirmationGate>,
    ) -> Self {
        Self::with_tools(sim_cfg, engine_cfg, gate, None)
    }

    /// With a workspace's shadow tools (`tool` steps).
    pub fn with_tools(
        sim_cfg: SimConfig,
        mut engine_cfg: EngineConfig,
        gate: Arc<dyn ConfirmationGate>,
        tools: Option<Arc<ShadowTools>>,
    ) -> Self {
        engine_cfg.screen = sim_cfg.screen;
        let sim = SimDesktop::new(sim_cfg);
        let engine = Engine::new(EngineParts {
            primary: sim.clone(),
            primary_source: ElementSource::Sim,
            extra: Vec::new(),
            input: sim.clone(),
            overlay: Some(sim.clone() as Arc<dyn PlatformOverlay>),
            audio: Some(sim.clone() as Arc<dyn PlatformAudio>),
            capture: Some(sim.clone() as Arc<dyn PlatformCapture>),
            tools,
            gate,
            firewall: Firewall::default(),
            config: engine_cfg,
        });
        sim.attach(engine.router().clone());
        Self {
            sim,
            engine,
            frames: None,
        }
    }

    /// Default sim + engine, denying every Red action.
    pub fn basic(sim_cfg: SimConfig) -> Self {
        Self::new(sim_cfg, EngineConfig::default(), Arc::new(DenyAllGate))
    }

    /// [`Rig::basic`], with a workspace's shadow tools.
    pub fn basic_with_tools(sim_cfg: SimConfig, tools: Option<Arc<ShadowTools>>) -> Self {
        Self::with_tools(
            sim_cfg,
            EngineConfig::default(),
            Arc::new(DenyAllGate),
            tools,
        )
    }

    /// Start the simulated capture stream.
    pub fn start_frames(&mut self) {
        if self.frames.is_none() {
            self.frames = Some(self.sim.spawn_frames(self.engine.router().clone()));
        }
    }

    /// Wait (event-driven) until `n` more frames have been processed.
    pub async fn wait_frames(&self, n: u64) {
        let mut rx = self.engine.router().bus().subscribe();
        let mut seen = 0;
        while seen < n {
            match rx.recv().await {
                Ok(ev) if matches!(ev.kind, UiEventKind::Frame(_)) => seen += 1,
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return,
            }
        }
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        if let Some(f) = self.frames.take() {
            f.abort();
        }
    }
}

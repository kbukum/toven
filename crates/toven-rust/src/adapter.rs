//! [`RustAdapter`] — the configured cargo adapter the engine drives.

use std::sync::Arc;

use rskit_errors::AppResult;
use toven_ports::{
    CommonEcosystemConfig, ConfiguredAdapter, DiscoverRequest, DiscoverResponse, ReleaseAdapter,
    RunStrategy, TaskKind, ToolRunner, ToolchainProbe,
};

use crate::config::RustConfig;
use crate::discovery;
use crate::release::CargoRegistryTarget;
use crate::tasks;
use crate::toolchain;

/// The configured cargo adapter: a baked [`RustConfig`].
///
/// Constructed by [`RustProvider::configure`](toven_ports::Provider::configure)
/// and held by the engine as `dyn ConfiguredAdapter`. The runnable task table
/// is read from the parsed config (`common().tasks`), not from the adapter.
#[derive(Clone)]
pub struct RustAdapter {
    config: RustConfig,
    runner: Arc<dyn ToolRunner>,
}

impl RustAdapter {
    /// Construct an adapter from a baked config.
    #[must_use]
    pub fn new(config: RustConfig, runner: Arc<dyn ToolRunner>) -> Self {
        Self { config, runner }
    }
}

impl ConfiguredAdapter for RustAdapter {
    fn discover(&self, request: &DiscoverRequest) -> AppResult<DiscoverResponse> {
        discovery::discover(&self.config, request, self.runner.as_ref())
    }

    fn toolchain_probe(&self) -> ToolchainProbe {
        toolchain::cargo_probe()
    }

    fn run_strategy_default(&self, kind: TaskKind) -> RunStrategy {
        self.config
            .common
            .run_strategy
            .unwrap_or_else(|| tasks::default_run_strategy(kind))
    }

    fn release_target(
        &self,
        project_root: &std::path::Path,
        _reader: &dyn toven_ports::VcsReader,
    ) -> AppResult<Option<Box<dyn ReleaseAdapter>>> {
        Ok(Some(Box::new(CargoRegistryTarget::new(
            self.runner.clone(),
            project_root,
        ))))
    }

    fn common(&self) -> &CommonEcosystemConfig {
        &self.config.common
    }
}

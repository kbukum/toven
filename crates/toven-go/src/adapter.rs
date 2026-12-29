//! [`GoAdapter`] — the configured `go` adapter the engine drives.

use std::sync::Arc;

use rskit_errors::AppResult;
use toven_model::AbsPath;
use toven_ports::{
    CommonEcosystemConfig, ConfiguredAdapter, DiscoverRequest, DiscoverResponse, DoctorScope,
    ReleaseAdapter, RunStrategy, TaskKind, ToolRunner, ToolchainProbe, VcsReader,
};

use crate::config::GoConfig;
use crate::discovery;
use crate::doctor;
use crate::exec::GoTool;
use crate::release::GoVcsTarget;
use crate::tasks;
use crate::toolchain;

/// The configured `go` adapter: a baked [`GoConfig`].
///
/// Constructed by [`GoProvider::configure`](toven_ports::Provider::configure)
/// and held by the engine as `dyn ConfiguredAdapter`. The runnable task table
/// is read from the parsed config (`common().tasks`), not from the adapter.
#[derive(Clone)]
pub struct GoAdapter {
    config: GoConfig,
    runner: Arc<dyn ToolRunner>,
}

impl GoAdapter {
    /// Construct an adapter from a baked config.
    #[must_use]
    pub fn new(config: GoConfig, runner: Arc<dyn ToolRunner>) -> Self {
        Self { config, runner }
    }

    /// The shared invocation seam for this adapter's `go` calls.
    fn go(&self) -> GoTool {
        GoTool::new(self.runner.clone())
    }
}

impl ConfiguredAdapter for GoAdapter {
    fn discover(&self, request: &DiscoverRequest) -> AppResult<DiscoverResponse> {
        discovery::discover(&self.config, request, &self.go())
    }

    fn toolchain_probe(&self) -> ToolchainProbe {
        toolchain::go_probe()
    }

    fn doctor(&self, project_root: &AbsPath) -> AppResult<DoctorScope> {
        doctor::scope(&self.config, project_root.as_path(), &self.go())
    }

    fn run_strategy_default(&self, kind: TaskKind) -> RunStrategy {
        self.config
            .common
            .run_strategy
            .unwrap_or_else(|| tasks::default_run_strategy(kind))
    }

    fn compute_budget_env(&self) -> Vec<String> {
        // Each `go` invocation fans out one process per module and, left
        // unbounded, defaults its own parallelism to the whole machine. The
        // engine hands each process its share of the compute budget through
        // `GOMAXPROCS`.
        vec!["GOMAXPROCS".to_string()]
    }

    fn release_target(
        &self,
        project_root: &std::path::Path,
        reader: &dyn VcsReader,
    ) -> AppResult<Option<Box<dyn ReleaseAdapter>>> {
        Ok(Some(Box::new(GoVcsTarget::new(
            self.runner.clone(),
            project_root,
            super::release::reachable_tags(reader)?,
        ))))
    }

    fn common(&self) -> &CommonEcosystemConfig {
        &self.config.common
    }
}

//! Stop-signal handling for the synchronous, mutating release verbs.

use std::sync::Arc;

use rskit_cli::{CancellationToken, ShutdownController, ShutdownPolicy};
use rskit_errors::{AppError, AppResult};
use rskit_process::ShutdownSubscription;
use toven_exec::ProcessSupervisor;

/// Catches stop signals while a release verb runs on the calling thread.
///
/// The first signal cancels [`token`](Self::token) and reaps every supervised
/// tool, so the release stops and restores what it can; a second one exits.
pub(super) struct Interrupts {
    controller: ShutdownController,
    _backstop: ShutdownSubscription,
    // Dropped last: it drives the signal and backstop tasks above.
    _runtime: tokio::runtime::Runtime,
}

impl Interrupts {
    pub(super) fn install(supervisor: &Arc<ProcessSupervisor>) -> AppResult<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .map_err(AppError::internal)?;
        let (controller, backstop) = runtime.block_on(async {
            let controller = ShutdownController::install(ShutdownPolicy::default())?;
            let backstop = supervisor.subscribe_shutdown(controller.token())?;
            Ok::<_, AppError>((controller, backstop))
        })?;
        Ok(Self {
            controller,
            _backstop: backstop,
            _runtime: runtime,
        })
    }

    pub(super) fn token(&self) -> CancellationToken {
        self.controller.token()
    }
}

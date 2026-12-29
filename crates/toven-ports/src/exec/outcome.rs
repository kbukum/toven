//! Outcomes returned by a [`CommandRunner`](super::CommandRunner).
//!
//! A normal invocation produces a [`RunOutcome`] (it ran to completion). A
//! persistent invocation produces a [`StartOutcome`]: either it reached
//! readiness and handed back a [`HeldProcess`] for the engine to hold and later
//! tear down, or it failed readiness.

use rskit_errors::AppResult;
use tokio_util::sync::CancellationToken;
use toven_model::UnitOutput;

/// The result of running a normal (non-persistent) invocation to completion.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct RunOutcome {
    /// Whether the process exited successfully (exit code `0`).
    pub success: bool,
    /// The process exit code, or `None` if it was killed by a signal.
    pub exit_code: Option<i32>,
    /// Whether the run was stopped through its cancellation token before it
    /// finished. A cancelled run is never `success`; the caller reports it as
    /// cancelled rather than failed.
    pub cancelled: bool,
    /// Raw child output captured during the run, in arrival order.
    ///
    /// The wave walk routes these chunks through the per-unit output channel
    /// (buffered into one labeled block for normal units).
    pub output: Vec<UnitOutput>,
}

impl RunOutcome {
    /// A successful outcome (exit code `0`) carrying `output`.
    #[must_use]
    pub const fn succeeded(output: Vec<UnitOutput>) -> Self {
        Self {
            success: true,
            exit_code: Some(0),
            cancelled: false,
            output,
        }
    }

    /// A failed outcome with `exit_code` carrying `output`.
    #[must_use]
    pub const fn failed(exit_code: Option<i32>, output: Vec<UnitOutput>) -> Self {
        Self {
            success: false,
            exit_code,
            cancelled: false,
            output,
        }
    }

    /// An outcome for a run stopped through its cancellation token, keeping
    /// any `output` produced before the stop.
    #[must_use]
    pub const fn cancelled(output: Vec<UnitOutput>) -> Self {
        Self {
            success: false,
            exit_code: None,
            cancelled: true,
            output,
        }
    }
}

/// A running persistent process held in the background after readiness.
///
/// The engine keeps these in a reference-counted held set. A unit with
/// dependents is torn down (`shutdown`) once they drain; a unit with none is a
/// goal the run stays on (`wait`) until it exits or the run is cancelled. Both
/// calls block (they mirror `rskit-process`'s blocking persistent teardown).
pub trait HeldProcess: Send + Sync {
    /// The unit id of the held process (for teardown reporting + LIFO order).
    fn unit_id(&self) -> &str;

    /// Cancelling this token makes [`wait`](Self::wait) stop the process.
    fn stopper(&self) -> CancellationToken;

    /// Block until the process exits by itself or its stopper is cancelled.
    ///
    /// # Errors
    /// Propagates a wait or teardown failure.
    fn wait(self: Box<Self>) -> AppResult<HeldExit>;

    /// Stop the held process, reporting whether it had already exited.
    ///
    /// # Errors
    /// Propagates a teardown failure (e.g. the process could not be signalled).
    fn shutdown(self: Box<Self>) -> AppResult<HeldExit>;
}

/// How a held persistent process ended.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum HeldExit {
    /// Toven stopped it while it was running.
    Stopped,
    /// It exited by itself.
    Exited {
        /// Exit code, or `None` when a signal killed it.
        exit_code: Option<i32>,
    },
}

impl HeldExit {
    /// Whether the process died on its own without exiting successfully.
    #[must_use]
    pub const fn crashed(self) -> bool {
        matches!(self, Self::Exited { exit_code } if !matches!(exit_code, Some(0)))
    }
}

/// The result of starting a persistent invocation.
///
/// Intentionally closed (not `#[non_exhaustive]`): a persistent start is a
/// binary lifecycle outcome — it either reached readiness
/// ([`StartOutcome::Ready`]) or it did not ([`StartOutcome::FailedReadiness`]).
/// There is no third outcome, so callers (the engine work pool) match it
/// exhaustively on purpose.
pub enum StartOutcome {
    /// The process reached readiness; it is now held in the background.
    Ready {
        /// Raw output captured up to the readiness point.
        output: Vec<UnitOutput>,
        /// The held process handle the engine owns until teardown.
        process: Box<dyn HeldProcess>,
    },
    /// The process never reached readiness (timeout or early crash) — a
    /// failure.
    FailedReadiness {
        /// Raw output captured before the readiness failure.
        output: Vec<UnitOutput>,
    },
}

impl StartOutcome {
    /// Whether the persistent unit reached readiness (unblocks dependents).
    #[must_use]
    pub const fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. })
    }
}

impl std::fmt::Debug for StartOutcome {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ready { output, process } => formatter
                .debug_struct("Ready")
                .field("unit_id", &process.unit_id())
                .field("output_chunks", &output.len())
                .finish(),
            Self::FailedReadiness { output } => formatter
                .debug_struct("FailedReadiness")
                .field("output_chunks", &output.len())
                .finish(),
        }
    }
}

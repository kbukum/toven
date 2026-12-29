//! Reference-counted held set for persistent units.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use rskit_errors::{AppError, AppResult, ErrorCode};
use tokio_util::sync::CancellationToken;
use toven_model::Plan;
use toven_ports::{HeldExit, HeldProcess};

use super::teardown::TeardownRegistry;

/// Cloneable handle around a single owned [`HeldProcess`].
#[derive(Clone)]
pub(in crate::apply) struct SharedHeldProcess {
    unit_id: String,
    stop: CancellationToken,
    inner: Arc<Mutex<Option<Box<dyn HeldProcess>>>>,
    exit: Arc<Mutex<Option<HeldExit>>>,
}

impl SharedHeldProcess {
    /// Wrap a held process.
    #[must_use]
    pub(in crate::apply) fn new(process: Box<dyn HeldProcess>) -> Self {
        let unit_id = process.unit_id().to_string();
        let stop = process.stopper();
        Self {
            unit_id,
            stop,
            inner: Arc::new(Mutex::new(Some(process))),
            exit: Arc::new(Mutex::new(None)),
        }
    }

    /// Unit id for this process.
    pub(in crate::apply) fn unit_id(&self) -> &str {
        &self.unit_id
    }

    /// Ask a blocked [`wait`](Self::wait) to stop the process.
    pub(in crate::apply) fn stop(&self) {
        self.stop.cancel();
    }

    /// How the process ended, once it has.
    pub(in crate::apply) fn exit(&self) -> AppResult<Option<HeldExit>> {
        self.exit
            .lock()
            .map(|exit| *exit)
            .map_err(|_| lock_poisoned())
    }

    /// Shut down the process once; later calls are no-ops.
    pub(in crate::apply) fn shutdown(&self) -> AppResult<()> {
        self.end(HeldProcess::shutdown)
    }

    /// Block until the process exits or [`stop`](Self::stop) is called.
    pub(in crate::apply) fn wait(&self) -> AppResult<()> {
        self.end(HeldProcess::wait)
    }

    fn end(&self, end: fn(Box<dyn HeldProcess>) -> AppResult<HeldExit>) -> AppResult<()> {
        let process = self.inner.lock().map_err(|_| lock_poisoned())?.take();
        if let Some(process) = process {
            let exit = end(process)?;
            *self.exit.lock().map_err(|_| lock_poisoned())? = Some(exit);
        }
        Ok(())
    }

    /// Shut the process down on a blocking thread, so an async caller can keep
    /// draining the bounded live-output bridge while shutdown waits on the
    /// process's reader threads to join. Running [`shutdown`](Self::shutdown)
    /// inline on the runtime would stall draining and risk deadlocking a reader
    /// thread parked in `blocking_send`.
    pub(in crate::apply) async fn shutdown_offloaded(self) -> AppResult<()> {
        tokio::task::spawn_blocking(move || self.shutdown())
            .await
            .map_err(AppError::internal)?
    }
}

struct HeldEntry {
    process: SharedHeldProcess,
    remaining: BTreeSet<String>,
    hold_until_end: bool,
}

/// Tracks ready persistent units until their dependents drain.
pub(in crate::apply) struct HeldSet {
    dependencies: BTreeMap<String, BTreeSet<String>>,
    entries: BTreeMap<String, HeldEntry>,
    order: Vec<String>,
    teardown: TeardownRegistry,
}

impl HeldSet {
    /// Build a held-set policy for `plan`.
    #[must_use]
    pub(in crate::apply) fn new(plan: &Plan) -> Self {
        Self {
            dependencies: dependent_sets(plan),
            entries: BTreeMap::new(),
            order: Vec::new(),
            teardown: TeardownRegistry::new(),
        }
    }

    /// Register a ready persistent process.
    pub(in crate::apply) fn hold(&mut self, process: SharedHeldProcess) {
        let unit_id = process.unit_id().to_string();
        let remaining = self.dependencies.get(&unit_id).cloned().unwrap_or_default();
        let hold_until_end = remaining.is_empty();
        self.teardown.register(process.clone());
        self.order.push(unit_id.clone());
        self.entries.insert(
            unit_id,
            HeldEntry {
                process,
                remaining,
                hold_until_end,
            },
        );
    }

    /// Mark `unit_id` drained and return held units whose dependent sets are
    /// empty.
    pub(in crate::apply) fn dependent_finished(&mut self, unit_id: &str) -> Vec<String> {
        let mut ready = Vec::new();
        for (held_id, entry) in &mut self.entries {
            if entry.hold_until_end {
                continue;
            }
            entry.remaining.remove(unit_id);
            if entry.remaining.is_empty() {
                ready.push(held_id.clone());
            }
        }
        ready
    }

    /// Remove one held unit and hand back its process handle for teardown.
    ///
    /// Returns `None` when the unit is not (or no longer) held. The caller runs
    /// the blocking shutdown off-thread via
    /// [`SharedHeldProcess::shutdown_offloaded`] while it keeps draining live
    /// output, so a process parked on a full bounded bridge can still join.
    pub(in crate::apply) fn take_for_teardown(
        &mut self,
        unit_id: &str,
    ) -> Option<SharedHeldProcess> {
        self.entries.remove(unit_id).map(|entry| entry.process)
    }

    /// Remove every held goal (a persistent unit nothing depends on), in start
    /// order. The caller waits on them.
    pub(in crate::apply) fn take_goals(&mut self) -> Vec<SharedHeldProcess> {
        let goals: Vec<String> = self
            .order
            .iter()
            .filter(|unit_id| {
                self.entries
                    .get(*unit_id)
                    .is_some_and(|entry| entry.hold_until_end)
            })
            .cloned()
            .collect();
        goals
            .iter()
            .filter_map(|unit_id| self.take_for_teardown(unit_id))
            .collect()
    }

    /// Tear down everything still held through the registry's LIFO backstop.
    pub(in crate::apply) async fn teardown_all(&mut self) -> AppResult<Vec<SharedHeldProcess>> {
        let torn_down = self
            .order
            .iter()
            .rev()
            .filter_map(|unit_id| self.entries.get(unit_id))
            .map(|entry| entry.process.clone())
            .collect::<Vec<_>>();
        self.teardown.stop_all().await?;
        self.entries.clear();
        self.order.clear();
        Ok(torn_down)
    }
}

fn lock_poisoned() -> AppError {
    AppError::new(ErrorCode::Internal, "held process lock poisoned")
}

/// The persistent units nothing in `plan` depends on: a run stays on them
/// until they exit or it is cancelled.
#[allow(clippy::redundant_pub_crate)]
pub(crate) fn goal_ids(plan: &Plan) -> Vec<String> {
    dependent_sets(plan)
        .into_iter()
        .filter(|(_, dependents)| dependents.is_empty())
        .map(|(id, _)| id)
        .collect()
}

fn dependent_sets(plan: &Plan) -> BTreeMap<String, BTreeSet<String>> {
    let mut direct: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for unit in &plan.units {
        for dependency in &unit.depends_on {
            direct
                .entry(dependency.clone())
                .or_default()
                .push(unit.id.clone());
        }
    }
    plan.units
        .iter()
        .filter(|unit| unit.persistent)
        .map(|unit| (unit.id.clone(), transitive_dependents(&unit.id, &direct)))
        .collect()
}

fn transitive_dependents(
    unit_id: &str,
    direct: &BTreeMap<String, Vec<String>>,
) -> BTreeSet<String> {
    let mut dependents = BTreeSet::new();
    let mut pending = direct.get(unit_id).cloned().unwrap_or_default();
    while let Some(next) = pending.pop() {
        if dependents.insert(next.clone()) {
            pending.extend(direct.get(&next).cloned().unwrap_or_default());
        }
    }
    dependents
}

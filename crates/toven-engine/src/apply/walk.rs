//! Wave walk: cache-hit skip, grouped execution, failure gating, held teardown.

use std::collections::{BTreeMap, VecDeque};
use std::time::Instant;

use rskit_errors::{AppError, AppResult, ErrorCode};
use tokio::sync::mpsc::{Receiver, error::TryRecvError};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use toven_model::{CacheVerdict, Event, Plan, RunStats, UnitStatus};
use toven_ports::{CacheWriter, DroppedOutput, HeldExit, RawOutputSink, Reporter};

use crate::output::{OutputMode, UnitOutcome, UnitOutputChannel};

use super::ApplyOptions;
use super::budget::BudgetPlan;
use super::gating::{Gate, UnitState, unit_index};
use super::persistent::held::{HeldSet, SharedHeldProcess};
use super::pool::{ApplyPool, WorkItem, WorkOutcome};
use super::record::record_success;

/// The output outcome of a unit that ran to completion.
const fn outcome_of(success: bool) -> UnitOutcome {
    if success {
        UnitOutcome::Passed
    } else {
        UnitOutcome::Failed
    }
}

pub(super) struct Walker<'a, S: RawOutputSink> {
    plan: &'a Plan,
    cache: &'a dyn CacheWriter,
    reporter: &'a mut dyn Reporter,
    output: &'a mut UnitOutputChannel<S>,
    options: ApplyOptions,
    units: BTreeMap<String, toven_model::ExecutionUnit>,
    gate: Gate,
    held: HeldSet,
    stats: RunStats,
    dropped_output: DroppedOutput,
    /// How normal-unit output travels from the runner and renders in the
    /// channel (see [`super::options::normal_output`]).
    normal: super::options::NormalOutput,
    /// Whether the sink renders one live region per unit, so each executed unit
    /// is wrapped in a `begin_unit`/`end_unit` lifecycle.
    concurrent_live: bool,
    /// Executed units that opened a sink region and still owe an `end_unit`, so
    /// the lifecycle is perfectly paired regardless of which terminal path a
    /// unit takes.
    regioned: std::collections::HashSet<String>,
    /// Cooperative external cancellation (Ctrl+C); fires the fail-fast
    /// teardown.
    external_cancel: CancellationToken,
    /// Resolved compute-budget policy: the total thread budget and the
    /// per-ecosystem env names its share is injected through.
    budget: BudgetPlan,
    /// Number of units the current wave runs concurrently (`min(max_parallel,
    /// group count)`), the deterministic divisor for the per-unit budget share.
    wave_parallel: usize,
}

impl<'a, S: RawOutputSink> Walker<'a, S> {
    pub(super) fn new(
        plan: &'a Plan,
        cache: &'a dyn CacheWriter,
        reporter: &'a mut dyn Reporter,
        output: &'a mut UnitOutputChannel<S>,
        options: ApplyOptions,
        dropped_output: DroppedOutput,
        external_cancel: CancellationToken,
    ) -> Self {
        let concurrent_live = output.supports_concurrent_live();
        let normal =
            super::options::normal_output(&options, plan, concurrent_live, output.hides_passing());
        let budget = BudgetPlan::new(
            options.compute_budget,
            options.ecosystem_budgets.clone(),
            options.budget_env.clone(),
        );
        let mut stats = RunStats::new(plan.units.len());
        for unit in &plan.units {
            match unit.cache {
                CacheVerdict::Hit => stats.cache_hits += 1,
                CacheVerdict::Miss => stats.cache_misses += 1,
                CacheVerdict::Disabled => stats.cache_disabled += 1,
                CacheVerdict::Forced => stats.cache_forced += 1,
            }
        }
        Self {
            plan,
            cache,
            reporter,
            output,
            options,
            units: unit_index(plan),
            gate: super::gating::gate_for(plan),
            held: HeldSet::new(plan),
            stats,
            dropped_output,
            normal,
            concurrent_live,
            regioned: std::collections::HashSet::new(),
            external_cancel,
            budget,
            wave_parallel: 1,
        }
    }

    pub(super) async fn run(
        mut self,
        pool: ApplyPool,
        mut live_output: Receiver<toven_model::UnitOutput>,
    ) -> AppResult<RunStats> {
        let start = Instant::now();
        for unit in &self.plan.units {
            // Persistent units always render live. Normal units render live only when
            // nothing else can emit concurrently — serial or single-unit execution, and no
            // held persistent unit in the plan — and the run is not quiet; otherwise their
            // output is a deterministic per-unit block (or, when quiet, a failure tail).
            let mode = if unit.persistent || self.normal.live {
                OutputMode::Live
            } else {
                OutputMode::Buffered
            };
            self.output.register(unit.id.clone(), mode);
        }

        // Run the wave schedule, then tear down held processes and shut the pool down
        // unconditionally: an error from any wave must still release persistent child
        // processes and worker tasks instead of leaking them. The first failure (waves,
        // then teardown, then shutdown) is returned to the caller after cleanup has
        // run.
        //
        // Producers wait for bridge capacity, so the bridge is drained throughout
        // cleanup too: a worker or reader thread blocked on a full bridge could
        // otherwise never finish, and teardown or shutdown would deadlock.
        let wave_result = self.run_waves(&pool, &mut live_output).await;
        // A persistent unit nothing depends on is what the run was asked for: stay on
        // it until it exits or the run is cancelled.
        let hold_result = if wave_result.is_ok()
            && !self.stats.has_failures()
            && !self.external_cancel.is_cancelled()
        {
            self.hold_goals(&mut live_output).await
        } else {
            Ok(())
        };
        let teardown_result = self.teardown_held(&mut live_output).await;
        let shutdown_result =
            drain_while(pool.shutdown(), &mut *self.output, &mut live_output).await;

        wave_result?;
        hold_result?;
        let torn_down = teardown_result?;
        shutdown_result?;

        for process in torn_down {
            // Persistent units stream live, so there is no buffered block to flush; calling
            // `finish` would only clear the unit's Live mode and risk dropping late chunks.
            // The live channel is fully drained above (and again on drop), so emit the
            // terminal event without finishing.
            self.finish_held(&process)?;
        }
        self.cancel_unscheduled()?;
        self.stats.duration_ms = Some(start.elapsed().as_millis().try_into().unwrap_or(u64::MAX));
        self.stats.dropped_output_chunks = self.dropped_output.count();
        // Let the output sink emit any end-of-run epilogue (e.g. a consolidated failure
        // section) after the live area has drained but before the run summary, so
        // failing units land directly above the summary.
        self.output.finish_run()?;
        self.reporter.emit(&Event::RunFinished {
            summary: self.stats,
        })?;
        Ok(self.stats)
    }

    async fn run_waves(
        &mut self,
        pool: &ApplyPool,
        live_output: &mut Receiver<toven_model::UnitOutput>,
    ) -> AppResult<()> {
        for wave in &self.plan.waves {
            // Stop launching new waves once fail-fast tripped or Ctrl+C fired; the post-run
            // `cancel_unscheduled` sweep emits the terminal `Cancelled` events for whatever
            // stayed `Pending`.
            if self.external_cancel.is_cancelled()
                || (self.options.fail_fast && self.stats.has_failures())
            {
                break;
            }
            self.run_wave(wave, pool, live_output).await?;
        }
        self.drain_live_output(live_output)?;
        Ok(())
    }

    /// Emit a terminal `Cancelled` event for every planned unit that never
    /// reached a terminal state.
    ///
    /// Fail-fast can abort the run before later waves are scheduled, and an
    /// in-flight unit's worker can be cancelled mid-run; in both cases the unit
    /// stays `Pending` in the gate. Without this sweep those units would carry
    /// no terminal `UnitFinished` event, leaving the event stream short of
    /// `planned_units` and indistinguishable from units that were never in the
    /// plan. Plan order is preserved for deterministic output.
    fn cancel_unscheduled(&mut self) -> AppResult<()> {
        let plan = self.plan;
        for unit in &plan.units {
            if !matches!(self.gate.state(&unit.id), UnitState::Pending) {
                continue;
            }
            // Buffered units finish to flush any captured block and release the per-unit
            // channel state now. Persistent units stream live, so finishing would clear
            // their Live mode and risk dropping late chunks; the live channel is already
            // drained, so only the terminal event is emitted.
            if !unit.persistent {
                self.output.finish(&unit.id, UnitOutcome::Failed)?;
            }
            self.stats.cancelled_units += 1;
            let unit_id = unit.id.clone();
            self.finish_unit_event(&unit_id, UnitStatus::Cancelled)?;
        }
        Ok(())
    }

    /// Wait on the held goals while draining live output, until every one has
    /// exited or the run is cancelled. A goal that crashes fails the run; under
    /// fail-fast it also stops the others.
    async fn hold_goals(
        &mut self,
        live_output: &mut Receiver<toven_model::UnitOutput>,
    ) -> AppResult<()> {
        let goals = self.held.take_goals();
        let mut waits = JoinSet::new();
        for goal in &goals {
            let waiting = goal.clone();
            waits.spawn_blocking(move || waiting.wait().map(|()| waiting));
        }
        let external_cancel = self.external_cancel.clone();
        let mut stopping = false;
        let mut first_error = None;
        while !waits.is_empty() {
            tokio::select! {
                () = external_cancel.cancelled(), if !stopping => {
                    stopping = true;
                    goals.iter().for_each(SharedHeldProcess::stop);
                }
                Some(chunk) = live_output.recv() => self.output.push(chunk)?,
                Some(joined) = waits.join_next() => {
                    match joined.map_err(AppError::internal).and_then(|result| result) {
                        Ok(goal) => {
                            self.drain_live_output(live_output)?;
                            if self.finish_held(&goal)? && self.options.fail_fast {
                                stopping = true;
                                goals.iter().for_each(SharedHeldProcess::stop);
                            }
                        }
                        Err(error) => {
                            stopping = true;
                            goals.iter().for_each(SharedHeldProcess::stop);
                            first_error.get_or_insert(error);
                        }
                    }
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    /// Emit a held unit's terminal event: failed when it crashed on its own,
    /// else torn down. Returns whether it failed.
    fn finish_held(&mut self, process: &SharedHeldProcess) -> AppResult<bool> {
        let crashed = match process.exit()? {
            // A stop signal reaches the children directly, so their exit is ours.
            Some(HeldExit::Exited { exit_code })
                if HeldExit::Exited { exit_code }.crashed()
                    && !self.external_cancel.is_cancelled() =>
            {
                Some(exit_code)
            }
            _ => None,
        };
        let unit_id = process.unit_id().to_string();
        if let Some(exit_code) = crashed {
            self.stats.failed_units += 1;
            self.emit_finish(&unit_id, UnitStatus::Failed, exit_code)?;
            Ok(true)
        } else {
            self.finish_unit_event(&unit_id, UnitStatus::TornDown)?;
            Ok(false)
        }
    }

    /// Tear down every held persistent process while draining live output
    /// concurrently, so reader threads blocked on a full bridge can finish.
    async fn teardown_held(
        &mut self,
        live_output: &mut Receiver<toven_model::UnitOutput>,
    ) -> AppResult<Vec<SharedHeldProcess>> {
        drain_while(self.held.teardown_all(), &mut *self.output, live_output).await
    }

    async fn run_wave(
        &mut self,
        wave: &[String],
        pool: &ApplyPool,
        live_output: &mut Receiver<toven_model::UnitOutput>,
    ) -> AppResult<()> {
        let mut groups = BTreeMap::<String, VecDeque<String>>::new();
        for unit_id in wave {
            if !matches!(self.gate.state(unit_id), UnitState::Pending) {
                continue;
            }
            let unit = self.unit(unit_id)?;
            if unit.cache.is_hit() {
                self.cached(unit_id, live_output).await?;
                continue;
            }
            let group = unit
                .resource_group
                .clone()
                .unwrap_or_else(|| format!("unit:{unit_id}"));
            groups.entry(group).or_default().push_back(unit_id.clone());
        }
        // Each resource group runs one unit at a time, so the wave's concurrency
        // is its group count, capped by the pool. This is the deterministic
        // divisor for the compute-budget share (derived from plan structure, not
        // live scheduling), so plans and goldens stay stable.
        self.wave_parallel = self.options.max_parallel.min(groups.len()).max(1);
        self.run_groups(groups, pool, live_output).await
    }

    async fn run_groups(
        &mut self,
        groups: BTreeMap<String, VecDeque<String>>,
        pool: &ApplyPool,
        live_output: &mut Receiver<toven_model::UnitOutput>,
    ) -> AppResult<()> {
        let mut joins = JoinSet::new();
        let mut cancels = Vec::<CancellationToken>::new();
        let result = self
            .drive_groups(groups, pool, live_output, &mut joins, &mut cancels)
            .await;
        if result.is_err() {
            pool.close();
            for cancel in &cancels {
                cancel.cancel();
            }
            // Wait for the cancelled siblings, draining their output so none blocks on a
            // full bridge. Their results are moot once the run has failed.
            while !joins.is_empty() {
                tokio::select! {
                    Some(chunk) = live_output.recv() => self.output.push(chunk)?,
                    Some(_) = joins.join_next() => {}
                }
            }
        }
        result?;
        self.drain_live_output(live_output)
    }

    async fn drive_groups(
        &mut self,
        groups: BTreeMap<String, VecDeque<String>>,
        pool: &ApplyPool,
        live_output: &mut Receiver<toven_model::UnitOutput>,
        joins: &mut JoinSet<(usize, String, AppResult<WorkOutcome>)>,
        cancels: &mut Vec<CancellationToken>,
    ) -> AppResult<()> {
        // Flatten to indexed queues, preserving the deterministic group order; the
        // index is the group's stable identity for compute-budget attribution and
        // for resubmitting the next unit within the same group.
        let mut groups: Vec<VecDeque<String>> = groups.into_values().collect();
        // Keep at most `wave_parallel` units in flight rather than submitting every
        // group up front: over-submitting lets the pool start a later unit the instant
        // an earlier one's worker returns, so its live output can be drained ahead of
        // the earlier unit's terminal event and corrupt the single linear stream (the
        // `--jobs 1` byte-stable ordering). `next_group` is the cursor over not-yet-
        // started groups; a group is (re)activated only as an in-flight slot frees.
        let mut next_group = 0;
        while next_group < groups.len() && cancels.len() < self.wave_parallel {
            self.submit_next(next_group, &mut groups[next_group], pool, joins, cancels)
                .await?;
            next_group += 1;
        }

        let mut teardown_cancelled = false;
        // A clone so the cancel future can be awaited in `select!` without borrowing
        // `self` (the other branch needs `&mut self`).
        let external_cancel = self.external_cancel.clone();
        while !joins.is_empty() {
            let joined = tokio::select! {
                // Ctrl+C (or any external cancel): fire the same teardown a fail-fast failure does — stop scheduling, SIGTERM every in-flight worker, then fall through to held teardown / pool shutdown so no child process is abandoned. Guarded so the already-ready cancelled future cannot busy-spin the loop.
                () = external_cancel.cancelled(), if !teardown_cancelled => {
                    pool.close();
                    teardown_cancelled = true;
                    for cancel in cancels.iter() {
                        cancel.cancel();
                    }
                    continue;
                }
                Some(chunk) = live_output.recv() => {
                    self.output.push(chunk)?;
                    continue;
                }
                joined = joins.join_next() => joined,
            };
            let Some(joined) = joined else {
                break;
            };
            let (group_index, unit_id, result) = joined.map_err(AppError::internal)?;
            let failed = match result {
                Ok(outcome) => self.finish_result(&unit_id, outcome, live_output).await?,
                // A cancelled worker leaves its unit `Pending`; the post-wave `cancel_unscheduled`
                // sweep emits its terminal `Cancelled` event and finishes its channel, so dropping
                // the error here is safe rather than lossy.
                Err(error) if teardown_cancelled && error.code() == ErrorCode::Cancelled => {
                    continue;
                }
                Err(error) => {
                    let finish = async {
                        self.drain_live_output(live_output)?;
                        self.output.finish(&unit_id, UnitOutcome::Failed)?;
                        self.failed(&unit_id, UnitStatus::Failed, None, live_output)
                            .await
                    }
                    .await;
                    return Err(match finish {
                        Ok(()) => error,
                        Err(reporting_error) => {
                            error.with_detail("reporting_error", reporting_error.to_string())
                        }
                    });
                }
            };
            if failed && self.options.fail_fast {
                pool.close();
                teardown_cancelled = true;
                for cancel in cancels.iter() {
                    cancel.cancel();
                }
            }
            if !(teardown_cancelled || failed && self.options.fail_fast) {
                // The finished unit freed one in-flight slot. Prefer the next unit in the
                // same resource group (groups run one unit at a time); once that group is
                // exhausted, advance the cursor to activate the next not-yet-started group.
                // This keeps in-flight units at `wave_parallel` without over-submitting.
                if groups[group_index].is_empty() {
                    while next_group < groups.len() {
                        let index = next_group;
                        next_group += 1;
                        if !groups[index].is_empty() {
                            self.submit_next(index, &mut groups[index], pool, joins, cancels)
                                .await?;
                            break;
                        }
                    }
                } else {
                    self.submit_next(group_index, &mut groups[group_index], pool, joins, cancels)
                        .await?;
                }
            }
        }
        Ok(())
    }

    async fn submit_next(
        &mut self,
        group_index: usize,
        group: &mut VecDeque<String>,
        pool: &ApplyPool,
        joins: &mut JoinSet<(usize, String, AppResult<WorkOutcome>)>,
        cancels: &mut Vec<CancellationToken>,
    ) -> AppResult<()> {
        let Some(unit_id) = group.pop_front() else {
            return Ok(());
        };
        let unit = self.unit(&unit_id)?.clone();
        let extra_env = if self.budget.is_active() {
            let scope = toven_model::EcosystemScope::new(
                unit.module.member().cloned(),
                unit.module.module().ecosystem.clone(),
            );
            self.budget.env_for(&scope, self.wave_parallel)
        } else {
            std::collections::BTreeMap::new()
        };
        let handle = pool.submit(WorkItem::new(unit, extra_env)).await?;
        self.reporter.emit(&Event::UnitStarted {
            unit_id: unit_id.clone(),
        })?;
        self.begin_region(&unit_id)?;
        cancels.push(handle.cancel_token());
        joins.spawn(async move {
            let result = handle.result().await;
            (group_index, unit_id, result)
        });
        Ok(())
    }

    async fn finish_result(
        &mut self,
        unit_id: &str,
        result: WorkOutcome,
        live_output: &mut Receiver<toven_model::UnitOutput>,
    ) -> AppResult<bool> {
        match result {
            WorkOutcome::Normal {
                success,
                exit_code,
                output,
            } => {
                // Readers finish before the runner returns; drain their queued chunks before clearing channel state.
                self.drain_live_output(live_output)?;
                self.route_output(unit_id, output, outcome_of(success))?;
                if success {
                    self.succeeded(unit_id, live_output).await?;
                    Ok(false)
                } else {
                    self.failed(unit_id, UnitStatus::Failed, exit_code, live_output)
                        .await?;
                    Ok(true)
                }
            }
            WorkOutcome::Cancelled { output } => {
                // Keep the output produced before the stop, but leave the unit `Pending`: the
                // `cancel_unscheduled` sweep emits its single terminal `Cancelled` event and
                // finishes its channel, exactly as for a unit that never started.
                self.drain_live_output(live_output)?;
                self.route_output_chunks(output)?;
                Ok(false)
            }
            WorkOutcome::TimedOut { output } => {
                self.drain_live_output(live_output)?;
                self.route_output(unit_id, output, UnitOutcome::Failed)?;
                self.failed(unit_id, UnitStatus::TimedOut, None, live_output)
                    .await?;
                Ok(true)
            }
            WorkOutcome::PersistentReady { output, process } => {
                self.route_output_chunks(output)?;
                self.held.hold(process);
                self.reporter.emit(&Event::UnitReady {
                    unit_id: unit_id.to_string(),
                })?;
                self.stats.ran_units += 1;
                self.gate.satisfy(unit_id);
                self.drain_dependents(unit_id, live_output).await?;
                Ok(false)
            }
            WorkOutcome::FailedReadiness { output } => {
                // Persistent units stream live; routing the synthetic readiness error as a live
                // chunk (without `finish`) keeps the unit's Live mode registered so any late
                // chunks the failed process already emitted are still flushed by a later
                // `drain_live_output` instead of being dropped as a fresh unregistered unit.
                self.route_output_chunks(output)?;
                self.failed(unit_id, UnitStatus::FailedReadiness, None, live_output)
                    .await?;
                Ok(true)
            }
        }
    }

    async fn cached(
        &mut self,
        unit_id: &str,
        live_output: &mut Receiver<toven_model::UnitOutput>,
    ) -> AppResult<()> {
        self.stats.cached_units += 1;
        self.gate.satisfy(unit_id);
        // A cache hit produces no output, but the unit was registered with a channel
        // mode at run start; finish it so its per-unit channel state is released now
        // rather than lingering until the channel is dropped.
        self.output.finish(unit_id, UnitOutcome::Passed)?;
        self.finish_unit_event(unit_id, UnitStatus::Cached)?;
        self.drain_dependents(unit_id, live_output).await
    }

    async fn succeeded(
        &mut self,
        unit_id: &str,
        live_output: &mut Receiver<toven_model::UnitOutput>,
    ) -> AppResult<()> {
        let unit = self.unit(unit_id)?;
        record_success(unit, self.cache)?;
        self.stats.ran_units += 1;
        self.gate.satisfy(unit_id);
        self.finish_unit_event(unit_id, UnitStatus::Succeeded)?;
        self.drain_dependents(unit_id, live_output).await
    }

    async fn failed(
        &mut self,
        unit_id: &str,
        status: UnitStatus,
        exit_code: Option<i32>,
        live_output: &mut Receiver<toven_model::UnitOutput>,
    ) -> AppResult<()> {
        match status {
            UnitStatus::FailedReadiness => self.stats.failed_readiness_units += 1,
            UnitStatus::Failed => self.stats.failed_units += 1,
            UnitStatus::TimedOut => self.stats.timed_out_units += 1,
            _ => {}
        }
        self.emit_finish(unit_id, status, exit_code)?;
        self.drain_dependents(unit_id, live_output).await?;
        for blocked in self.gate.fail_and_block_dependents(unit_id) {
            self.stats.blocked_units += 1;
            self.finish_unit_event(&blocked, UnitStatus::Blocked)?;
            self.drain_dependents(&blocked, live_output).await?;
        }
        Ok(())
    }

    /// Tear down any held persistent units whose dependents just drained, while
    /// continuing to drain live output so a process parked on a full bounded
    /// bridge can make progress and join.
    async fn drain_dependents(
        &mut self,
        unit_id: &str,
        live_output: &mut Receiver<toven_model::UnitOutput>,
    ) -> AppResult<()> {
        for held_id in self.held.dependent_finished(unit_id) {
            if let Some(process) = self.teardown_held_unit(&held_id, live_output).await? {
                // Held units are persistent (live mode): no buffered block to flush, and
                // finishing would clear their mode and risk dropping late chunks. Leave the
                // unit live so any final output drains through `drain_live_output`; only emit
                // the terminal event.
                self.finish_held(&process)?;
            }
        }
        Ok(())
    }

    /// Shut down one held unit, draining live output concurrently with the
    /// blocking process shutdown. The shutdown runs on a blocking thread (via
    /// [`SharedHeldProcess::shutdown_offloaded`]); this loop keeps pulling from
    /// the bounded live-output bridge so a reader thread parked in
    /// `blocking_send` can drain and the process can join instead of
    /// deadlocking. Returns the unit's process when it was held.
    async fn teardown_held_unit(
        &mut self,
        held_id: &str,
        live_output: &mut Receiver<toven_model::UnitOutput>,
    ) -> AppResult<Option<SharedHeldProcess>> {
        let Some(process) = self.held.take_for_teardown(held_id) else {
            return Ok(None);
        };
        drain_while(
            process.clone().shutdown_offloaded(),
            &mut *self.output,
            live_output,
        )
        .await?;
        Ok(Some(process))
    }

    /// Open a sink region for an executed unit when the sink renders one region
    /// per unit, recording it so the matching `end_unit` is emitted exactly
    /// once.
    fn begin_region(&mut self, unit_id: &str) -> AppResult<()> {
        if self.concurrent_live && !self.regioned.contains(unit_id) {
            self.output.begin_unit(unit_id, unit_id)?;
            self.regioned.insert(unit_id.to_string());
        }
        Ok(())
    }

    /// Emit a unit's terminal event, first collapsing its sink region (if it
    /// opened one) so `begin_unit`/`end_unit` stay perfectly paired across
    /// every terminal path (success, failure, timeout, blocked, cancelled, torn
    /// down).
    fn finish_unit_event(&mut self, unit_id: &str, status: UnitStatus) -> AppResult<()> {
        self.emit_finish(unit_id, status, None)
    }

    fn emit_finish(
        &mut self,
        unit_id: &str,
        status: UnitStatus,
        exit_code: Option<i32>,
    ) -> AppResult<()> {
        if self.regioned.remove(unit_id) {
            self.output.end_unit(unit_id, status)?;
        }
        let log = self
            .output
            .take_log(unit_id)?
            .map(|path| path.to_string_lossy().into_owned());
        self.reporter.emit(&Event::UnitFinished {
            unit_id: unit_id.to_string(),
            status,
            exit_code,
            log,
        })
    }

    fn route_output(
        &mut self,
        unit_id: &str,
        chunks: Vec<toven_model::UnitOutput>,
        outcome: UnitOutcome,
    ) -> AppResult<()> {
        self.route_output_chunks(chunks)?;
        self.output.finish(unit_id, outcome)
    }

    fn route_output_chunks(&mut self, chunks: Vec<toven_model::UnitOutput>) -> AppResult<()> {
        for chunk in chunks {
            self.output.push(chunk)?;
        }
        Ok(())
    }

    fn drain_live_output(
        &mut self,
        live_output: &mut Receiver<toven_model::UnitOutput>,
    ) -> AppResult<()> {
        loop {
            match live_output.try_recv() {
                Ok(chunk) => self.output.push(chunk)?,
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => return Ok(()),
            }
        }
    }

    fn unit(&self, unit_id: &str) -> AppResult<&toven_model::ExecutionUnit> {
        self.units.get(unit_id).ok_or_else(|| {
            AppError::new(
                ErrorCode::Internal,
                format!("plan wave references unknown unit '{unit_id}'"),
            )
        })
    }
}

/// Drive `work` to completion while pushing live output into `output`, then
/// drain what is left.
///
/// Every output producer waits for bridge capacity, so any cleanup that waits on
/// producers must keep draining or it deadlocks. When the sink fails, the
/// remaining chunks are still consumed (and discarded) so producers never stall;
/// the work's own error wins, then the first sink error.
async fn drain_while<S: RawOutputSink, T>(
    work: impl std::future::Future<Output = AppResult<T>>,
    output: &mut UnitOutputChannel<S>,
    live_output: &mut Receiver<toven_model::UnitOutput>,
) -> AppResult<T> {
    tokio::pin!(work);
    let mut output_error: Option<AppError> = None;
    let mut push = |chunk, output: &mut UnitOutputChannel<S>| {
        if output_error.is_none()
            && let Err(error) = output.push(chunk)
        {
            output_error = Some(error);
        }
    };
    let result = loop {
        tokio::select! {
            result = &mut work => break result,
            Some(chunk) = live_output.recv() => push(chunk, output),
        }
    };
    while let Ok(chunk) = live_output.try_recv() {
        push(chunk, output);
    }
    let value = result?;
    output_error.map_or(Ok(value), Err)
}

//! APPLY pipeline tests over scriptable command/cache/output doubles.

use std::sync::Arc;
use std::time::Duration;

use toven_engine::apply::{ApplyOptions, apply};
use toven_engine::output::UnitOutputChannel;
use toven_model::{
    CacheVerdict, EcosystemId, EcosystemScope, Event, ExecutionReadiness, ExecutionUnit, ModuleKey,
    ModuleRef, OutputStream, Plan, UnitOutput, UnitStatus,
};
use toven_ports::CommandRunner;
use toven_testkit::{
    FakeCommandRunner, RecordingCacheWriter, RecordingRawOutputSink, RecordingReporter,
    TestWorkspace,
};

fn mref(name: &str) -> ModuleRef {
    ModuleRef::new(EcosystemId::new("rust").expect("ecosystem"), name).expect("module ref")
}

fn unit(id: &str) -> ExecutionUnit {
    ExecutionUnit {
        id: id.to_string(),
        module: ModuleKey::bare(mref(id)),
        members: vec![ModuleKey::bare(mref(id))],
        task: "test".to_string(),
        origin: toven_model::TaskOrigin::AdapterDefault,
        workspace: None,
        argv: vec!["fake".to_string(), id.to_string()],
        persistent: false,
        readiness: ExecutionReadiness::Started,
        readiness_timeout: Duration::from_secs(30),
        fail_if_output: false,
        cache: CacheVerdict::Miss,
        cache_key: Some(format!("key-{id}")),
        outputs: Vec::new(),
        depends_on: Vec::new(),
        resource_group: None,
    }
}

fn run(
    plan: &Plan,
    runner: &Arc<FakeCommandRunner>,
    cache: &RecordingCacheWriter,
    reporter: &mut RecordingReporter,
) -> toven_model::RunStats {
    let runner_port: Arc<dyn CommandRunner> = runner.clone();
    let sink = RecordingRawOutputSink::new();
    let mut output = UnitOutputChannel::new(sink);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .enable_io()
        .build()
        .expect("runtime");
    runtime
        .block_on(apply(
            plan,
            runner_port,
            cache,
            reporter,
            &mut output,
            ApplyOptions {
                max_parallel: 2,
                fail_fast: false,
                ..ApplyOptions::default()
            },
            tokio_util::sync::CancellationToken::new(),
        ))
        .expect("apply succeeds")
}

fn run_with_sink(
    plan: &Plan,
    runner: Arc<FakeCommandRunner>,
    cache: &RecordingCacheWriter,
    reporter: &mut RecordingReporter,
    sink: RecordingRawOutputSink,
) -> toven_model::RunStats {
    let runner_port: Arc<dyn CommandRunner> = runner;
    let mut output = UnitOutputChannel::new(sink);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .enable_io()
        .build()
        .expect("runtime");
    runtime
        .block_on(apply(
            plan,
            runner_port,
            cache,
            reporter,
            &mut output,
            ApplyOptions {
                max_parallel: 2,
                fail_fast: false,
                ..ApplyOptions::default()
            },
            tokio_util::sync::CancellationToken::new(),
        ))
        .expect("apply succeeds")
}

fn chunk(unit_id: &str, stream: OutputStream, bytes: &[u8]) -> UnitOutput {
    UnitOutput {
        unit_id: unit_id.to_string(),
        stream,
        bytes: bytes.to_vec(),
    }
}

#[test]
fn default_apply_environment_inherits_the_parent() {
    let options = ApplyOptions::default();

    assert_eq!(
        options.environment.policy,
        toven_ports::InvocationEnvPolicy::InheritParent,
        "task commands must inherit the parent env so toolchains see HOME/CARGO_HOME/etc.",
    );
    assert!(
        options.environment.vars.is_empty(),
        "the default adds no explicit overrides on top of the inherited environment",
    );
}

#[test]
fn cache_hits_skip_execution_and_successes_record_cache() {
    let mut hit = unit("hit");
    hit.cache = CacheVerdict::Hit;
    hit.cache_key = None;
    let miss = unit("miss");
    let plan = Plan::new(vec![hit, miss], vec![vec!["hit".into(), "miss".into()]]);
    let runner = Arc::new(FakeCommandRunner::new());
    let cache = RecordingCacheWriter::new();
    let mut reporter = RecordingReporter::new();

    let stats = run(&plan, &runner, &cache, &mut reporter);

    assert_eq!(runner.started(), vec!["miss".to_string()]);
    assert_eq!(cache.recorded(), vec!["key-miss".to_string()]);
    assert_eq!(stats.cached_units, 1);
    assert_eq!(stats.ran_units, 1);
}

#[test]
fn resource_groups_serialize_within_group_but_run_across_groups() {
    let mut a = unit("a");
    a.resource_group = Some("shared".to_string());
    let mut b = unit("b");
    b.resource_group = Some("shared".to_string());
    let c = unit("c");
    let plan = Plan::new(
        vec![a, b, c],
        vec![vec!["a".into(), "b".into(), "c".into()]],
    );
    let runner = Arc::new(FakeCommandRunner::new());
    let cache = RecordingCacheWriter::new();
    let mut reporter = RecordingReporter::new();

    run(&plan, &runner, &cache, &mut reporter);

    assert!(
        runner.peak_concurrency() >= 2,
        "different groups should overlap"
    );
    for (unit, coactive) in runner.coactive() {
        if unit == "a" {
            assert!(!coactive.contains(&"b".to_string()));
        }
        if unit == "b" {
            assert!(!coactive.contains(&"a".to_string()));
        }
    }
}

#[test]
fn max_parallel_caps_peak_concurrency() {
    // A single wave of independent units must never run more than `max_parallel` at
    // once: the pool's bounded permits are the concurrency contract the shine
    // points rest on. Four ready units at a cap of two overlap up to — but never
    // beyond — the cap.
    let plan = Plan::new(
        vec![unit("a"), unit("b"), unit("c"), unit("d")],
        vec![vec!["a".into(), "b".into(), "c".into(), "d".into()]],
    );
    let runner = Arc::new(FakeCommandRunner::new());
    let sink = RecordingRawOutputSink::new();

    run_with_parallelism(&plan, runner.clone(), sink, 2);

    assert!(
        runner.peak_concurrency() <= 2,
        "peak concurrency {} exceeded max_parallel 2",
        runner.peak_concurrency(),
    );
    assert!(
        runner.peak_concurrency() >= 2,
        "independent units in one wave should overlap up to the cap, got {}",
        runner.peak_concurrency(),
    );
}

#[test]
fn keep_going_blocks_reverse_dependents_but_runs_independents() {
    let a = unit("a");
    let x = unit("x");
    let mut b = unit("b");
    b.depends_on = vec!["a".to_string()];
    let plan = Plan::new(
        vec![a, x, b],
        vec![vec!["a".into(), "x".into()], vec!["b".into()]],
    );
    let runner = Arc::new(FakeCommandRunner::new().with_failure("a"));
    let cache = RecordingCacheWriter::new();
    let mut reporter = RecordingReporter::new();

    let stats = run(&plan, &runner, &cache, &mut reporter);

    assert_eq!(runner.started(), vec!["a".to_string(), "x".to_string()]);
    assert_eq!(stats.failed_units, 1);
    assert_eq!(stats.blocked_units, 1);
    assert!(reporter.events().iter().any(|event| {
        matches!(
            event,
            Event::UnitFinished {
                unit_id,
                status: UnitStatus::Blocked,
                ..
            } if unit_id == "b"
        )
    }));
}

#[test]
fn fail_fast_cancels_in_flight_and_stops_later_waves() {
    let a = unit("a");
    let b = unit("b");
    let c = unit("c");
    let plan = Plan::new(
        vec![a, b, c],
        vec![vec!["a".into(), "b".into()], vec!["c".into()]],
    );
    let runner = Arc::new(
        FakeCommandRunner::new()
            .with_failure("a")
            .with_blocking("b"),
    );
    let runner_port: Arc<dyn CommandRunner> = runner.clone();
    let cache = RecordingCacheWriter::new();
    let mut reporter = RecordingReporter::new();
    let sink = RecordingRawOutputSink::new();
    let mut output = UnitOutputChannel::new(sink);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("runtime");

    let stats = runtime
        .block_on(apply(
            &plan,
            runner_port,
            &cache,
            &mut reporter,
            &mut output,
            ApplyOptions {
                max_parallel: 2,
                fail_fast: true,
                ..ApplyOptions::default()
            },
            tokio_util::sync::CancellationToken::new(),
        ))
        .expect("apply succeeds");

    assert!(stats.has_failures());
    assert_eq!(runner.cancelled(), vec!["b".to_string()]);
    assert!(!runner.started().contains(&"c".to_string()));

    // Every planned unit reaches a terminal event: `a` failed, while the
    // in-flight-cancelled `b` and the never-scheduled later-wave `c` both get a
    // terminal `Cancelled` event so the stream accounts for all planned units.
    assert_eq!(stats.cancelled_units, 2);
    let cancelled: Vec<&String> = reporter
        .events()
        .iter()
        .filter_map(|event| match event {
            Event::UnitFinished {
                unit_id,
                status: UnitStatus::Cancelled,
                ..
            } => Some(unit_id),
            _ => None,
        })
        .collect();
    assert_eq!(cancelled, vec!["b", "c"]);
}

#[test]
fn external_cancel_tears_down_in_flight_and_stops_later_waves() {
    // `a` blocks in its first wave; `b` sits in a later wave. Once `a` is in-flight
    // an external cancel (the Ctrl+C wiring) fires, which must run the same
    // cooperative teardown a `--fail-fast` failure does even though `fail_fast` is
    // false here: SIGTERM the in-flight worker, stop scheduling later waves, drain
    // held processes / shut the pool down (no orphan), and still return aggregated
    // `RunStats` with terminal `Cancelled` events.
    let a = unit("a");
    let b = unit("b");
    let plan = Plan::new(vec![a, b], vec![vec!["a".into()], vec!["b".into()]]);
    let runner = Arc::new(FakeCommandRunner::new().with_blocking("a"));
    let runner_port: Arc<dyn CommandRunner> = runner.clone();
    let cache = RecordingCacheWriter::new();
    let mut reporter = RecordingReporter::new();
    let sink = RecordingRawOutputSink::new();
    let mut output = UnitOutputChannel::new(sink);
    let cancel = tokio_util::sync::CancellationToken::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("runtime");

    let stats = runtime.block_on(async {
        // Fire the external cancel only once `a` is actually in-flight, so the run
        // exercises the live-worker teardown branch rather than the pre-scheduling
        // short-circuit.
        let watcher_token = cancel.clone();
        let watcher_runner = runner.clone();
        let watcher = tokio::spawn(async move {
            loop {
                if watcher_runner.started().contains(&"a".to_string()) {
                    watcher_token.cancel();
                    return;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        });
        let stats = apply(
            &plan,
            runner_port,
            &cache,
            &mut reporter,
            &mut output,
            ApplyOptions {
                max_parallel: 2,
                fail_fast: false,
                ..ApplyOptions::default()
            },
            cancel,
        )
        .await
        .expect("apply succeeds");
        watcher.await.expect("watcher joins");
        stats
    });

    // `a` observed cancellation while in-flight; the later-wave `b` never started.
    assert_eq!(runner.cancelled(), vec!["a".to_string()]);
    assert!(!runner.started().contains(&"b".to_string()));

    // Both the in-flight-cancelled `a` and the never-scheduled `b` reach a terminal
    // `Cancelled` event so the stream accounts for every planned unit.
    assert_eq!(stats.cancelled_units, 2);
    let cancelled: Vec<&String> = reporter
        .events()
        .iter()
        .filter_map(|event| match event {
            Event::UnitFinished {
                unit_id,
                status: UnitStatus::Cancelled,
                ..
            } => Some(unit_id),
            _ => None,
        })
        .collect();
    assert_eq!(cancelled, vec!["a", "b"]);

    // Teardown completed and aggregated stats were emitted (the run returned rather
    // than hanging on an orphaned worker).
    assert!(
        reporter
            .events()
            .iter()
            .any(|event| matches!(event, Event::RunFinished { .. }))
    );
}

#[test]
fn persistent_ready_gates_dependent_and_tears_down_after_drain() {
    let mut service = unit("service");
    service.persistent = true;
    service.cache = CacheVerdict::Disabled;
    service.cache_key = None;
    let mut test = unit("test");
    test.depends_on = vec!["service".to_string()];
    let plan = Plan::new(
        vec![service, test],
        vec![vec!["service".into()], vec!["test".into()]],
    );
    let runner = Arc::new(FakeCommandRunner::new());
    let cache = RecordingCacheWriter::new();
    let mut reporter = RecordingReporter::new();

    let stats = run(&plan, &runner, &cache, &mut reporter);

    assert_eq!(
        runner.started(),
        vec!["service".to_string(), "test".to_string()]
    );
    assert_eq!(runner.shutdowns(), vec!["service".to_string()]);
    assert_eq!(stats.ran_units, 2);
    assert!(
        reporter
            .events()
            .iter()
            .any(|event| { matches!(event, Event::UnitReady { unit_id } if unit_id == "service") })
    );
}

fn service(id: &str) -> ExecutionUnit {
    let mut service = unit(id);
    service.persistent = true;
    service.cache = CacheVerdict::Disabled;
    service.cache_key = None;
    service
}

fn finished_status(reporter: &RecordingReporter, id: &str) -> Vec<(UnitStatus, Option<i32>)> {
    reporter
        .events()
        .iter()
        .filter_map(|event| match event {
            Event::UnitFinished {
                unit_id,
                status,
                exit_code,
                ..
            } if unit_id == id => Some((*status, *exit_code)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_persistent_goal_runs_until_the_run_is_cancelled() {
    let plan = Plan::new(vec![service("service")], vec![vec!["service".into()]]);
    let runner = Arc::new(FakeCommandRunner::new());
    let runner_port: Arc<dyn CommandRunner> = runner.clone();
    let cache = RecordingCacheWriter::new();
    let mut reporter = RecordingReporter::new();
    let mut output = UnitOutputChannel::new(RecordingRawOutputSink::new());
    let cancel = tokio_util::sync::CancellationToken::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .enable_io()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        let run = apply(
            &plan,
            runner_port,
            &cache,
            &mut reporter,
            &mut output,
            ApplyOptions::default(),
            cancel.clone(),
        );
        tokio::pin!(run);
        assert!(
            tokio::time::timeout(Duration::from_millis(200), &mut run)
                .await
                .is_err(),
            "the run ended while its persistent goal was still running"
        );
        cancel.cancel();
        run.await.expect("apply succeeds")
    });

    assert_eq!(runner.shutdowns(), vec!["service".to_string()]);
    assert_eq!(
        finished_status(&reporter, "service"),
        vec![(UnitStatus::TornDown, None)]
    );
}

#[test]
fn a_persistent_goal_that_crashes_fails_the_run() {
    let plan = Plan::new(vec![service("service")], vec![vec!["service".into()]]);
    let runner = Arc::new(FakeCommandRunner::new().with_persistent_exit("service", Some(3)));
    let cache = RecordingCacheWriter::new();
    let mut reporter = RecordingReporter::new();

    let stats = run(&plan, &runner, &cache, &mut reporter);

    assert_eq!(stats.failed_units, 1);
    assert_eq!(
        finished_status(&reporter, "service"),
        vec![(UnitStatus::Failed, Some(3))]
    );
}

#[test]
fn a_service_that_crashed_before_teardown_is_reported_failed() {
    let mut test = unit("test");
    test.depends_on = vec!["service".to_string()];
    let plan = Plan::new(
        vec![service("service"), test],
        vec![vec!["service".into()], vec!["test".into()]],
    );
    let runner = Arc::new(FakeCommandRunner::new().with_persistent_exit("service", None));
    let cache = RecordingCacheWriter::new();
    let mut reporter = RecordingReporter::new();

    let stats = run(&plan, &runner, &cache, &mut reporter);

    assert_eq!(stats.failed_units, 1);
    assert_eq!(
        finished_status(&reporter, "service"),
        vec![(UnitStatus::Failed, None)]
    );
}

#[test]
fn persistent_readiness_failure_blocks_dependents() {
    let mut service = unit("service");
    service.persistent = true;
    service.cache = CacheVerdict::Disabled;
    service.cache_key = None;
    let mut test = unit("test");
    test.depends_on = vec!["service".to_string()];
    let plan = Plan::new(
        vec![service, test],
        vec![vec!["service".into()], vec!["test".into()]],
    );
    let runner = Arc::new(FakeCommandRunner::new().with_persistent_failure("service"));
    let cache = RecordingCacheWriter::new();
    let mut reporter = RecordingReporter::new();

    let stats = run(&plan, &runner, &cache, &mut reporter);

    assert_eq!(runner.started(), vec!["service".to_string()]);
    assert_eq!(stats.failed_readiness_units, 1);
    assert_eq!(stats.blocked_units, 1);
}

/// Run `plan` with unit logs, returning the contents of the `log` the
/// `unit-finished` event carried for `unit_id`.
fn finished_log(plan: &Plan, runner: Arc<FakeCommandRunner>, unit_id: &str) -> Option<String> {
    let root = TestWorkspace::new("unit-logs");
    let logs = toven_engine::output::UnitLogs::create(root.path(), "run-1", 3).expect("logs");
    let mut output = UnitOutputChannel::new(RecordingRawOutputSink::new()).with_logs(logs);
    let runner_port: Arc<dyn CommandRunner> = runner;
    let cache = RecordingCacheWriter::new();
    let mut reporter = RecordingReporter::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .enable_io()
        .build()
        .expect("runtime");
    runtime
        .block_on(apply(
            plan,
            runner_port,
            &cache,
            &mut reporter,
            &mut output,
            ApplyOptions::default(),
            tokio_util::sync::CancellationToken::new(),
        ))
        .expect("apply succeeds");
    let log = reporter.events().iter().find_map(|event| match event {
        Event::UnitFinished {
            unit_id: id, log, ..
        } if id == unit_id => log.clone(),
        _ => None,
    })?;
    Some(std::fs::read_to_string(log).expect("log file"))
}

fn service_output() -> Vec<UnitOutput> {
    vec![UnitOutput {
        unit_id: "service".to_string(),
        stream: OutputStream::Stderr,
        bytes: b"listening\n".to_vec(),
    }]
}

#[test]
fn a_persistent_unit_that_fails_readiness_reports_its_log() {
    let mut service = unit("service");
    service.persistent = true;
    service.cache = CacheVerdict::Disabled;
    service.cache_key = None;
    let plan = Plan::new(vec![service], vec![vec!["service".into()]]);
    let runner = FakeCommandRunner::new()
        .with_persistent_failure("service")
        .with_output("service", service_output());

    let log = finished_log(&plan, Arc::new(runner), "service").expect("log path");
    assert!(log.contains("listening"), "{log}");
}

#[test]
fn a_torn_down_persistent_unit_reports_its_log() {
    let mut service = unit("service");
    service.persistent = true;
    service.cache = CacheVerdict::Disabled;
    service.cache_key = None;
    let mut test = unit("test");
    test.depends_on = vec!["service".to_string()];
    let plan = Plan::new(
        vec![service, test],
        vec![vec!["service".into()], vec!["test".into()]],
    );
    let runner = FakeCommandRunner::new().with_output("service", service_output());

    let log = finished_log(&plan, Arc::new(runner), "service").expect("log path");
    assert!(log.contains("listening"), "{log}");
}

#[test]
fn failed_dependent_drains_persistent_service_immediately() {
    let mut service = unit("service");
    service.persistent = true;
    service.cache = CacheVerdict::Disabled;
    service.cache_key = None;
    let mut test = unit("test");
    test.depends_on = vec!["service".to_string()];
    let plan = Plan::new(
        vec![service, test],
        vec![vec!["service".into()], vec!["test".into()]],
    );
    let runner = Arc::new(FakeCommandRunner::new().with_failure("test"));
    let cache = RecordingCacheWriter::new();
    let mut reporter = RecordingReporter::new();

    run(&plan, &runner, &cache, &mut reporter);

    let events = reporter.events();
    let test_failed = events
        .iter()
        .position(|event| {
            matches!(event, Event::UnitFinished { unit_id, status: UnitStatus::Failed, .. } if unit_id == "test")
        })
        .expect("test failed event");
    let service_torn_down = events
        .iter()
        .position(|event| {
            matches!(event, Event::UnitFinished { unit_id, status: UnitStatus::TornDown, .. } if unit_id == "service")
        })
        .expect("service torn down event");
    assert!(service_torn_down > test_failed);
    assert_eq!(runner.shutdowns(), vec!["service".to_string()]);
}

#[test]
fn raw_output_routes_normal_as_block_and_persistent_as_live() {
    let normal = unit("normal");
    let mut service = unit("service");
    service.persistent = true;
    service.cache = CacheVerdict::Disabled;
    service.cache_key = None;
    let mut failed = unit("failed");
    failed.cache_key = Some("failed-key".to_string());
    let mut readiness = unit("readiness");
    readiness.persistent = true;
    readiness.cache = CacheVerdict::Disabled;
    readiness.cache_key = None;
    let plan = Plan::new(
        vec![normal, service, failed, readiness],
        vec![vec![
            "normal".into(),
            "service".into(),
            "failed".into(),
            "readiness".into(),
        ]],
    );
    let runner = Arc::new(
        FakeCommandRunner::new()
            .with_failure("failed")
            .with_persistent_failure("readiness")
            .with_output(
                "normal",
                vec![chunk("normal", OutputStream::Stdout, b"normal\n")],
            )
            .with_output(
                "service",
                vec![chunk("service", OutputStream::Stdout, b"service-live\n")],
            )
            .with_output(
                "failed",
                vec![chunk("failed", OutputStream::Stderr, b"failed\n")],
            )
            .with_output(
                "readiness",
                vec![chunk("readiness", OutputStream::Stderr, b"not-ready\n")],
            ),
    );
    let cache = RecordingCacheWriter::new();
    let mut reporter = RecordingReporter::new();
    let sink = RecordingRawOutputSink::new();

    run_with_sink(&plan, runner, &cache, &mut reporter, sink.clone());

    let blocks = sink.blocks();
    assert!(blocks.contains(&(
        "normal".to_string(),
        vec![chunk("normal", OutputStream::Stdout, b"normal\n")]
    )));
    assert!(blocks.contains(&(
        "failed".to_string(),
        vec![chunk("failed", OutputStream::Stderr, b"failed\n")]
    )));
    let live = sink.live_chunks();
    assert!(live.contains(&chunk("service", OutputStream::Stdout, b"service-live\n")));
    assert!(live.contains(&chunk("readiness", OutputStream::Stderr, b"not-ready\n")));
}

#[test]
fn concurrent_live_sink_streams_parallel_normal_units_live_with_lifecycle() {
    // A sink that de-interleaves concurrent output by unit (one region each) lets
    // normal units stream live even under real parallelism, and wraps each executed
    // unit in a paired begin_unit/end_unit lifecycle.
    let plan = Plan::new(
        vec![unit("first"), unit("second")],
        vec![vec!["first".into(), "second".into()]],
    );
    let runner = Arc::new(
        FakeCommandRunner::new()
            .with_output(
                "first",
                vec![chunk("first", OutputStream::Stdout, b"one\n")],
            )
            .with_output(
                "second",
                vec![chunk("second", OutputStream::Stdout, b"two\n")],
            ),
    );
    let sink = RecordingRawOutputSink::new();
    sink.set_concurrent_live(true);

    run_with_parallelism(&plan, runner, sink.clone(), 4);

    let live = sink.live_chunks();
    assert!(live.contains(&chunk("first", OutputStream::Stdout, b"one\n")));
    assert!(live.contains(&chunk("second", OutputStream::Stdout, b"two\n")));
    assert!(
        sink.blocks().is_empty(),
        "concurrent-live normal units stream live, emitting no blocks, got {:?}",
        sink.blocks(),
    );

    let begins = sink.begins();
    let ends = sink.ends();
    let begun: std::collections::HashSet<_> = begins.iter().map(|(id, _)| id.clone()).collect();
    assert_eq!(
        begun,
        ["first".to_string(), "second".to_string()]
            .into_iter()
            .collect(),
        "each executed unit opens a region, got {begins:?}",
    );
    for (id, label) in &begins {
        assert_eq!(id, label, "region label defaults to the unit id");
    }
    let mut ends_sorted = ends;
    ends_sorted.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        ends_sorted,
        vec![
            ("first".to_string(), UnitStatus::Succeeded),
            ("second".to_string(), UnitStatus::Succeeded),
        ],
        "every begin_unit is matched by exactly one end_unit with its final status",
    );
}

/// Drive `apply` over `plan` with an explicit `max_parallel`, recording raw
/// output into `sink`.
fn run_with_parallelism(
    plan: &Plan,
    runner: Arc<FakeCommandRunner>,
    sink: RecordingRawOutputSink,
    max_parallel: usize,
) {
    let runner_port: Arc<dyn CommandRunner> = runner;
    let cache = RecordingCacheWriter::new();
    let mut reporter = RecordingReporter::new();
    let mut output = UnitOutputChannel::new(sink);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .enable_io()
        .build()
        .expect("runtime");
    runtime
        .block_on(apply(
            plan,
            runner_port,
            &cache,
            &mut reporter,
            &mut output,
            ApplyOptions {
                max_parallel,
                fail_fast: false,
                ..ApplyOptions::default()
            },
            tokio_util::sync::CancellationToken::new(),
        ))
        .expect("apply succeeds");
}

#[test]
fn single_unit_plan_streams_normal_output_live() {
    // A single-unit plan can never interleave, so a normal unit streams live (each
    // chunk surfaced as it arrives) rather than buffering a block.
    let plan = Plan::new(vec![unit("only")], vec![vec!["only".into()]]);
    let runner = Arc::new(FakeCommandRunner::new().with_output(
        "only",
        vec![chunk("only", OutputStream::Stdout, b"building...\n")],
    ));
    let sink = RecordingRawOutputSink::new();

    run_with_parallelism(&plan, runner, sink.clone(), 4);

    assert_eq!(
        sink.live_chunks(),
        vec![chunk("only", OutputStream::Stdout, b"building...\n")],
        "the lone normal unit must stream live",
    );
    assert!(
        sink.blocks().is_empty(),
        "a live-streamed unit emits no buffered block, got {:?}",
        sink.blocks(),
    );
}

#[test]
fn serial_execution_streams_normal_output_live() {
    // With `max_parallel == 1` units run strictly one at a time, so even a
    // multi-unit plan streams each normal unit's output live.
    let plan = Plan::new(
        vec![unit("first"), unit("second")],
        vec![vec!["first".into(), "second".into()]],
    );
    let runner = Arc::new(
        FakeCommandRunner::new()
            .with_output(
                "first",
                vec![chunk("first", OutputStream::Stdout, b"one\n")],
            )
            .with_output(
                "second",
                vec![chunk("second", OutputStream::Stdout, b"two\n")],
            ),
    );
    let sink = RecordingRawOutputSink::new();

    run_with_parallelism(&plan, runner, sink.clone(), 1);

    let live = sink.live_chunks();
    assert!(live.contains(&chunk("first", OutputStream::Stdout, b"one\n")));
    assert!(live.contains(&chunk("second", OutputStream::Stdout, b"two\n")));
    assert!(
        sink.blocks().is_empty(),
        "serial normal units stream live, emitting no buffered blocks, got {:?}",
        sink.blocks(),
    );
}

#[test]
fn serial_run_with_a_persistent_unit_keeps_normal_output_buffered() {
    // A held persistent unit keeps emitting live output across the later waves that
    // run normal units, even at max_parallel == 1. Streaming the normal unit live
    // would interleave with the persistent stream, so normal output must stay
    // buffered into a deterministic per-unit block.
    let normal = unit("normal");
    let mut service = unit("service");
    service.persistent = true;
    service.cache = CacheVerdict::Disabled;
    service.cache_key = None;
    let plan = Plan::new(
        vec![normal, service],
        vec![vec!["normal".into(), "service".into()]],
    );
    let runner = Arc::new(
        FakeCommandRunner::new()
            .with_persistent_exit("service", Some(0))
            .with_output(
                "normal",
                vec![chunk("normal", OutputStream::Stdout, b"normal\n")],
            )
            .with_output(
                "service",
                vec![chunk("service", OutputStream::Stdout, b"service-live\n")],
            ),
    );
    let sink = RecordingRawOutputSink::new();

    run_with_parallelism(&plan, runner, sink.clone(), 1);

    assert!(
        sink.blocks().contains(&(
            "normal".to_string(),
            vec![chunk("normal", OutputStream::Stdout, b"normal\n")]
        )),
        "normal output must be a buffered block when a persistent unit is present; blocks {:?}, live {:?}",
        sink.blocks(),
        sink.live_chunks(),
    );
    assert!(
        sink.live_chunks()
            .contains(&chunk("service", OutputStream::Stdout, b"service-live\n")),
        "the persistent unit still streams live",
    );
}

#[test]
fn quiet_runs_stream_normal_units_from_the_runner_and_print_only_failure_tails() {
    assert_quiet_output(false);
    assert_quiet_output(true);
}

fn assert_quiet_output(concurrent_live: bool) {
    // Quiet output keeps only a bounded tail per unit, so the runner must stream
    // (never capture the whole output in memory, which a chatty unit such as
    // coverage would overflow) even when units run in parallel.
    let plan = Plan::new(
        vec![unit("pass"), unit("fail")],
        vec![vec!["pass".into(), "fail".into()]],
    );
    let runner = Arc::new(
        FakeCommandRunner::new()
            .with_output("pass", vec![chunk("pass", OutputStream::Stdout, b"ok\n")])
            .with_output("fail", vec![chunk("fail", OutputStream::Stderr, b"boom\n")])
            .with_failure("fail"),
    );
    let sink = RecordingRawOutputSink::new();
    sink.set_concurrent_live(concurrent_live);
    let mut output = UnitOutputChannel::new(sink.clone())
        .with_passing_output(toven_engine::output::PassingOutput::Hide, 5);
    let runner_port: Arc<dyn CommandRunner> = runner.clone();
    let cache = RecordingCacheWriter::new();
    let mut reporter = RecordingReporter::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .enable_io()
        .build()
        .expect("runtime");
    runtime
        .block_on(apply(
            &plan,
            runner_port,
            &cache,
            &mut reporter,
            &mut output,
            ApplyOptions {
                max_parallel: 2,
                fail_fast: false,
                ..ApplyOptions::default()
            },
            tokio_util::sync::CancellationToken::new(),
        ))
        .expect("apply succeeds");

    let mut streamed = runner.streamed();
    streamed.sort();
    assert_eq!(streamed, vec!["fail".to_string(), "pass".to_string()]);
    assert!(
        sink.live_chunks().is_empty(),
        "quiet output prints nothing live"
    );
    assert_eq!(
        sink.blocks(),
        vec![(
            "fail".to_string(),
            vec![chunk("fail", OutputStream::Stderr, b"boom\n")]
        )],
    );
}

#[test]
fn cache_writes_only_successful_cacheable_units() {
    let success = unit("success");
    let mut forced = unit("forced");
    forced.cache = CacheVerdict::Forced;
    forced.cache_key = Some("key-forced".to_string());
    let mut disabled = unit("disabled");
    disabled.cache = CacheVerdict::Disabled;
    disabled.cache_key = Some("key-disabled".to_string());
    let mut hit = unit("hit");
    hit.cache = CacheVerdict::Hit;
    hit.cache_key = Some("key-hit".to_string());
    let mut failed = unit("failed");
    failed.cache_key = Some("key-failed".to_string());
    let mut readiness = unit("readiness");
    readiness.persistent = true;
    readiness.cache = CacheVerdict::Disabled;
    readiness.cache_key = Some("key-readiness".to_string());
    let mut blocked = unit("blocked");
    blocked.depends_on = vec!["failed".to_string()];
    blocked.cache_key = Some("key-blocked".to_string());
    let plan = Plan::new(
        vec![success, forced, disabled, hit, failed, readiness, blocked],
        vec![
            vec![
                "success".into(),
                "forced".into(),
                "disabled".into(),
                "hit".into(),
                "failed".into(),
                "readiness".into(),
            ],
            vec!["blocked".into()],
        ],
    );
    let runner = Arc::new(
        FakeCommandRunner::new()
            .with_failure("failed")
            .with_persistent_failure("readiness"),
    );
    let cache = RecordingCacheWriter::new();
    let mut reporter = RecordingReporter::new();

    run(&plan, &runner, &cache, &mut reporter);

    let mut recorded = cache.recorded();
    recorded.sort();
    assert_eq!(
        recorded,
        vec!["key-forced".to_string(), "key-success".to_string()]
    );
}

#[test]
fn transitive_fail_closed_blocks_chain_but_runs_independent_unit() {
    let a = unit("a");
    let independent = unit("independent");
    let mut b = unit("b");
    b.depends_on = vec!["a".to_string()];
    let mut c = unit("c");
    c.depends_on = vec!["b".to_string()];
    let plan = Plan::new(
        vec![a, independent, b, c],
        vec![
            vec!["a".into(), "independent".into()],
            vec!["b".into()],
            vec!["c".into()],
        ],
    );
    let runner = Arc::new(FakeCommandRunner::new().with_failure("a"));
    let cache = RecordingCacheWriter::new();
    let mut reporter = RecordingReporter::new();

    let stats = run(&plan, &runner, &cache, &mut reporter);

    assert_eq!(stats.blocked_units, 2);
    assert!(runner.started().contains(&"independent".to_string()));
    assert!(!runner.started().contains(&"b".to_string()));
    assert!(!runner.started().contains(&"c".to_string()));
}

#[test]
fn persistent_service_waits_until_all_dependents_are_terminal() {
    let mut service = unit("service");
    service.persistent = true;
    service.cache = CacheVerdict::Disabled;
    service.cache_key = None;
    let mut a = unit("a");
    a.depends_on = vec!["service".to_string()];
    let mut b = unit("b");
    b.depends_on = vec!["service".to_string()];
    let plan = Plan::new(
        vec![service, a, b],
        vec![vec!["service".into()], vec!["a".into(), "b".into()]],
    );
    let runner = Arc::new(FakeCommandRunner::new().with_failure("a"));
    let cache = RecordingCacheWriter::new();
    let mut reporter = RecordingReporter::new();

    run(&plan, &runner, &cache, &mut reporter);

    let events = reporter.events();
    let b_finished = events
        .iter()
        .position(|event| matches!(event, Event::UnitFinished { unit_id, .. } if unit_id == "b"))
        .expect("b finished");
    let service_torn_down = events
        .iter()
        .position(|event| {
            matches!(event, Event::UnitFinished { unit_id, status: UnitStatus::TornDown, .. } if unit_id == "service")
        })
        .expect("service torn down");
    assert!(service_torn_down > b_finished);
    assert_eq!(runner.shutdowns(), vec!["service".to_string()]);
}

#[test]
fn persistent_goal_is_held_until_after_the_other_waves() {
    let mut service = unit("service");
    service.persistent = true;
    service.cache = CacheVerdict::Disabled;
    service.cache_key = None;
    let normal = unit("normal");
    let plan = Plan::new(
        vec![service, normal],
        vec![vec!["service".into()], vec!["normal".into()]],
    );
    let runner = Arc::new(FakeCommandRunner::new().with_persistent_exit("service", Some(0)));
    let cache = RecordingCacheWriter::new();
    let mut reporter = RecordingReporter::new();

    run(&plan, &runner, &cache, &mut reporter);

    let events = reporter.events();
    let normal_finished = events
        .iter()
        .position(|event| {
            matches!(event, Event::UnitFinished { unit_id, status: UnitStatus::Succeeded, .. } if unit_id == "normal")
        })
        .expect("normal finished");
    let service_torn_down = events
        .iter()
        .position(|event| {
            matches!(event, Event::UnitFinished { unit_id, status: UnitStatus::TornDown, .. } if unit_id == "service")
        })
        .expect("service torn down");
    assert!(service_torn_down > normal_finished);
}

#[test]
fn lifo_backstop_tears_down_multiple_persistent_goals_in_reverse_start_order() {
    // A failed run never waits on its goals; the backstop stops them LIFO.
    let mut first = unit("first");
    first.persistent = true;
    first.cache = CacheVerdict::Disabled;
    first.cache_key = None;
    let mut second = unit("second");
    second.persistent = true;
    second.cache = CacheVerdict::Disabled;
    second.cache_key = None;
    let plan = Plan::new(
        vec![first, second, unit("broken")],
        vec![
            vec!["first".into()],
            vec!["second".into()],
            vec!["broken".into()],
        ],
    );
    let runner = Arc::new(FakeCommandRunner::new().with_failure("broken"));
    let cache = RecordingCacheWriter::new();
    let mut reporter = RecordingReporter::new();

    run(&plan, &runner, &cache, &mut reporter);

    assert_eq!(
        runner.shutdowns(),
        vec!["second".to_string(), "first".to_string()]
    );
}

#[test]
fn fail_fast_cancels_persistent_unit_waiting_for_readiness() {
    let a = unit("a");
    let mut service = unit("service");
    service.persistent = true;
    service.cache = CacheVerdict::Disabled;
    service.cache_key = None;
    let c = unit("c");
    let plan = Plan::new(
        vec![a, service, c],
        vec![vec!["a".into(), "service".into()], vec!["c".into()]],
    );
    let runner = Arc::new(
        FakeCommandRunner::new()
            .with_failure("a")
            .with_blocking_persistent("service"),
    );
    let runner_port: Arc<dyn CommandRunner> = runner.clone();
    let cache = RecordingCacheWriter::new();
    let mut reporter = RecordingReporter::new();
    let sink = RecordingRawOutputSink::new();
    let mut output = UnitOutputChannel::new(sink);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .enable_io()
        .build()
        .expect("runtime");

    let stats = runtime
        .block_on(apply(
            &plan,
            runner_port,
            &cache,
            &mut reporter,
            &mut output,
            ApplyOptions {
                max_parallel: 2,
                fail_fast: true,
                ..ApplyOptions::default()
            },
            tokio_util::sync::CancellationToken::new(),
        ))
        .expect("apply succeeds");

    assert!(stats.has_failures());
    assert_eq!(runner.cancelled(), vec!["service".to_string()]);
    assert!(!runner.started().contains(&"c".to_string()));
}

#[test]
fn a_quiet_chatty_process_logs_every_byte_through_a_full_bridge() {
    // A real child far chattier than the bridge holds: the reader must wait for the
    // consumer instead of dropping chunks, so the unit log keeps the whole output.
    const TOTAL: usize = 3_000_000;
    let workspace = TestWorkspace::new("quiet-chatty");
    let runner: Arc<dyn CommandRunner> = Arc::new(toven_engine::apply::ProcessCommandRunner::new(
        workspace.path(),
    ));
    let mut chatty = unit("chatty");
    chatty.argv = vec![
        "sh".to_string(),
        "-c".to_string(),
        format!("head -c {TOTAL} /dev/zero"),
    ];
    let plan = Plan::new(vec![chatty], vec![vec!["chatty".into()]]);
    let logs = toven_engine::output::UnitLogs::create(workspace.path(), "run-1", 3).expect("logs");
    let mut output = UnitOutputChannel::new(RecordingRawOutputSink::new())
        .with_passing_output(toven_engine::output::PassingOutput::Hide, 5)
        .with_logs(logs);
    let cache = RecordingCacheWriter::new();
    let mut reporter = RecordingReporter::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .enable_io()
        .build()
        .expect("runtime");

    let stats = runtime
        .block_on(apply(
            &plan,
            runner,
            &cache,
            &mut reporter,
            &mut output,
            ApplyOptions {
                live_output_capacity: 1,
                ..ApplyOptions::default()
            },
            tokio_util::sync::CancellationToken::new(),
        ))
        .expect("apply succeeds");

    assert_eq!(stats.dropped_output_chunks, 0);
    let log = reporter
        .events()
        .iter()
        .find_map(|event| match event {
            Event::UnitFinished { log, .. } => log.clone(),
            _ => None,
        })
        .expect("the unit reports its log");
    assert_eq!(
        std::fs::metadata(log).expect("log file").len(),
        TOTAL as u64
    );
}

#[test]
fn process_command_runner_smoke_covers_argv_cwd_capture_nonzero_and_readiness() {
    let workspace = TestWorkspace::new("process-command-runner");
    let runner = toven_engine::apply::ProcessCommandRunner::new(workspace.path());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .enable_io()
        .build()
        .expect("runtime");
    let mut env = std::collections::BTreeMap::new();
    env.insert(
        "PATH".to_string(),
        std::env::var("PATH").expect("PATH available for smoke test"),
    );
    let environment = toven_ports::InvocationEnvironment::explicit(env);

    let ok = toven_ports::Invocation::new(
        "ok",
        vec![
            "sh".to_string(),
            "-c".to_string(),
            "pwd; printf err >&2".to_string(),
        ],
    )
    .with_environment(environment.clone());
    let ok_result = runtime
        .block_on(runner.run(&ok, tokio_util::sync::CancellationToken::new(), None))
        .expect("ok run");
    assert!(ok_result.success);
    let expected_cwd = workspace
        .path()
        .canonicalize()
        .expect("workspace canonicalizes")
        .display()
        .to_string();
    assert!(ok_result.output.iter().any(|chunk| {
        chunk.stream == OutputStream::Stdout
            && String::from_utf8_lossy(&chunk.bytes).trim_end() == expected_cwd
    }));
    assert!(ok_result.output.iter().any(|chunk| {
        chunk.stream == OutputStream::Stderr && String::from_utf8_lossy(&chunk.bytes) == "err"
    }));

    let nonzero = toven_ports::Invocation::new(
        "bad",
        vec!["sh".to_string(), "-c".to_string(), "exit 7".to_string()],
    )
    .with_environment(environment.clone());
    let bad_result = runtime
        .block_on(runner.run(&nonzero, tokio_util::sync::CancellationToken::new(), None))
        .expect("bad run maps to outcome");
    assert!(!bad_result.success);
    assert_eq!(bad_result.exit_code, Some(7));

    let persistent = toven_ports::Invocation::new(
        "srv",
        vec![
            "sh".to_string(),
            "-c".to_string(),
            "printf ready; sleep 1".to_string(),
        ],
    )
    .with_persistent(true)
    .with_readiness(ExecutionReadiness::OutputContains("ready".to_string()))
    .with_readiness_timeout(Duration::from_secs(2))
    .with_environment(environment);
    let (live_tx, mut live) = tokio::sync::mpsc::channel(64);
    let observer = toven_ports::OutputObserver::new(live_tx);
    let started = runtime
        .block_on(runner.start_persistent(
            &persistent,
            tokio_util::sync::CancellationToken::new(),
            observer,
        ))
        .expect("persistent start");
    match started {
        toven_ports::StartOutcome::Ready { process, .. } => {
            process.shutdown().expect("shutdown");
        }
        toven_ports::StartOutcome::FailedReadiness { .. } => panic!("readiness should succeed"),
    }
    let mut seen = Vec::new();
    while let Ok(chunk) = live.try_recv() {
        seen.push(chunk);
    }
    assert!(seen.iter().any(|chunk| chunk.bytes == b"ready"));
}

#[cfg(unix)]
#[test]
fn process_command_runner_pty_gives_the_child_a_real_terminal() {
    let workspace = TestWorkspace::new("process-command-runner-pty");
    let runner = toven_engine::apply::ProcessCommandRunner::new(workspace.path())
        .with_pty(toven_engine::apply::PtySize::new(40, 120));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .enable_io()
        .build()
        .expect("runtime");
    let mut env = std::collections::BTreeMap::new();
    env.insert(
        "PATH".to_string(),
        std::env::var("PATH").expect("PATH available for pty test"),
    );
    let environment = toven_ports::InvocationEnvironment::explicit(env);

    // The live observer receives the merged terminal stream as it arrives.
    let (live_tx, mut live) = tokio::sync::mpsc::channel::<UnitOutput>(64);
    let observer = toven_ports::OutputObserver::new(live_tx).with_terminal();

    let invocation = toven_ports::Invocation::new(
        "tty",
        vec![
            "sh".to_string(),
            "-c".to_string(),
            "if [ -t 1 ]; then printf tty; else printf notty; fi; stty size".to_string(),
        ],
    )
    .with_environment(environment);

    let outcome = runtime
        .block_on(runner.run(
            &invocation,
            tokio_util::sync::CancellationToken::new(),
            Some(observer),
        ))
        .expect("pty run");

    // Live-streamed: the outcome carries no buffered bytes.
    assert!(outcome.success);
    assert!(outcome.output.is_empty());

    let mut bytes = Vec::new();
    while let Ok(chunk) = live.try_recv() {
        bytes.extend_from_slice(&chunk.bytes);
    }
    let rendered = String::from_utf8(bytes).expect("utf8");
    assert!(
        rendered.contains("tty") && !rendered.contains("notty"),
        "child must see a real terminal, got: {rendered:?}"
    );
    assert!(
        rendered.contains("40 120"),
        "child must observe the advertised window size, got: {rendered:?}"
    );
}

#[test]
fn process_command_runner_readiness_command_inherits_invocation_environment() {
    let workspace = TestWorkspace::new("readiness-command-env");
    let runner = toven_engine::apply::ProcessCommandRunner::new(workspace.path());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .enable_io()
        .build()
        .expect("runtime");
    let mut env = std::collections::BTreeMap::new();
    env.insert(
        "PATH".to_string(),
        std::env::var("PATH").expect("PATH available for readiness command test"),
    );
    let environment = toven_ports::InvocationEnvironment::explicit(env);

    // The readiness probe itself spawns `sh`, which can only be resolved if the
    // probe inherits the invocation's PATH allowlist. With an empty probe
    // environment this readiness command would fail to spawn and report
    // FailedReadiness even though the persistent command runs fine.
    let persistent = toven_ports::Invocation::new(
        "srv",
        vec!["sh".to_string(), "-c".to_string(), "sleep 1".to_string()],
    )
    .with_persistent(true)
    .with_readiness(ExecutionReadiness::Command(vec![
        "sh".to_string(),
        "-c".to_string(),
        "exit 0".to_string(),
    ]))
    .with_readiness_timeout(Duration::from_secs(2))
    .with_environment(environment);

    let observer = toven_ports::OutputObserver::none();
    let started = runtime
        .block_on(runner.start_persistent(
            &persistent,
            tokio_util::sync::CancellationToken::new(),
            observer,
        ))
        .expect("persistent start");
    match started {
        toven_ports::StartOutcome::Ready { process, .. } => {
            process.shutdown().expect("shutdown");
        }
        toven_ports::StartOutcome::FailedReadiness { output } => {
            panic!("readiness command should inherit PATH and succeed, got: {output:?}")
        }
    }
}

#[test]
fn cancellation_does_not_hide_in_flight_runner_errors() {
    for fail_fast in [false, true] {
        let plan = Plan::new(
            vec![unit("first"), unit("boom")],
            vec![vec!["first".into(), "boom".into()]],
        );
        let runner = Arc::new(
            FakeCommandRunner::new()
                .with_failure("first")
                .with_blocking("boom")
                .with_error("boom"),
        );
        let cache = RecordingCacheWriter::new();
        let mut reporter = RecordingReporter::new();
        let sink = RecordingRawOutputSink::new();
        sink.set_concurrent_live(true);
        let mut output = UnitOutputChannel::new(sink.clone());
        let cancel = tokio_util::sync::CancellationToken::new();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let result = runtime.block_on(async {
            let watcher = (!fail_fast).then(|| {
                let runner = Arc::clone(&runner);
                let cancel = cancel.clone();
                tokio::spawn(async move {
                    while !runner.started().contains(&"boom".to_string()) {
                        tokio::task::yield_now().await;
                    }
                    cancel.cancel();
                })
            });
            let result = tokio::time::timeout(
                Duration::from_secs(5),
                apply(
                    &plan,
                    runner,
                    &cache,
                    &mut reporter,
                    &mut output,
                    ApplyOptions {
                        max_parallel: 2,
                        fail_fast,
                        ..ApplyOptions::default()
                    },
                    cancel,
                ),
            )
            .await
            .expect("cancelled APPLY must remain bounded");
            if let Some(watcher) = watcher {
                watcher.await.unwrap();
            }
            result
        });
        let error = result.expect_err("cancellation cannot swallow an infrastructure failure");
        assert_eq!(error.code(), rskit_errors::ErrorCode::Internal);
        assert!(error.to_string().contains("scripted runner error"));
        assert!(reporter.events().iter().any(|event| matches!(
            event,
            Event::UnitFinished { unit_id, status: UnitStatus::Failed, .. } if unit_id == "boom"
        )));
        assert!(
            sink.ends()
                .contains(&("boom".to_owned(), UnitStatus::Failed))
        );
    }
}

#[test]
fn output_delivery_policy_is_independent_of_verbosity() {
    let workspace = TestWorkspace::new("apply-output-policy");
    let mut descendant = unit("descendant");
    descendant.argv = vec![
        "sh".into(),
        "-c".into(),
        "sleep 30 2>/dev/null & printf hello; exit 0".into(),
    ];
    let mut other = unit("other");
    other.argv = vec!["sh".into(), "-c".into(), "exit 0".into()];
    let plan = Plan::new(
        vec![descendant, other],
        vec![vec!["descendant".into(), "other".into()]],
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    for quiet in [false, true] {
        let runner = Arc::new(toven_exec::ProcessCommandRunner::new(workspace.path()));
        let cache = RecordingCacheWriter::new();
        let mut reporter = RecordingReporter::new();
        let sink = RecordingRawOutputSink::new();
        let mut output = UnitOutputChannel::new(sink.clone());
        if quiet {
            output = output.with_passing_output(toven_engine::output::PassingOutput::Hide, 200);
        }
        let result = runtime.block_on(async {
            tokio::time::timeout(
                Duration::from_secs(15),
                apply(
                    &plan,
                    runner,
                    &cache,
                    &mut reporter,
                    &mut output,
                    ApplyOptions {
                        max_parallel: 2,
                        ..ApplyOptions::default()
                    },
                    tokio_util::sync::CancellationToken::new(),
                ),
            )
            .await
            .expect("observed completion must remain bounded")
        });
        result.expect("both verbosity modes end the lingering group and finish delivery");
        for id in ["descendant", "other"] {
            assert!(reporter.events().iter().any(|event| matches!(
                event,
                Event::UnitFinished { unit_id, status: UnitStatus::Succeeded, .. } if unit_id == id
            )));
        }
        if !quiet {
            let delivered: Vec<u8> = sink
                .live_chunks()
                .into_iter()
                .chain(sink.blocks().into_iter().flat_map(|(_, chunks)| chunks))
                .filter(|chunk| chunk.unit_id == "descendant")
                .flat_map(|chunk| chunk.bytes)
                .collect();
            assert_eq!(delivered, b"hello");
        }
    }
}

#[test]
fn a_runner_error_cancels_its_in_flight_siblings() {
    let plan = Plan::new(
        vec![unit("slow"), unit("boom")],
        vec![vec!["slow".into(), "boom".into()]],
    );
    let runner = Arc::new(
        FakeCommandRunner::new()
            .with_blocking("slow")
            .with_error("boom"),
    );
    let runner_port: Arc<dyn CommandRunner> = runner.clone();
    let cache = RecordingCacheWriter::new();
    let mut reporter = RecordingReporter::new();
    let mut output = UnitOutputChannel::new(RecordingRawOutputSink::new());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .enable_io()
        .build()
        .expect("runtime");

    let result = runtime.block_on(async {
        tokio::time::timeout(
            Duration::from_secs(5),
            apply(
                &plan,
                runner_port,
                &cache,
                &mut reporter,
                &mut output,
                ApplyOptions {
                    max_parallel: 2,
                    ..ApplyOptions::default()
                },
                tokio_util::sync::CancellationToken::new(),
            ),
        )
        .await
    });

    assert!(
        result.expect("apply waited on the sibling").is_err(),
        "the runner error propagates"
    );
    assert_eq!(runner.cancelled(), vec!["slow".to_string()]);
}

#[test]
fn wave_error_still_tears_down_held_persistent_processes() {
    // A persistent service reaches readiness in wave 0 and is held; wave 1 then
    // aborts with a propagated runner error. Teardown and pool shutdown must still
    // run so the held process is not leaked, while the original error is surfaced
    // to the caller.
    let mut service = unit("service");
    service.persistent = true;
    service.cache = CacheVerdict::Disabled;
    service.cache_key = None;
    let boom = unit("boom");
    let plan = Plan::new(
        vec![service, boom],
        vec![vec!["service".into()], vec!["boom".into()]],
    );
    let runner = Arc::new(FakeCommandRunner::new().with_error("boom"));
    let cache = RecordingCacheWriter::new();
    let mut reporter = RecordingReporter::new();

    let runner_port: Arc<dyn CommandRunner> = runner.clone();
    let mut output = UnitOutputChannel::new(RecordingRawOutputSink::new());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .enable_io()
        .build()
        .expect("runtime");
    let result = runtime.block_on(apply(
        &plan,
        runner_port,
        &cache,
        &mut reporter,
        &mut output,
        ApplyOptions {
            max_parallel: 2,
            fail_fast: false,
            ..ApplyOptions::default()
        },
        tokio_util::sync::CancellationToken::new(),
    ));

    assert!(result.is_err(), "wave error must propagate to the caller");
    assert!(
        reporter.events().iter().any(|event| matches!(
            event,
            Event::UnitFinished { unit_id, status: UnitStatus::Failed, .. } if unit_id == "boom"
        )),
        "the failing runner must still finish its unit lifecycle"
    );
    assert_eq!(
        runner.shutdowns(),
        vec!["service".to_string()],
        "held persistent process must be torn down despite the wave error"
    );
}

/// Run `apply` with a tiny live-output bridge and an overall timeout so a
/// teardown deadlock surfaces as a test failure (the watchdog aborts the
/// blocked runtime thread) instead of hanging the suite indefinitely.
fn run_backpressured_with_timeout(
    plan: &Plan,
    runner: Arc<FakeCommandRunner>,
    cache: &RecordingCacheWriter,
    reporter: &mut RecordingReporter,
) -> toven_model::RunStats {
    let runner_port: Arc<dyn CommandRunner> = runner;
    let mut output = UnitOutputChannel::new(RecordingRawOutputSink::new());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .enable_io()
        .build()
        .expect("runtime");
    runtime
        .block_on(async {
            tokio::time::timeout(
                Duration::from_secs(10),
                apply(
                    plan,
                    runner_port,
                    cache,
                    reporter,
                    &mut output,
                    ApplyOptions {
                        max_parallel: 2,
                        fail_fast: false,
                        // One slot: a held process flushing more than one chunk during teardown
                        // parks its reader thread until the consumer drains, reproducing the
                        // deadlock shape.
                        live_output_capacity: 1,
                        ..ApplyOptions::default()
                    },
                    tokio_util::sync::CancellationToken::new(),
                ),
            )
            .await
        })
        .expect("apply must not deadlock during teardown backpressure")
        .expect("apply succeeds")
}

#[test]
fn teardown_drains_live_output_under_backpressure_lifo_backstop() {
    // A persistent goal with no dependents is held until run end and torn down
    // through the LIFO backstop. It flushes more output than the bridge holds
    // during shutdown; teardown must keep draining concurrently or deadlock.
    let mut service = unit("service");
    service.persistent = true;
    service.cache = CacheVerdict::Disabled;
    service.cache_key = None;
    let normal = unit("normal");
    let plan = Plan::new(
        vec![service, normal],
        vec![vec!["service".into()], vec!["normal".into()]],
    );
    let runner = Arc::new(
        FakeCommandRunner::new()
            .with_teardown_output("service", 8)
            .with_failure("normal"),
    );
    let cache = RecordingCacheWriter::new();
    let mut reporter = RecordingReporter::new();

    run_backpressured_with_timeout(&plan, runner.clone(), &cache, &mut reporter);

    assert_eq!(runner.shutdowns(), vec!["service".to_string()]);
}

#[test]
fn teardown_drains_live_output_under_backpressure_dependent_drain() {
    // A persistent service whose only dependent finishes is torn down mid-run via
    // the per-unit teardown path. It flushes more output than the bridge holds
    // during shutdown; the per-unit teardown must drain concurrently.
    let mut service = unit("service");
    service.persistent = true;
    service.cache = CacheVerdict::Disabled;
    service.cache_key = None;
    let mut test = unit("test");
    test.depends_on = vec!["service".to_string()];
    let plan = Plan::new(
        vec![service, test],
        vec![vec!["service".into()], vec!["test".into()]],
    );
    let runner = Arc::new(FakeCommandRunner::new().with_teardown_output("service", 8));
    let cache = RecordingCacheWriter::new();
    let mut reporter = RecordingReporter::new();

    run_backpressured_with_timeout(&plan, runner.clone(), &cache, &mut reporter);

    assert_eq!(runner.shutdowns(), vec!["service".to_string()]);
}

#[test]
fn unit_exceeding_its_timeout_is_cancelled_and_recorded_as_timed_out() {
    // A single unit that would run for 10s is bounded by a 50ms unit timeout. It
    // must be cooperatively cancelled (observed by the runner), recorded as a
    // timeout failure, and never leak — apply still returns a normal RunStats.
    let plan = Plan::new(vec![unit("slow")], vec![vec!["slow".into()]]);
    let runner = Arc::new(FakeCommandRunner::new().with_blocking("slow"));
    let cache = RecordingCacheWriter::new();
    let mut reporter = RecordingReporter::new();

    let runner_port: Arc<dyn CommandRunner> = runner.clone();
    let mut output = UnitOutputChannel::new(RecordingRawOutputSink::new());
    // Paused time: the runtime auto-advances to the next pending timer, so the 50ms
    // bound fires deterministically against the (10s) blocking unit with no real
    // wall-clock wait — no CI flakiness.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .enable_io()
        .start_paused(true)
        .build()
        .expect("runtime");
    let stats = runtime
        .block_on(apply(
            &plan,
            runner_port,
            &cache,
            &mut reporter,
            &mut output,
            ApplyOptions {
                max_parallel: 1,
                unit_timeout: Some(Duration::from_millis(50)),
                ..ApplyOptions::default()
            },
            tokio_util::sync::CancellationToken::new(),
        ))
        .expect("apply returns a summary, not an error");

    assert_eq!(stats.timed_out_units, 1);
    assert!(stats.has_failures());
    assert_eq!(stats.failed_units, 0, "a timeout is its own failure reason");
    assert_eq!(runner.cancelled(), vec!["slow".to_string()]);
    // The timeout surfaces as a distinct terminal status, and the cancelled unit
    // records nothing to the cache.
    assert!(reporter.events().iter().any(|event| matches!(
        event,
        Event::UnitFinished {
            status: UnitStatus::TimedOut,
            ..
        }
    )));
    assert!(cache.recorded().is_empty());
}

#[test]
fn a_fast_unit_completes_normally_under_a_generous_timeout() {
    // The timeout only fires on overrun: a unit that finishes well within the bound
    // runs to success and writes its cache record as usual.
    let plan = Plan::new(vec![unit("quick")], vec![vec!["quick".into()]]);
    let runner = Arc::new(FakeCommandRunner::new());
    let cache = RecordingCacheWriter::new();
    let mut reporter = RecordingReporter::new();

    let runner_port: Arc<dyn CommandRunner> = runner;
    let mut output = UnitOutputChannel::new(RecordingRawOutputSink::new());
    // Paused time keeps this deterministic too: the runner's scripted run window is
    // the first pending timer, so the unit completes long before the 30s bound.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .enable_io()
        .start_paused(true)
        .build()
        .expect("runtime");
    let stats = runtime
        .block_on(apply(
            &plan,
            runner_port,
            &cache,
            &mut reporter,
            &mut output,
            ApplyOptions {
                max_parallel: 1,
                unit_timeout: Some(Duration::from_secs(30)),
                ..ApplyOptions::default()
            },
            tokio_util::sync::CancellationToken::new(),
        ))
        .expect("apply succeeds");

    assert_eq!(stats.timed_out_units, 0);
    assert_eq!(stats.ran_units, 1);
    assert!(!stats.has_failures());
    assert_eq!(cache.recorded(), vec!["key-quick".to_string()]);
}

#[test]
fn a_forced_verdict_unit_re_runs_and_writes_its_cache_record() {
    // `--refresh` maps to CacheMode::Force, whose per-unit verdict is `Forced`. A
    // forced unit is never skipped: it executes and still writes its record, so the
    // fresh result replaces any prior cache entry.
    let mut forced = unit("forced");
    forced.cache = CacheVerdict::Forced;
    let plan = Plan::new(vec![forced], vec![vec!["forced".into()]]);
    let runner = Arc::new(FakeCommandRunner::new());
    let cache = RecordingCacheWriter::new();
    let mut reporter = RecordingReporter::new();

    let stats = run(&plan, &runner, &cache, &mut reporter);

    assert_eq!(runner.started(), vec!["forced".to_string()]);
    assert_eq!(stats.ran_units, 1);
    assert_eq!(stats.cache_forced, 1);
    assert_eq!(cache.recorded(), vec!["key-forced".to_string()]);
}

// --- Compute-budget injection -------------------------------------------------

#[test]
fn compute_budget_never_clobbers_an_operator_set_base_var() {
    // An operator who sets the budget var explicitly on the run environment
    // must keep that value — the injected share must not overwrite it. Seeding
    // the pool environment's `vars` exercises the "base wins" precedence
    // hermetically, without depending on any ambient parent-process variable.
    let ids = ["a", "b"];
    let units: Vec<_> = ids.iter().map(|id| go_unit(id)).collect();
    let plan = Plan::new(units, vec![ids.iter().map(|s| (*s).to_string()).collect()]);
    let runner = Arc::new(FakeCommandRunner::new());

    let options = ApplyOptions {
        max_parallel: 2,
        compute_budget: toven_ports::ComputeBudget::fixed(12),
        environment: toven_ports::InvocationEnvironment::inherit_parent(
            std::collections::BTreeMap::from([("GOMAXPROCS".to_string(), "7".to_string())]),
        ),
        budget_env: std::collections::BTreeMap::from([(
            EcosystemScope::bare(EcosystemId::new("go").expect("ecosystem")),
            vec!["GOMAXPROCS".to_string()],
        )]),
        ..ApplyOptions::default()
    };
    run_with_options(&plan, runner.clone(), options);

    let shadowed: Vec<_> = runner
        .environments()
        .into_iter()
        .filter(|(_, env)| env.vars.get("GOMAXPROCS").map(String::as_str) != Some("7"))
        .collect();
    assert!(
        shadowed.is_empty(),
        "an operator-set base env var must be left untouched (not shadowed by the injected \
         share), but got {shadowed:?}",
    );
}

fn go_unit(id: &str) -> ExecutionUnit {
    let go_ref =
        ModuleRef::new(EcosystemId::new("go").expect("ecosystem"), id).expect("module ref");
    ExecutionUnit {
        module: ModuleKey::bare(go_ref.clone()),
        members: vec![ModuleKey::bare(go_ref)],
        ..unit(id)
    }
}

fn run_with_options(
    plan: &Plan,
    runner: Arc<FakeCommandRunner>,
    options: ApplyOptions,
) -> toven_model::RunStats {
    let runner_port: Arc<dyn CommandRunner> = runner;
    let cache = RecordingCacheWriter::new();
    let mut reporter = RecordingReporter::new();
    let sink = RecordingRawOutputSink::new();
    let mut output = UnitOutputChannel::new(sink);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .enable_io()
        .build()
        .expect("runtime");
    runtime
        .block_on(apply(
            plan,
            runner_port,
            &cache,
            &mut reporter,
            &mut output,
            options,
            tokio_util::sync::CancellationToken::new(),
        ))
        .expect("apply succeeds")
}

fn go_budget_options(max_parallel: usize, budget: toven_ports::ComputeBudget) -> ApplyOptions {
    ApplyOptions {
        max_parallel,
        compute_budget: budget,
        budget_env: std::collections::BTreeMap::from([(
            EcosystemScope::bare(EcosystemId::new("go").expect("ecosystem")),
            vec!["GOMAXPROCS".to_string()],
        )]),
        ..ApplyOptions::default()
    }
}

/// Collect each unit's injected `GOMAXPROCS`, if any.
fn injected_gomaxprocs(runner: &FakeCommandRunner) -> std::collections::BTreeMap<String, String> {
    runner
        .environments()
        .into_iter()
        .filter_map(|(unit_id, env)| env.vars.get("GOMAXPROCS").map(|v| (unit_id, v.clone())))
        .collect()
}

#[test]
fn compute_budget_divides_across_concurrent_units() {
    // 4 independent Go units, 12-thread budget, all 4 running at once → each
    // fanned-out `go` gets 12 / 4 = 3.
    let ids = ["a", "b", "c", "d"];
    let units: Vec<_> = ids.iter().map(|id| go_unit(id)).collect();
    let plan = Plan::new(units, vec![ids.iter().map(|s| (*s).to_string()).collect()]);
    let runner = Arc::new(FakeCommandRunner::new());

    let options = go_budget_options(4, toven_ports::ComputeBudget::fixed(12));
    let stats = run_with_options(&plan, runner.clone(), options);

    assert_eq!(stats.ran_units, 4);
    let injected = injected_gomaxprocs(&runner);
    assert_eq!(injected.len(), 4);
    for id in ids {
        assert_eq!(injected.get(id).map(String::as_str), Some("3"), "unit {id}");
    }
}

#[test]
fn compute_budget_holds_the_per_process_floor() {
    // A saturated wave (4 units, budget 4) would divide to 1; the floor keeps it
    // at 2 so no child is starved to a single thread.
    let ids = ["a", "b", "c", "d"];
    let units: Vec<_> = ids.iter().map(|id| go_unit(id)).collect();
    let plan = Plan::new(units, vec![ids.iter().map(|s| (*s).to_string()).collect()]);
    let runner = Arc::new(FakeCommandRunner::new());

    let options = go_budget_options(4, toven_ports::ComputeBudget::fixed(4));
    run_with_options(&plan, runner.clone(), options);

    let injected = injected_gomaxprocs(&runner);
    assert_eq!(injected.len(), 4);
    for id in ids {
        assert_eq!(injected.get(id).map(String::as_str), Some("2"), "unit {id}");
    }
}

#[test]
fn compute_budget_inherit_injects_nothing() {
    let ids = ["a", "b"];
    let units: Vec<_> = ids.iter().map(|id| go_unit(id)).collect();
    let plan = Plan::new(units, vec![ids.iter().map(|s| (*s).to_string()).collect()]);
    let runner = Arc::new(FakeCommandRunner::new());

    let options = go_budget_options(2, toven_ports::ComputeBudget::Inherit);
    run_with_options(&plan, runner.clone(), options);

    assert!(
        injected_gomaxprocs(&runner).is_empty(),
        "inherit opts out of injection entirely"
    );
}

#[test]
fn compute_budget_skips_ecosystems_without_a_registered_name() {
    // The plan is Rust; only Go registers GOMAXPROCS, so nothing is injected
    // even under an active budget.
    let plan = Plan::new(vec![unit("only")], vec![vec!["only".into()]]);
    let runner = Arc::new(FakeCommandRunner::new());

    let options = go_budget_options(2, toven_ports::ComputeBudget::fixed(8));
    run_with_options(&plan, runner.clone(), options);

    assert!(
        injected_gomaxprocs(&runner).is_empty(),
        "an ecosystem with no registered env name is never injected"
    );
}

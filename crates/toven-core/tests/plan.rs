//! End-to-end PLAN pipeline tests over fake adapters, VCS, prober, and cache.

mod common;

use std::collections::BTreeMap;

use common::eid;
use toven_core::config::{Document, GroupConfig, ProjectConfig, TovenConfig};
use toven_core::federation::MemberVcsReaders;
use toven_core::federation::resolve::PathDriverLocator;
use toven_core::plan::{
    CacheMode, PlanHost, PlanRequest, Selection, dependency_graph, plan, plan_focused,
};
use toven_model::{
    AbsPath, CacheVerdict, DepKind, Edge, Event, Module, ModuleRef, ModuleSelector, Phase, Plan,
    RepoPath, TaskOrigin, ToolchainTag, Workspace, WorkspaceId,
};
use toven_ports::{DiscoverResponse, FanOut, Provider, Task, TaskIntent, TaskKind, TaskOverride};
use toven_testkit::{
    FakeCacheStore, FakeConfiguredAdapter, FakeProvider, FakeSourceDigest, FakeVcsReader,
    RecordingReporter, ScriptedToolchainProber,
};

fn mref(ecosystem: &str, name: &str) -> ModuleRef {
    ModuleRef::new(eid(ecosystem), name).expect("valid module ref")
}

fn wsid(id: &str) -> WorkspaceId {
    WorkspaceId::new(id).expect("valid workspace id")
}

fn module(ecosystem: &str, name: &str, root: &str, workspace: &str) -> Module {
    let mut module = Module::new(mref(ecosystem, name), RepoPath::new(root).expect("root"));
    module.workspace = Some(wsid(workspace));
    module
}

/// A two-module rust workspace: `app` depends on `errors`, one Test task.
fn rust_provider() -> FakeProvider {
    let mut response = DiscoverResponse::new(eid("rust"));
    response.workspaces.push(Workspace::new(
        wsid("rust"),
        RepoPath::new(".").expect("root"),
        ToolchainTag::new("cargo"),
    ));
    response
        .modules
        .push(module("rust", "errors", "crates/errors", "rust"));
    response
        .modules
        .push(module("rust", "app", "crates/app", "rust"));
    response.edges.push(Edge::new(
        mref("rust", "app"),
        mref("rust", "errors"),
        DepKind::Normal,
    ));

    let task = Task::new(
        "test",
        vec!["cargo".to_string(), "test".to_string()],
        FanOut::WholeWorkspace,
    );
    let adapter = FakeConfiguredAdapter::new(eid("rust"))
        .with_response(response)
        .with_tasks(vec![task]);
    FakeProvider::new(eid("rust")).with_adapter(adapter)
}

fn cache_input_provider(complete: bool, fan_out: FanOut) -> FakeProvider {
    let mut leaf = module("rust", "leaf", "leaf", "rust");
    leaf.cache_inputs_complete = complete;
    leaf_chain_provider(leaf, fan_out)
}

/// `app -> middle -> leaf` plus an unrelated `other`, around a custom `leaf`.
fn leaf_chain_provider(leaf: toven_model::Module, fan_out: FanOut) -> FakeProvider {
    let mut response = DiscoverResponse::new(eid("rust"));
    response.workspaces.push(Workspace::new(
        wsid("rust"),
        RepoPath::new(".").expect("root"),
        ToolchainTag::new("cargo"),
    ));
    response.modules.push(leaf);
    for name in ["middle", "app", "other"] {
        response.modules.push(module("rust", name, name, "rust"));
    }
    for (from, to) in [("app", "middle"), ("middle", "leaf")] {
        response.edges.push(Edge::new(
            mref("rust", from),
            mref("rust", to),
            DepKind::Normal,
        ));
    }
    let task = Task::new("test", vec!["cargo".into(), "test".into()], fan_out);
    let adapter = FakeConfiguredAdapter::new(eid("rust"))
        .with_response(response)
        .with_tasks(vec![task]);
    FakeProvider::new(eid("rust")).with_adapter(adapter)
}

/// The [`rust_provider`] discovery graph with no configured tasks.
fn rust_provider_without_tasks() -> FakeProvider {
    let mut response = DiscoverResponse::new(eid("rust"));
    response.workspaces.push(Workspace::new(
        wsid("rust"),
        RepoPath::new(".").expect("root"),
        ToolchainTag::new("cargo"),
    ));
    response
        .modules
        .push(module("rust", "errors", "crates/errors", "rust"));
    response
        .modules
        .push(module("rust", "app", "crates/app", "rust"));
    response.edges.push(Edge::new(
        mref("rust", "app"),
        mref("rust", "errors"),
        DepKind::Normal,
    ));

    let adapter = FakeConfiguredAdapter::new(eid("rust")).with_response(response);
    FakeProvider::new(eid("rust")).with_adapter(adapter)
}

/// The [`rust_provider`] workspace whose Test task declares one `shared_input`,
/// so the unit key folds (and would hash) that path when caching is active.
fn rust_provider_with_shared_input(path: &str) -> FakeProvider {
    let mut response = DiscoverResponse::new(eid("rust"));
    response.workspaces.push(Workspace::new(
        wsid("rust"),
        RepoPath::new(".").expect("root"),
        ToolchainTag::new("cargo"),
    ));
    response
        .modules
        .push(module("rust", "errors", "crates/errors", "rust"));
    response
        .modules
        .push(module("rust", "app", "crates/app", "rust"));
    response.edges.push(Edge::new(
        mref("rust", "app"),
        mref("rust", "errors"),
        DepKind::Normal,
    ));

    let mut task = Task::new(
        "test",
        vec!["cargo".to_string(), "test".to_string()],
        FanOut::WholeWorkspace,
    );
    task.shared_inputs = vec![path.to_string()];
    let adapter = FakeConfiguredAdapter::new(eid("rust"))
        .with_response(response)
        .with_tasks(vec![task]);
    FakeProvider::new(eid("rust")).with_adapter(adapter)
}

/// A single-module `command` ecosystem whose only task is `structure` — a task
/// the [`rust_provider`] does not define. Used to prove task-aware activation:
/// a task that lives in one ecosystem activates only that ecosystem's modules.
fn command_provider() -> FakeProvider {
    let mut response = DiscoverResponse::new(eid("command"));
    response.workspaces.push(Workspace::new(
        wsid("command"),
        RepoPath::new(".").expect("root"),
        ToolchainTag::new("ast-grep"),
    ));
    response
        .modules
        .push(module("command", "repo", ".", "command"));

    let task = Task::new(
        "structure",
        vec!["ast-grep".to_string(), "scan".to_string()],
        FanOut::WholeWorkspace,
    );
    let adapter = FakeConfiguredAdapter::new(eid("command"))
        .with_response(response)
        .with_tasks(vec![task]);
    FakeProvider::new(eid("command")).with_adapter(adapter)
}

fn document() -> Document {
    Document {
        project: ProjectConfig {
            name: "toven".to_string(),
            root: ".".to_string(),
            base_ref: None,
            global_inputs: Vec::new(),
        },
        toven: TovenConfig::default(),
        groups: BTreeMap::new(),
        overlays: Vec::new(),
        ecosystems: BTreeMap::from([(eid("rust"), serde_json::json!({}))]),
        modules: std::collections::BTreeMap::new(),
        members: Vec::new(),
        hooks: std::collections::BTreeMap::new(),
        units: std::collections::BTreeMap::new(),
        sets: std::collections::BTreeMap::new(),
        doctor: toven_core::config::DoctorConfig::default(),
    }
}

/// [`document`] extended with the `command` ecosystem section so both providers
/// load.
fn two_ecosystem_document() -> Document {
    let mut document = document();
    document
        .ecosystems
        .insert(eid("command"), serde_json::json!({}));
    document
}

fn request(intent: TaskIntent) -> PlanRequest {
    PlanRequest::new(
        "run-1",
        "toven",
        intent,
        AbsPath::new("/repo").expect("absolute"),
    )
}

#[test]
fn dependency_graph_does_not_require_a_schedulable_task() {
    let provider = rust_provider_without_tasks();
    let providers: Vec<&dyn Provider> = vec![&provider];
    let mut reporter = RecordingReporter::new();

    let graph = dependency_graph(
        &AbsPath::new("/repo").expect("absolute"),
        &document(),
        &providers,
        &PathDriverLocator::new(),
        &mut reporter,
    )
    .expect("graph succeeds");

    assert_eq!(graph.len(), 2);
    assert_eq!(graph.edges().len(), 1);
    assert_eq!(graph.edges()[0].from.module, mref("rust", "app"));
    assert_eq!(graph.edges()[0].to.module, mref("rust", "errors"));
}

#[test]
fn plans_full_federation_into_leaf_first_waves() {
    let provider = rust_provider();
    let providers: Vec<&dyn Provider> = vec![&provider];
    let vcs = FakeVcsReader::new();
    let digest = FakeSourceDigest::new();
    let prober = ScriptedToolchainProber::new();
    let cache = FakeCacheStore::new();
    let mut reporter = RecordingReporter::new();

    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
    let host = PlanHost::new(&readers, &digest, &prober, &cache);
    let plan = plan(
        &request(TaskIntent::resolve("test")),
        &document(),
        &providers,
        host,
        &mut reporter,
    )
    .expect("plan succeeds");

    // Whole-workspace fan-out collapses both modules into a single invocation.
    assert_eq!(plan.units.len(), 1);
    assert_eq!(plan.waves, vec![vec!["rust@rust#test".to_string()]]);

    let app = plan
        .units
        .iter()
        .find(|unit| unit.id == "rust@rust#test")
        .expect("collapsed unit present");
    assert_eq!(app.members.len(), 2);
    assert_eq!(app.argv, vec!["cargo".to_string(), "test".to_string()]);
    assert_eq!(app.workspace, Some(wsid("rust")));
    assert_eq!(app.task, "test");

    // One probe for the single active workspace; every unit is a cache miss.
    assert_eq!(prober.calls(), 1);
    assert!(
        plan.units
            .iter()
            .all(|unit| unit.cache == CacheVerdict::Miss)
    );
}

#[test]
fn group_task_override_splits_members_into_their_own_unit() {
    let provider = rust_provider();
    let providers: Vec<&dyn Provider> = vec![&provider];
    let vcs = FakeVcsReader::new();
    let digest = FakeSourceDigest::new();
    let prober = ScriptedToolchainProber::new();
    let cache = FakeCacheStore::new();
    let mut reporter = RecordingReporter::new();

    // `integration` overrides the Test argv for `app` only; `errors` keeps the
    // adapter default and stays in the plain whole-workspace batch unit.
    let mut document = document();
    let mut group = GroupConfig {
        modules: vec!["rust:app".to_string()],
        ..GroupConfig::default()
    };
    group.tasks.insert(
        "test".to_string(),
        TaskOverride {
            argv: Some(vec!["cargo".to_string(), "nextest".to_string()]),
            ..TaskOverride::default()
        },
    );
    document.groups.insert("integration".to_string(), group);

    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
    let host = PlanHost::new(&readers, &digest, &prober, &cache);
    let plan = plan(
        &request(TaskIntent::resolve("test")),
        &document,
        &providers,
        host,
        &mut reporter,
    )
    .expect("plan succeeds");

    assert_eq!(plan.units.len(), 2);
    let overridden = plan
        .units
        .iter()
        .find(|unit| unit.id == "rust@rust~integration#test")
        .expect("group-tagged unit present");
    assert_eq!(
        overridden.argv,
        vec!["cargo".to_string(), "nextest".to_string()]
    );
    assert_eq!(overridden.members, vec![mref("rust", "app").into()]);
    assert_eq!(overridden.origin, TaskOrigin::Group);

    let default = plan
        .units
        .iter()
        .find(|unit| unit.id == "rust@rust#test")
        .expect("default unit present");
    assert_eq!(default.argv, vec!["cargo".to_string(), "test".to_string()]);
    assert_eq!(default.members, vec![mref("rust", "errors").into()]);
    assert_eq!(default.origin, TaskOrigin::Project);
}

#[test]
fn conflicting_group_task_overrides_are_rejected() {
    let provider = rust_provider();
    let providers: Vec<&dyn Provider> = vec![&provider];
    let vcs = FakeVcsReader::new();
    let digest = FakeSourceDigest::new();
    let prober = ScriptedToolchainProber::new();
    let cache = FakeCacheStore::new();
    let mut reporter = RecordingReporter::new();

    // Both groups claim `app` and override `test`: an explicit, fail-closed error
    // rather than an implicit last-writer-wins.
    let override_group = |argv: &str| {
        let mut group = GroupConfig {
            modules: vec!["rust:app".to_string()],
            ..GroupConfig::default()
        };
        group.tasks.insert(
            "test".to_string(),
            TaskOverride {
                argv: Some(vec![argv.to_string()]),
                ..TaskOverride::default()
            },
        );
        group
    };
    let mut document = document();
    document
        .groups
        .insert("first".to_string(), override_group("nextest"));
    document
        .groups
        .insert("second".to_string(), override_group("cargo-test"));

    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
    let host = PlanHost::new(&readers, &digest, &prober, &cache);
    let error = plan(
        &request(TaskIntent::resolve("test")),
        &document,
        &providers,
        host,
        &mut reporter,
    )
    .expect_err("conflicting group overrides rejected");
    assert!(error.to_string().contains("conflicting groups"), "{error}");
}

#[test]
fn emits_phase_and_plan_events_in_order() {
    let provider = rust_provider();
    let providers: Vec<&dyn Provider> = vec![&provider];
    let vcs = FakeVcsReader::new();
    let digest = FakeSourceDigest::new();
    let prober = ScriptedToolchainProber::new();
    let cache = FakeCacheStore::new();
    let mut reporter = RecordingReporter::new();

    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
    let host = PlanHost::new(&readers, &digest, &prober, &cache);
    plan(
        &request(TaskIntent::resolve("test")),
        &document(),
        &providers,
        host,
        &mut reporter,
    )
    .expect("plan succeeds");

    let phases: Vec<Phase> = reporter
        .events()
        .iter()
        .filter_map(|event| match event {
            Event::PhaseStarted { phase } => Some(*phase),
            _ => None,
        })
        .collect();
    assert_eq!(
        phases,
        vec![
            Phase::Configure,
            Phase::Discover,
            Phase::Graph,
            Phase::Affected,
            Phase::Toolchain,
            Phase::Schedule,
        ]
    );

    let prepared = reporter
        .events()
        .iter()
        .any(|event| matches!(event, Event::PlanPrepared { waves: 1, units: 1 }));
    assert!(prepared, "expected PlanPrepared with 1 wave / 1 unit");

    let decided = reporter
        .events()
        .iter()
        .filter(|event| matches!(event, Event::CacheDecided { .. }))
        .count();
    assert_eq!(decided, 1);
}

#[test]
fn immutable_plan_round_trips_through_serde() {
    let provider = rust_provider();
    let providers: Vec<&dyn Provider> = vec![&provider];
    let vcs = FakeVcsReader::new();
    let digest = FakeSourceDigest::new();
    let prober = ScriptedToolchainProber::new();
    let cache = FakeCacheStore::new();
    let mut reporter = RecordingReporter::new();

    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
    let host = PlanHost::new(&readers, &digest, &prober, &cache);
    let plan = plan(
        &request(TaskIntent::resolve("test")),
        &document(),
        &providers,
        host,
        &mut reporter,
    )
    .expect("plan succeeds");

    let json = serde_json::to_string(&plan).expect("serialize");
    let back: Plan = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(plan, back);
}

#[test]
fn disabled_cache_skips_unit_key_so_unreadable_shared_input_never_aborts_plan() {
    // With caching disabled every unit's verdict is statically `Disabled`, so no
    // content key is needed. A shared input whose digest read would fail must
    // therefore never be consulted: lazy key computation keeps PLAN succeeding
    // instead of surfacing an avoidable digest error for an uncacheable unit.
    let provider = rust_provider_with_shared_input("unreadable.lock");
    let providers: Vec<&dyn Provider> = vec![&provider];
    let vcs = FakeVcsReader::new();
    let digest = FakeSourceDigest::new().with_failing_path("unreadable.lock");
    let prober = ScriptedToolchainProber::new();
    let cache = FakeCacheStore::new();
    let mut reporter = RecordingReporter::new();

    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
    let host = PlanHost::new(&readers, &digest, &prober, &cache);
    let request = request(TaskIntent::resolve("test")).with_cache_mode(CacheMode::Disabled);
    let plan = plan(&request, &document(), &providers, host, &mut reporter).expect("plan succeeds");

    assert!(
        plan.units
            .iter()
            .all(|unit| { unit.cache == CacheVerdict::Disabled && unit.cache_key.is_none() })
    );
}

#[test]
fn uncacheable_task_is_statically_disabled_even_with_caching_active() {
    // A mutating `*-fix` task authors `cacheable = false`. Even under an active
    // cache mode its unit must be statically `Disabled` (no key recorded), so a
    // stale content-key hit can never suppress the mutation on a later run.
    let mut response = DiscoverResponse::new(eid("rust"));
    response.workspaces.push(Workspace::new(
        wsid("rust"),
        RepoPath::new(".").expect("root"),
        ToolchainTag::new("cargo"),
    ));
    response
        .modules
        .push(module("rust", "errors", "crates/errors", "rust"));
    let mut task = Task::new(
        "format-fix",
        vec!["cargo".to_string(), "fmt".to_string()],
        FanOut::WholeWorkspace,
    );
    task.cacheable = false;
    let adapter = FakeConfiguredAdapter::new(eid("rust"))
        .with_response(response)
        .with_tasks(vec![task]);
    let provider = FakeProvider::new(eid("rust")).with_adapter(adapter);
    let providers: Vec<&dyn Provider> = vec![&provider];

    let vcs = FakeVcsReader::new();
    let digest = FakeSourceDigest::new();
    let prober = ScriptedToolchainProber::new();
    let cache = FakeCacheStore::new();
    let mut reporter = RecordingReporter::new();

    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
    let host = PlanHost::new(&readers, &digest, &prober, &cache);
    // An active read/write cache mode: only the task's own opt-out should disable
    // it.
    let request = request(TaskIntent::resolve("format-fix"));
    let plan = plan(&request, &document(), &providers, host, &mut reporter).expect("plan succeeds");

    assert!(
        plan.units
            .iter()
            .all(|unit| unit.cache == CacheVerdict::Disabled && unit.cache_key.is_none()),
        "an uncacheable task's units are statically Disabled",
    );
}

#[test]
fn workspace_inputs_rekey_every_member() {
    let mut response = DiscoverResponse::new(eid("rust"));
    let mut workspace = Workspace::new(
        wsid("rust"),
        RepoPath::new(".").expect("root"),
        ToolchainTag::new("cargo"),
    );
    workspace.cache_inputs = vec![RepoPath::new("Cargo.toml").expect("path")];
    response.workspaces.push(workspace);
    response
        .modules
        .push(module("rust", "errors", "crates/errors", "rust"));
    let adapter = FakeConfiguredAdapter::new(eid("rust"))
        .with_response(response)
        .with_tasks(vec![Task::new(
            "test",
            vec!["cargo".to_string(), "test".to_string()],
            FanOut::PerModule,
        )]);
    let provider = FakeProvider::new(eid("rust")).with_adapter(adapter);
    let providers: Vec<&dyn Provider> = vec![&provider];
    let vcs = FakeVcsReader::new();
    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
    let prober = ScriptedToolchainProber::new();
    let cache = FakeCacheStore::new();

    let key = |digest: &FakeSourceDigest| {
        let host = PlanHost::new(&readers, digest, &prober, &cache);
        let plan = plan(
            &request(TaskIntent::resolve("test")),
            &document(),
            &providers,
            host,
            &mut RecordingReporter::new(),
        )
        .expect("plan");
        plan.units[0].cache_key.clone().expect("key")
    };

    assert_ne!(
        key(&FakeSourceDigest::new()),
        key(&FakeSourceDigest::new().with_absent_path("Cargo.toml"))
    );
}

#[test]
fn a_task_that_rewrites_sources_disables_caching_for_the_modules_it_touches() {
    let mut response = DiscoverResponse::new(eid("rust"));
    response.workspaces.push(Workspace::new(
        wsid("rust"),
        RepoPath::new(".").expect("root"),
        ToolchainTag::new("cargo"),
    ));
    response
        .modules
        .push(module("rust", "errors", "crates/errors", "rust"));
    let mut fix = Task::new(
        "format-fix",
        vec!["cargo".to_string(), "fmt".to_string()],
        FanOut::WholeWorkspace,
    );
    fix.cacheable = false;
    let test = Task::new(
        "test",
        vec!["cargo".to_string(), "test".to_string()],
        FanOut::PerModule,
    );
    let adapter = FakeConfiguredAdapter::new(eid("rust"))
        .with_response(response)
        .with_tasks(vec![fix, test]);
    let provider = FakeProvider::new(eid("rust")).with_adapter(adapter);
    let providers: Vec<&dyn Provider> = vec![&provider];
    let vcs = FakeVcsReader::new();
    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
    let digest = FakeSourceDigest::new();
    let prober = ScriptedToolchainProber::new();
    let cache = FakeCacheStore::new();
    let host = PlanHost::new(&readers, &digest, &prober, &cache);

    for mode in [CacheMode::ReadWrite, CacheMode::Force] {
        let request = request(TaskIntent::resolve("test"))
            .with_also(vec![TaskIntent::resolve("format-fix")])
            .with_cache_mode(mode);
        let plan = plan(
            &request,
            &document(),
            &providers,
            host,
            &mut RecordingReporter::new(),
        )
        .expect("plan");

        assert!(
            plan.units
                .iter()
                .all(|unit| unit.cache == CacheVerdict::Disabled && unit.cache_key.is_none()),
            "{mode:?}: {:?}",
            plan.units
        );
    }
}

#[test]
fn force_mode_marks_every_unit_forced() {
    let provider = rust_provider();
    let providers: Vec<&dyn Provider> = vec![&provider];
    let vcs = FakeVcsReader::new();
    let digest = FakeSourceDigest::new();
    let prober = ScriptedToolchainProber::new();
    let cache = FakeCacheStore::new();
    let mut reporter = RecordingReporter::new();

    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
    let host = PlanHost::new(&readers, &digest, &prober, &cache);
    let request = request(TaskIntent::resolve("test")).with_cache_mode(CacheMode::Force);
    let plan = plan(&request, &document(), &providers, host, &mut reporter).expect("plan succeeds");

    assert!(
        plan.units
            .iter()
            .all(|unit| unit.cache == CacheVerdict::Forced)
    );
}

#[test]
fn incomplete_cache_inputs_disable_consumers_and_batches_even_in_force_mode() {
    for fan_out in [FanOut::PerModule, FanOut::Batchable, FanOut::WholeWorkspace] {
        for mode in [CacheMode::ReadWrite, CacheMode::Force] {
            let provider = cache_input_provider(false, fan_out);
            let providers: Vec<&dyn Provider> = vec![&provider];
            let vcs = FakeVcsReader::new();
            let digest = FakeSourceDigest::new();
            let prober = ScriptedToolchainProber::new();
            let cache = FakeCacheStore::new();
            let mut reporter = RecordingReporter::new();
            let readers =
                MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
            let host = PlanHost::new(&readers, &digest, &prober, &cache);
            let request = request(TaskIntent::resolve("test")).with_cache_mode(mode);
            let plan = plan(&request, &document(), &providers, host, &mut reporter)
                .expect("plan succeeds");
            assert!(!plan.units.is_empty());
            for unit in &plan.units {
                if unit
                    .members
                    .iter()
                    .any(|member| member.module.name.as_str() != "other")
                {
                    assert_eq!(unit.cache, CacheVerdict::Disabled, "{fan_out:?}, {mode:?}");
                    assert!(unit.cache_key.is_none());
                } else {
                    assert_ne!(unit.cache, CacheVerdict::Disabled);
                    assert!(unit.cache_key.is_some());
                }
            }
        }
    }
}

#[test]
fn incomplete_cache_inputs_cannot_hit_existing_success_records() {
    let complete = cache_input_provider(true, FanOut::PerModule);
    let incomplete = cache_input_provider(false, FanOut::PerModule);
    let vcs = FakeVcsReader::new();
    let digest = FakeSourceDigest::new();
    let prober = ScriptedToolchainProber::new();
    let mut cache = FakeCacheStore::new();
    let mut reporter = RecordingReporter::new();
    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
    let request = request(TaskIntent::resolve("test"));
    let host = PlanHost::new(&readers, &digest, &prober, &cache);
    let baseline =
        plan(&request, &document(), &[&complete], host, &mut reporter).expect("baseline");
    for unit in baseline.units {
        cache = cache.with_key(unit.cache_key.expect("cache key"));
    }
    let host = PlanHost::new(&readers, &digest, &prober, &cache);
    let result = plan(&request, &document(), &[&incomplete], host, &mut reporter).expect("plan");
    for unit in result.units {
        if unit.module.module.name.as_str() == "other" {
            assert_eq!(unit.cache, CacheVerdict::Hit);
        } else {
            assert_eq!(unit.cache, CacheVerdict::Disabled);
            assert!(unit.cache_key.is_none());
        }
    }
}

#[test]
fn changed_selection_keeps_incomplete_inputs_and_transitive_consumers_active() {
    let provider = cache_input_provider(false, FanOut::PerModule);
    let vcs = FakeVcsReader::new();
    let digest = FakeSourceDigest::new();
    let prober = ScriptedToolchainProber::new();
    let cache = FakeCacheStore::new();
    let mut reporter = RecordingReporter::new();
    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
    let host = PlanHost::new(&readers, &digest, &prober, &cache);
    let request = request(TaskIntent::resolve("test")).with_selection(Selection::Changed(Some(
        toven_ports::BaselineSpec::explicit("main"),
    )));
    let result = plan(&request, &document(), &[&provider], host, &mut reporter).expect("plan");
    let names: std::collections::BTreeSet<_> = result
        .units
        .iter()
        .map(|unit| unit.module.module.name.as_str())
        .collect();
    assert_eq!(
        names,
        std::collections::BTreeSet::from(["app", "leaf", "middle"])
    );
    assert!(
        result
            .units
            .iter()
            .all(|unit| unit.cache == CacheVerdict::Disabled)
    );
}

#[test]
fn external_roots_stay_affected_but_keep_caching() {
    let mut leaf = module("rust", "leaf", "leaf", "rust");
    leaf.external_roots = vec!["../sibling".to_string()];
    let provider = leaf_chain_provider(leaf, FanOut::PerModule);
    let vcs = FakeVcsReader::new();
    let digest = FakeSourceDigest::new();
    let prober = ScriptedToolchainProber::new();
    let cache = FakeCacheStore::new();
    let mut reporter = RecordingReporter::new();
    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
    let host = PlanHost::new(&readers, &digest, &prober, &cache);
    let request = request(TaskIntent::resolve("test")).with_selection(Selection::Changed(Some(
        toven_ports::BaselineSpec::explicit("main"),
    )));
    let result = plan(&request, &document(), &[&provider], host, &mut reporter).expect("plan");
    let names: std::collections::BTreeSet<_> = result
        .units
        .iter()
        .map(|unit| unit.module.module.name.as_str())
        .collect();
    assert_eq!(
        names,
        std::collections::BTreeSet::from(["app", "leaf", "middle"])
    );
    assert!(
        result
            .units
            .iter()
            .all(|unit| unit.cache != CacheVerdict::Disabled)
    );
}

#[test]
fn workspace_task_cannot_hide_incomplete_inputs_behind_a_narrow_selector() {
    let provider = cache_input_provider(false, FanOut::WholeWorkspace);
    let vcs = FakeVcsReader::new();
    let digest = FakeSourceDigest::new();
    let prober = ScriptedToolchainProber::new();
    let cache = FakeCacheStore::new();
    let mut reporter = RecordingReporter::new();
    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
    let host = PlanHost::new(&readers, &digest, &prober, &cache);
    let request = request(TaskIntent::resolve("test")).with_selection(Selection::Explicit {
        targets: vec![ModuleSelector::parse("rust:other").expect("selector")],
        include_dependents: false,
        include_dependencies: false,
    });
    let result = plan(&request, &document(), &[&provider], host, &mut reporter).expect("plan");
    assert_eq!(result.units.len(), 1);
    assert_eq!(result.units[0].cache, CacheVerdict::Disabled);
    assert!(result.units[0].cache_key.is_none());
}

#[test]
fn workspace_cache_key_covers_unselected_workspace_sources() {
    let provider = cache_input_provider(true, FanOut::WholeWorkspace);
    let vcs = FakeVcsReader::new();
    let digest = FakeSourceDigest::new();
    let changed_digest = FakeSourceDigest::new().with_absent_module(mref("rust", "leaf"));
    let prober = ScriptedToolchainProber::new();
    let cache = FakeCacheStore::new();
    let mut reporter = RecordingReporter::new();
    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
    let request = request(TaskIntent::resolve("test")).with_selection(Selection::Explicit {
        targets: vec![ModuleSelector::parse("rust:other").expect("selector")],
        include_dependents: false,
        include_dependencies: false,
    });
    let host = PlanHost::new(&readers, &digest, &prober, &cache);
    let baseline =
        plan(&request, &document(), &[&provider], host, &mut reporter).expect("baseline");
    let cache = cache.with_key(baseline.units[0].cache_key.clone().expect("key"));
    let host = PlanHost::new(&readers, &changed_digest, &prober, &cache);
    let result = plan(&request, &document(), &[&provider], host, &mut reporter).expect("plan");
    assert_eq!(result.units.len(), 1);
    assert_eq!(result.units[0].cache, CacheVerdict::Miss);
}

#[test]
fn changed_selection_restricts_active_units() {
    let provider = rust_provider();
    let providers: Vec<&dyn Provider> = vec![&provider];
    // Only `errors` sources changed; `app` is reached via the reverse closure.
    let vcs = FakeVcsReader::new().with_changed_since(vec![toven_ports::ChangeRecord::new(
        "crates/errors/lib.rs",
        toven_ports::ChangeStatus::Modified,
    )]);
    let digest = FakeSourceDigest::new();
    let prober = ScriptedToolchainProber::new();
    let cache = FakeCacheStore::new();
    let mut reporter = RecordingReporter::new();

    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
    let host = PlanHost::new(&readers, &digest, &prober, &cache);
    let request = request(TaskIntent::resolve("test")).with_selection(Selection::Changed(Some(
        toven_ports::BaselineSpec::explicit("main"),
    )));
    let plan = plan(&request, &document(), &providers, host, &mut reporter).expect("plan succeeds");

    let mut ids: Vec<&str> = plan.units.iter().map(|unit| unit.id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(ids, vec!["rust@rust#test"]);
}

#[test]
fn cache_keys_are_deterministic_and_drive_hits() {
    let provider = rust_provider();
    let providers: Vec<&dyn Provider> = vec![&provider];
    let vcs = FakeVcsReader::new();
    let digest = FakeSourceDigest::new();
    let prober = ScriptedToolchainProber::new();

    // First run: capture the deterministic content keys the plan queries.
    let recording = FakeCacheStore::new();
    let mut reporter = RecordingReporter::new();
    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
    let host = PlanHost::new(&readers, &digest, &prober, &recording);
    plan(
        &request(TaskIntent::resolve("test")),
        &document(),
        &providers,
        host,
        &mut reporter,
    )
    .expect("first plan succeeds");
    let keys = recording.queried();
    assert_eq!(keys.len(), 1, "one key per unit");

    // Second run: seed one captured key — the same key must recur (determinism) and
    // turn exactly that unit into a hit.
    let cache = FakeCacheStore::new().with_key(keys[0].clone());
    let mut reporter = RecordingReporter::new();
    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
    let host = PlanHost::new(&readers, &digest, &prober, &cache);
    let plan = plan(
        &request(TaskIntent::resolve("test")),
        &document(),
        &providers,
        host,
        &mut reporter,
    )
    .expect("second plan succeeds");

    let hits = plan
        .units
        .iter()
        .filter(|unit| unit.cache == CacheVerdict::Hit)
        .count();
    assert_eq!(hits, 1, "exactly one unit hits the seeded key");
}

/// A two-module rust workspace where `app` **dev**-depends on `errors`,
/// exposing a renamed test task (`my-test`, `kind = "test"`) and a plain custom
/// task (`deploy`, no recognized kind), each fanning per module.
fn dev_dep_provider() -> FakeProvider {
    let mut response = DiscoverResponse::new(eid("rust"));
    response.workspaces.push(Workspace::new(
        wsid("rust"),
        RepoPath::new(".").expect("root"),
        ToolchainTag::new("cargo"),
    ));
    response
        .modules
        .push(module("rust", "errors", "crates/errors", "rust"));
    response
        .modules
        .push(module("rust", "app", "crates/app", "rust"));
    response.edges.push(Edge::new(
        mref("rust", "app"),
        mref("rust", "errors"),
        DepKind::Dev,
    ));

    let my_test = Task::new(
        "my-test",
        vec!["cargo".to_string(), "nextest".to_string()],
        FanOut::PerModule,
    )
    .with_kind(TaskKind::Test);
    let deploy = Task::new("deploy", vec!["./deploy.sh".to_string()], FanOut::PerModule);
    let adapter = FakeConfiguredAdapter::new(eid("rust"))
        .with_response(response)
        .with_tasks(vec![my_test, deploy]);
    FakeProvider::new(eid("rust")).with_adapter(adapter)
}

/// `--dependencies` on the renamed test task must pull the dev-only
/// prerequisite into the plan: recognition reads the task's configured `kind =
/// "test"`, not the typed token, so a renamed test still propagates dev edges.
#[test]
fn renamed_test_task_propagates_dev_edges_by_its_configured_kind() {
    let provider = dev_dep_provider();
    let providers: Vec<&dyn Provider> = vec![&provider];
    let vcs = FakeVcsReader::new();
    let digest = FakeSourceDigest::new();
    let prober = ScriptedToolchainProber::new();
    let cache = FakeCacheStore::new();
    let mut reporter = RecordingReporter::new();

    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
    let host = PlanHost::new(&readers, &digest, &prober, &cache);
    let request = request(TaskIntent::resolve("my-test")).with_selection(Selection::Explicit {
        targets: vec![ModuleSelector::parse("rust:app").expect("selector")],
        include_dependents: false,
        include_dependencies: true,
    });
    let plan = plan(&request, &document(), &providers, host, &mut reporter).expect("plan succeeds");

    let modules: std::collections::BTreeSet<&str> = plan
        .units
        .iter()
        .flat_map(|unit| unit.members.iter().map(|key| key.module.name.as_str()))
        .collect();
    assert!(
        modules.contains("errors"),
        "the dev-only prerequisite is pulled in: {modules:?}"
    );
    // The task is addressable by its renamed name: its own argv is rendered.
    assert!(
        plan.units
            .iter()
            .any(|unit| unit.argv == ["cargo".to_string(), "nextest".to_string()]),
        "the renamed task's argv is scheduled"
    );
}

/// A plain named task with no recognized kind gets default (non-Test) edge
/// semantics: `--dependencies` does not cross the dev-only edge.
#[test]
fn plain_task_does_not_propagate_dev_edges() {
    let provider = dev_dep_provider();
    let providers: Vec<&dyn Provider> = vec![&provider];
    let vcs = FakeVcsReader::new();
    let digest = FakeSourceDigest::new();
    let prober = ScriptedToolchainProber::new();
    let cache = FakeCacheStore::new();
    let mut reporter = RecordingReporter::new();

    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
    let host = PlanHost::new(&readers, &digest, &prober, &cache);
    let request = request(TaskIntent::resolve("deploy")).with_selection(Selection::Explicit {
        targets: vec![ModuleSelector::parse("rust:app").expect("selector")],
        include_dependents: false,
        include_dependencies: true,
    });
    let plan = plan(&request, &document(), &providers, host, &mut reporter).expect("plan succeeds");

    let modules: std::collections::BTreeSet<&str> = plan
        .units
        .iter()
        .flat_map(|unit| unit.members.iter().map(|key| key.module.name.as_str()))
        .collect();
    assert_eq!(
        modules,
        std::collections::BTreeSet::from(["app"]),
        "a plain task does not cross the dev-only edge: {modules:?}"
    );
}

/// A task list's focus is the union of every task's closure: `--dependencies`
/// on `deploy,my-test` reaches the dev-only prerequisite through the test task,
/// even though the first task does not cross dev edges.
#[test]
fn a_task_list_focus_unions_every_tasks_closure() {
    let provider = dev_dep_provider();
    let providers: Vec<&dyn Provider> = vec![&provider];
    let vcs = FakeVcsReader::new();
    let digest = FakeSourceDigest::new();
    let prober = ScriptedToolchainProber::new();
    let cache = FakeCacheStore::new();
    let mut reporter = RecordingReporter::new();

    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
    let host = PlanHost::new(&readers, &digest, &prober, &cache);
    let request =
        request(TaskIntent::resolve("deploy")).with_also(vec![TaskIntent::resolve("my-test")]);
    let focus = Selection::Explicit {
        targets: vec![ModuleSelector::parse("rust:app").expect("selector")],
        include_dependents: false,
        include_dependencies: true,
    };
    let focused = plan_focused(
        &request,
        Some(&focus),
        &document(),
        &providers,
        host,
        &mut reporter,
    )
    .expect("plan succeeds");

    let names: std::collections::BTreeSet<&str> = focused
        .focus
        .as_ref()
        .expect("focus resolved")
        .iter()
        .map(|key| key.module.name.as_str())
        .collect();
    assert_eq!(names, std::collections::BTreeSet::from(["app", "errors"]));
}

/// Two ecosystems that tag the **same** task name with conflicting recognized
/// kinds: `rust` calls `verify` a `test`, `go` calls it a `build`.
fn conflicting_kind_providers() -> (FakeProvider, FakeProvider) {
    let mut rust = DiscoverResponse::new(eid("rust"));
    rust.workspaces.push(Workspace::new(
        wsid("rust"),
        RepoPath::new(".").expect("root"),
        ToolchainTag::new("cargo"),
    ));
    rust.modules
        .push(module("rust", "app", "crates/app", "rust"));
    let rust_verify = Task::new(
        "verify",
        vec!["cargo".to_string(), "test".to_string()],
        FanOut::PerModule,
    )
    .with_kind(TaskKind::Test);
    let rust_adapter = FakeConfiguredAdapter::new(eid("rust"))
        .with_response(rust)
        .with_tasks(vec![rust_verify]);

    let mut go = DiscoverResponse::new(eid("go"));
    go.workspaces.push(Workspace::new(
        wsid("go"),
        RepoPath::new(".").expect("root"),
        ToolchainTag::new("go"),
    ));
    go.modules.push(module("go", "svc", "services/svc", "go"));
    let go_verify = Task::new(
        "verify",
        vec!["go".to_string(), "build".to_string()],
        FanOut::PerModule,
    )
    .with_kind(TaskKind::Build);
    let go_adapter = FakeConfiguredAdapter::new(eid("go"))
        .with_response(go)
        .with_tasks(vec![go_verify]);

    (
        FakeProvider::new(eid("rust")).with_adapter(rust_adapter),
        FakeProvider::new(eid("go")).with_adapter(go_adapter),
    )
}

/// Recognition is order-independent: when two ecosystems configure the same
/// task name with different kinds the plan fails closed with an actionable
/// error, rather than resolving the kind by arbitrary adapter iteration order.
#[test]
fn conflicting_task_kinds_across_ecosystems_are_rejected() {
    let (rust, go) = conflicting_kind_providers();
    let providers: Vec<&dyn Provider> = vec![&rust, &go];
    let vcs = FakeVcsReader::new();
    let digest = FakeSourceDigest::new();
    let prober = ScriptedToolchainProber::new();
    let cache = FakeCacheStore::new();
    let mut reporter = RecordingReporter::new();

    let mut document = document();
    document.ecosystems.insert(eid("go"), serde_json::json!({}));

    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
    let host = PlanHost::new(&readers, &digest, &prober, &cache);
    let error = plan(
        &request(TaskIntent::resolve("verify")),
        &document,
        &providers,
        host,
        &mut reporter,
    )
    .expect_err("conflicting cross-ecosystem kinds rejected");
    let message = error.to_string();
    assert!(message.contains("conflicting kinds"), "{message}");
    assert!(message.contains("verify"), "{message}");
}

#[test]
fn a_task_activates_only_the_ecosystems_that_define_it() {
    let rust = rust_provider();
    let command = command_provider();
    let providers: Vec<&dyn Provider> = vec![&rust, &command];
    let vcs = FakeVcsReader::new();
    let digest = FakeSourceDigest::new();
    let prober = ScriptedToolchainProber::new();
    let cache = FakeCacheStore::new();
    let mut reporter = RecordingReporter::new();

    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));

    // `structure` lives only in the command ecosystem, so a default (all-modules)
    // run activates command:repo alone — the rust modules that lack the task are
    // dropped instead of failing the whole plan.
    let host = PlanHost::new(&readers, &digest, &prober, &cache);
    let structure = plan(
        &request(TaskIntent::resolve("structure")),
        &two_ecosystem_document(),
        &providers,
        host,
        &mut reporter,
    )
    .expect("structure plans over the command ecosystem alone");
    assert_eq!(structure.units.len(), 1);
    assert_eq!(structure.units[0].task, "structure");
    assert_eq!(
        structure.units[0].argv,
        vec!["ast-grep".to_string(), "scan".to_string()]
    );
    assert!(
        structure.units[0]
            .members
            .iter()
            .all(|key| key.module().ecosystem == eid("command")),
        "structure must not activate rust modules"
    );

    // `test` lives only in the rust ecosystem, so the mirror holds: command:repo
    // is dropped and the plan is the rust workspace batch.
    let host = PlanHost::new(&readers, &digest, &prober, &cache);
    let test = plan(
        &request(TaskIntent::resolve("test")),
        &two_ecosystem_document(),
        &providers,
        host,
        &mut reporter,
    )
    .expect("test plans over the rust ecosystem alone");
    assert_eq!(test.units.len(), 1);
    assert_eq!(test.units[0].task, "test");
    assert!(
        test.units[0]
            .members
            .iter()
            .all(|key| key.module().ecosystem == eid("rust")),
        "test must not activate the command module"
    );
}

/// The [`rust_provider`] graph whose per-module `test` task applies only to
/// `modules`.
fn rust_provider_with_task_modules(modules: &[&str]) -> FakeProvider {
    let mut response = DiscoverResponse::new(eid("rust"));
    response.workspaces.push(Workspace::new(
        wsid("rust"),
        RepoPath::new(".").expect("root"),
        ToolchainTag::new("cargo"),
    ));
    response
        .modules
        .push(module("rust", "errors", "crates/errors", "rust"));
    response
        .modules
        .push(module("rust", "app", "crates/app", "rust"));
    response.edges.push(Edge::new(
        mref("rust", "app"),
        mref("rust", "errors"),
        DepKind::Normal,
    ));
    let mut task = Task::new(
        "test",
        vec!["cargo".to_string(), "test".to_string()],
        FanOut::PerModule,
    );
    task.modules = modules.iter().map(ToString::to_string).collect();
    let adapter = FakeConfiguredAdapter::new(eid("rust"))
        .with_response(response)
        .with_tasks(vec![task]);
    FakeProvider::new(eid("rust")).with_adapter(adapter)
}

fn plan_task_modules(modules: &[&str], selection: Selection) -> rskit_errors::AppResult<Plan> {
    let provider = rust_provider_with_task_modules(modules);
    let providers: Vec<&dyn Provider> = vec![&provider];
    let vcs = FakeVcsReader::new();
    let digest = FakeSourceDigest::new();
    let prober = ScriptedToolchainProber::new();
    let cache = FakeCacheStore::new();
    let mut reporter = RecordingReporter::new();
    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
    let host = PlanHost::new(&readers, &digest, &prober, &cache);
    plan(
        &request(TaskIntent::resolve("test")).with_selection(selection),
        &document(),
        &providers,
        host,
        &mut reporter,
    )
}

#[test]
fn a_task_with_modules_plans_only_those_modules() {
    let plan = plan_task_modules(&["app"], Selection::All).expect("plans");
    let members: Vec<_> = plan
        .units
        .iter()
        .flat_map(|unit| unit.members.iter().map(|key| key.module().name.clone()))
        .collect();
    assert_eq!(members, ["app"]);
}

#[test]
fn an_explicitly_selected_module_outside_task_modules_is_rejected() {
    let error = plan_task_modules(
        &["app"],
        Selection::Explicit {
            targets: vec![ModuleSelector::parse("rust:errors").expect("selector")],
            include_dependents: false,
            include_dependencies: false,
        },
    )
    .expect_err("an excluded module cannot be forced");
    let message = error.to_string();
    assert!(message.contains("applies only to"), "{message}");
    assert!(message.contains("errors"), "{message}");
}

#[test]
fn task_modules_naming_no_discovered_module_are_rejected() {
    let error = plan_task_modules(&["ap"], Selection::All).expect_err("typo rejected");
    let message = error.to_string();
    assert!(
        message.contains("ecosystems.rust.tasks.test.modules"),
        "{message}"
    );
    assert!(message.contains("'ap'"), "{message}");
}

#[test]
fn an_unknown_task_still_errors_when_no_ecosystem_defines_it() {
    let rust = rust_provider();
    let command = command_provider();
    let providers: Vec<&dyn Provider> = vec![&rust, &command];
    let vcs = FakeVcsReader::new();
    let digest = FakeSourceDigest::new();
    let prober = ScriptedToolchainProber::new();
    let cache = FakeCacheStore::new();
    let mut reporter = RecordingReporter::new();

    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
    let host = PlanHost::new(&readers, &digest, &prober, &cache);
    let error = plan(
        &request(TaskIntent::resolve("structur")),
        &two_ecosystem_document(),
        &providers,
        host,
        &mut reporter,
    )
    .expect_err("a task no ecosystem defines is rejected");
    // The error names every selected ecosystem, not just the first module's,
    // and suggests the nearest task any of them defines.
    let message = error.to_string();
    assert!(
        message.contains("ecosystems 'command', 'rust' have no 'structur' task"),
        "{message}"
    );
    assert!(message.contains("Did you mean 'structure'?"), "{message}");
    assert_eq!(
        error.details().get("missing_task"),
        Some(&serde_json::Value::from("structur"))
    );
    assert_eq!(
        error.details().get("suggested_task"),
        Some(&serde_json::Value::from("structure"))
    );
}

#[test]
fn a_task_list_skips_a_task_another_ecosystem_defines_on_an_explicit_selection() {
    // `structure` lives only in the command ecosystem; listing it beside `test`
    // on an explicitly selected Rust module plans just the Rust test.
    let rust = rust_provider();
    let command = command_provider();
    let providers: Vec<&dyn Provider> = vec![&rust, &command];
    let vcs = FakeVcsReader::new();
    let digest = FakeSourceDigest::new();
    let prober = ScriptedToolchainProber::new();
    let cache = FakeCacheStore::new();
    let mut reporter = RecordingReporter::new();

    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
    let host = PlanHost::new(&readers, &digest, &prober, &cache);
    let request = request(TaskIntent::resolve("test"))
        .with_also(vec![TaskIntent::resolve("structure")])
        .with_selection(Selection::Explicit {
            targets: vec![ModuleSelector::parse("rust:app").expect("selector")],
            include_dependents: false,
            include_dependencies: false,
        });
    let plan = plan(
        &request,
        &two_ecosystem_document(),
        &providers,
        host,
        &mut reporter,
    )
    .expect("the list plans the task that applies");

    let ids: Vec<&str> = plan.units.iter().map(|unit| unit.id.as_str()).collect();
    assert!(!ids.is_empty(), "the Rust test must be planned");
    assert!(ids.iter().all(|id| id.ends_with("#test")), "{ids:?}");
}

#[test]
fn a_task_list_naming_a_task_no_ecosystem_defines_still_errors() {
    let rust = rust_provider();
    let command = command_provider();
    let providers: Vec<&dyn Provider> = vec![&rust, &command];
    let vcs = FakeVcsReader::new();
    let digest = FakeSourceDigest::new();
    let prober = ScriptedToolchainProber::new();
    let cache = FakeCacheStore::new();
    let mut reporter = RecordingReporter::new();

    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
    let host = PlanHost::new(&readers, &digest, &prober, &cache);
    let request = request(TaskIntent::resolve("test"))
        .with_also(vec![TaskIntent::resolve("bogus")])
        .with_selection(Selection::Explicit {
            targets: vec![ModuleSelector::parse("rust:app").expect("selector")],
            include_dependents: false,
            include_dependencies: false,
        });
    let error = plan(
        &request,
        &two_ecosystem_document(),
        &providers,
        host,
        &mut reporter,
    )
    .expect_err("a task no ecosystem defines is rejected");
    assert!(
        error
            .to_string()
            .contains("ecosystems 'command', 'rust' have no 'bogus' task"),
        "{error}"
    );
}

#[test]
fn a_changed_selection_outside_the_task_defining_ecosystems_plans_nothing() {
    // A docs-only change touches command:repo alone. `test` lives only in the
    // rust ecosystem, so the affected run has nothing to do — it is not an
    // unknown task.
    let rust = rust_provider();
    let command = command_provider();
    let providers: Vec<&dyn Provider> = vec![&rust, &command];
    let vcs = FakeVcsReader::new();
    let digest = FakeSourceDigest::new();
    let prober = ScriptedToolchainProber::new();
    let cache = FakeCacheStore::new();
    let mut reporter = RecordingReporter::new();

    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
    let host = PlanHost::new(&readers, &digest, &prober, &cache);
    let request = request(TaskIntent::resolve("test"))
        .with_selection(Selection::ChangedPaths(vec!["docs/intro.md".to_string()]));
    let plan = plan(
        &request,
        &two_ecosystem_document(),
        &providers,
        host,
        &mut reporter,
    )
    .expect("an affected set without the task plans nothing");
    assert!(plan.units.is_empty(), "{:?}", plan.units);
}

#[test]
fn a_task_typo_on_a_changed_selection_suggests_from_every_ecosystem() {
    // The docs-only change activates command:repo alone, yet the typo hint must
    // still find `test` in the rust ecosystem.
    let rust = rust_provider();
    let command = command_provider();
    let providers: Vec<&dyn Provider> = vec![&rust, &command];
    let vcs = FakeVcsReader::new();
    let digest = FakeSourceDigest::new();
    let prober = ScriptedToolchainProber::new();
    let cache = FakeCacheStore::new();
    let mut reporter = RecordingReporter::new();

    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
    let host = PlanHost::new(&readers, &digest, &prober, &cache);
    let request = request(TaskIntent::resolve("tset"))
        .with_selection(Selection::ChangedPaths(vec!["docs/intro.md".to_string()]));
    let error = plan(
        &request,
        &two_ecosystem_document(),
        &providers,
        host,
        &mut reporter,
    )
    .expect_err("a task no ecosystem defines is rejected");
    let message = error.to_string();
    assert!(
        message.contains("ecosystems 'command', 'rust' have no 'tset' task"),
        "{message}"
    );
    assert!(message.contains("Did you mean 'test'?"), "{message}");
}

#[test]
fn narrowing_to_a_task_defining_ecosystem_keeps_the_full_activation_diagnostic() {
    // A changed global input forces fail-open full activation of every module.
    // `structure` lives only in the command ecosystem, so the set narrows to
    // command:repo — still every module that defines the task, so the
    // `FullActivation` event must explain why it ran.
    let rust = rust_provider();
    let command = command_provider();
    let providers: Vec<&dyn Provider> = vec![&rust, &command];
    let vcs = FakeVcsReader::new();
    let digest = FakeSourceDigest::new();
    let prober = ScriptedToolchainProber::new();
    let cache = FakeCacheStore::new();
    let mut reporter = RecordingReporter::new();

    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
    let host = PlanHost::new(&readers, &digest, &prober, &cache);
    let request =
        request(TaskIntent::resolve("structure")).with_selection(Selection::ChangedPaths(vec![
            ".github/workflows/ci.yml".to_string(),
        ]));
    let mut document = two_ecosystem_document();
    document.project.global_inputs = vec![".github/workflows/*".to_string()];
    let plan = plan(&request, &document, &providers, host, &mut reporter)
        .expect("structure plans over the command ecosystem alone");

    assert!(
        plan.units.iter().all(|unit| unit
            .members
            .iter()
            .all(|key| key.module().ecosystem == eid("command"))),
        "structure must narrow to the command ecosystem"
    );
    assert!(
        reporter
            .events()
            .iter()
            .any(|event| matches!(event, Event::FullActivation { .. })),
        "a narrowed full run must still emit a FullActivation event"
    );
}

#[test]
fn an_unnarrowed_full_activation_keeps_its_diagnostic() {
    // When every active module defines the task, restriction drops nothing, so
    // the forced-full-activation diagnostic survives and the `FullActivation`
    // event still fires — the single-ecosystem `test` run over an unclassified
    // changed path.
    let rust = rust_provider();
    let providers: Vec<&dyn Provider> = vec![&rust];
    let vcs = FakeVcsReader::new();
    let digest = FakeSourceDigest::new();
    let prober = ScriptedToolchainProber::new();
    let cache = FakeCacheStore::new();
    let mut reporter = RecordingReporter::new();

    let readers = MemberVcsReaders::single(&vcs, toven_ports::BaselineSpec::explicit("main"));
    let host = PlanHost::new(&readers, &digest, &prober, &cache);
    let request =
        request(TaskIntent::resolve("test")).with_selection(Selection::ChangedPaths(vec![
            "unowned/loose-file.txt".to_string(),
        ]));
    plan(&request, &document(), &providers, host, &mut reporter).expect("test plans");

    let full_activation = reporter
        .events()
        .iter()
        .find_map(|event| match event {
            Event::FullActivation { paths } => Some(paths.clone()),
            _ => None,
        })
        .expect("an unclassified path must still emit FullActivation when nothing is narrowed");
    assert_eq!(full_activation, vec!["unowned/loose-file.txt".to_string()]);
}

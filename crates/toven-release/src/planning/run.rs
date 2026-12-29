//! Combined release facade: PLAN then APPLY in one call for the CLI `release`
//! verb.
//!
//! [`release_plan`](super::release_plan) and the per-member APPLY are exposed
//! separately so each phase is testable in isolation, but a one-shot `toven
//! release` needs the discovered modules and resolved release targets that the
//! PLAN cut computes internally. This facade prepares the front matter once,
//! reuses it for both the plan and the apply, and returns the terminal
//! [`ReleaseStats`] — keeping the discovery/target wiring engine-owned so the
//! CLI stays a thin caller.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use rskit_errors::{AppError, AppResult, ErrorCode};
use toven_ports::{HookInvocation, HookRunner, Provider, Reporter, ToolRunner};

use crate::execution::federated::release_apply_by_member;
use crate::hosting::host;
use crate::hosting::reconcile;
use crate::planning::plan::{
    add_interrupted, plan_with_context, release_targets, resolve_release_settings,
};
use crate::{BumpOverrides, ReleaseApplyOptions, ReleaseStats};
use toven_core::config::{Document, VerbId};
use toven_core::federation::baseline::MemberVcsReaders;
use toven_core::federation::member_repo::MemberReleaseRepos;
use toven_core::federation::resolve::PathDriverLocator;
use toven_core::plan::{PlanRequest, prepare_front};

/// Plan and apply a release in one call.
///
/// Prepares the shared PLAN front matter once, derives the release plan and
/// targets from it, then runs the per-member release APPLY tail. `readers` are
/// the per-member change seams and `repos` the per-member commit/tag/push
/// ports; a single-repo project is the N=1 degenerate member. `overrides` carry
/// the per-run bump argv (level flags, set-version, prerelease channel, base,
/// offline).
///
/// When the run publishes and pushes, a config-gated hosted-release phase runs
/// after APPLY: every tagged module whose `[…release].host` names a forge cuts
/// a forge Release over the one topological order. `--no-push` (a non-pushing
/// APPLY) skips the phase, consistent with the tag push it depends on.
///
/// The project-level `[hooks.<verb>]` for `verb` (composed with the umbrella
/// `[hooks.release]`) run through the injected [`HookRunner`]: every resolved
/// `pre` reference runs before **any** mutation (a failing `pre` hook aborts the
/// release before the reconcile pre-pass, mutation, or publish), and every
/// resolved `post` reference runs after a fully successful release (the
/// reconcile short-circuit deliberately skips them).
///
/// # Errors
/// Propagates configuration/discovery/graph failures, release-plan failures,
/// pre/post hook failures, release-apply failures (guardrails, mutation,
/// tagging, publishing), and hosted-release failures.
#[allow(clippy::too_many_arguments)]
#[allow(clippy::too_many_lines)] // a linear release pipeline: reconcile → plan → apply → hosted phase, read top-to-bottom
pub fn release_run(
    request: &PlanRequest,
    document: &Document,
    providers: &[&dyn Provider],
    readers: &MemberVcsReaders<'_>,
    repos: &MemberReleaseRepos<'_>,
    overrides: &BumpOverrides,
    reporter: &mut dyn Reporter,
    hooks: &dyn HookRunner,
    verb: VerbId,
    options: &ReleaseApplyOptions,
    runner: &Arc<dyn ToolRunner>,
) -> AppResult<ReleaseStats> {
    let locator = PathDriverLocator::new();
    let context = prepare_front(
        &request.project_root,
        document,
        providers,
        &locator,
        reporter,
    )?;
    let targets = release_targets(&context, readers)?;

    // The project-level lifecycle hooks for this verb (composed with the
    // umbrella `[hooks.release]`). `pre` hooks run before the reconcile pre-pass
    // and every mutation below, so a failing gate (e.g. a test task) aborts the
    // release before anything is written, tagged, or published; `post` hooks run
    // after a fully successful run.
    let lifecycle = document.hooks_for(verb);
    for reference in &lifecycle.pre {
        hooks.run_hook(HookInvocation::Before, reference)?;
    }

    // Resolve settings once up front and reuse the same map for the reconcile
    // pre-pass and the hosted phase so both see one consistent resolution.
    let settings = resolve_release_settings(&context, &targets)?;

    // Reconcile pre-pass: complete a hosted Release for the already-published
    // current version before planning any bump. A run that published the tag and
    // registry version but failed before cutting the forge Release leaves an
    // immutable, un-hostable state the bump planner can never reach (a changed
    // module always plans a forward bump; an unchanged module is dropped from the
    // plan). Keyed on the published+tagged+unhosted state, this pre-pass is
    // reachable by the automatic `release publish` re-dispatch. It runs only for
    // a pushing publish (the hosted phase depends on the pushed tag) and
    // short-circuits the run only when it actually creates a missing Release, so
    // a legitimate new release is never blocked.
    if options.publish && !options.no_push {
        let hosts = host::build_hosts(&settings, runner)?;
        let mut stats = ReleaseStats::new(0);
        let created = reconcile::reconcile_hosted_releases(
            &context.federation.modules,
            &targets,
            &settings,
            repos,
            &hosts,
            request.project_root.as_path(),
            &mut stats,
        )?;
        if created {
            stats.resumed = true;
            reporter.emit(&toven_model::Event::Warning {
                message: "the tag and registry version for the current release are already \
                          published; completing only the missing hosted Release and skipping the \
                          manifest mutation, commit, tag, push, and registry publish"
                    .to_string(),
            })?;
            return Ok(stats);
        }
    }

    let mut plan = plan_with_context(
        &context,
        request,
        readers,
        overrides,
        &targets,
        crate::versioning::bump::CutIntent::Verify,
        reporter,
    )?;
    // A rerun of an interrupted release has nothing new to plan; finish the
    // release already tagged at `HEAD`.
    add_interrupted(&context, overrides, &targets, repos, &mut plan)?;
    let mut stats = release_apply_by_member(
        &plan,
        &context.federation.modules,
        &targets,
        repos,
        reporter,
        options,
    )?;

    // A resumed apply skipped the already-applied git mutation phase; surface it
    // so the operator sees why no commit happened.
    if stats.resumed {
        reporter.emit(&toven_model::Event::Warning {
            message: "release tags already exist for the planned version; skipping the manifest \
                      mutation and commit, and completing only what is missing from the tags, \
                      push, registry, and hosted releases"
                .to_string(),
        })?;
    }

    // The hosted-release phase runs after a pushing publish: it needs the pushed
    // tag on the forge to cut a Release against.
    if options.publish && !options.no_push {
        // A member is hostable when its release tag is on the forge to cut a
        // Release against. A Toven-owned member's tag is there only when Toven
        // pushed it (`push` permits push); a maintainer-owned member's tag is
        // created and pushed by the maintainer out of band, so it is hostable
        // regardless of Toven's push policy — `maintainer_apply` already failed
        // closed if the tag was absent.
        let hostable_members = plan
            .entries
            .iter()
            .filter(|entry| {
                settings.get(&entry.module).is_some_and(|resolved| {
                    resolved.entrypoint.is_maintainer_owned() || resolved.push.permits_push()
                })
            })
            .map(|entry| entry.module.member.clone())
            .collect::<BTreeSet<_>>();
        let planned =
            host::planned_host_releases(&plan, &context.federation.modules, &targets, &settings)?;
        let mut planned = planned
            .into_iter()
            .filter(|entry| hostable_members.contains(&entry.member))
            .collect::<Vec<_>>();
        if !planned.is_empty() {
            let hosts = host::build_hosts(&settings, runner)?;
            // A resumed run only completes Releases that are missing: an existing
            // one is immutable, and its notes may legitimately differ.
            if stats.resumed {
                planned = missing_releases(planned, &hosts, repos, request.project_root.as_path())?;
            }
            host::run_host_phase(
                &planned,
                &hosts,
                repos,
                request.project_root.as_path(),
                &mut stats,
            )
            .map_err(|error| {
                crate::execution::apply::forward_recovery_error(
                    "the release commit, tags, and registry publication completed",
                    "hosted release",
                    error,
                )
            })?;
        }
    }
    // `post` hooks run only after a fully successful release (the reconcile
    // pre-pass short-circuit above intentionally skips them: it completes a prior
    // release's missing hosted Release, not a fresh mutation).
    for reference in &lifecycle.post {
        hooks.run_hook(HookInvocation::After, reference)?;
    }
    Ok(stats)
}

/// Keep only the planned Releases that do not exist yet.
fn missing_releases(
    planned: Vec<host::PlannedHostRelease>,
    hosts: &host::ReleaseHosts,
    repos: &MemberReleaseRepos<'_>,
    project_root: &Path,
) -> AppResult<Vec<host::PlannedHostRelease>> {
    let mut missing = Vec::new();
    for entry in planned {
        let host = hosts.get(&entry.forge).ok_or_else(|| {
            AppError::new(
                ErrorCode::Internal,
                format!("no host adapter resolved for forge '{}'", entry.forge),
            )
        })?;
        let root = repos
            .root_for(entry.member.as_ref())
            .unwrap_or(project_root);
        if entry.maintainer_owned || !host.release_exists(root, &entry.release.tag)? {
            missing.push(entry);
        }
    }
    Ok(missing)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use rskit_config::RawValue;
    use serde_json::json;
    use toven_model::{AbsPath, EcosystemId, Module, ModuleRef, RepoPath};
    use toven_ports::{
        BaselineSpec, ChangeRecord, ChangeStatus, CommonEcosystemConfig, DiscoverResponse,
        HostConfig, Provider, ReleaseConfig, TaskIntent,
    };
    use toven_testkit::{
        FakeConfiguredAdapter, FakeProvider, FakeReleaseTarget, FakeVcsReader, FakeVcsWriter,
        RecordingHookRunner, RecordingReporter,
    };

    use super::release_run;
    use crate::{BumpOverrides, ReleaseApplyOptions};
    use std::sync::Arc;
    use toven_ports::ToolRunner;
    use toven_testkit::doubles::FakeToolRunner;

    fn test_runner() -> Arc<dyn ToolRunner> {
        Arc::new(FakeToolRunner::new())
    }

    use toven_core::config::{Document, ProjectConfig, TovenConfig, VerbId};
    use toven_core::federation::baseline::MemberVcsReaders;
    use toven_core::federation::member_repo::{MemberReleaseRepo, MemberReleaseRepos};
    use toven_core::plan::{PlanRequest, Selection};

    fn eid() -> EcosystemId {
        EcosystemId::new("rust").unwrap()
    }

    fn mref(name: &str) -> ModuleRef {
        ModuleRef::new(eid(), name).unwrap()
    }

    fn module(name: &str) -> Module {
        Module::new(mref(name), RepoPath::new(format!("crates/{name}")).unwrap())
    }

    fn request() -> PlanRequest {
        PlanRequest::new(
            "r1",
            "t",
            TaskIntent::resolve("release"),
            AbsPath::new("/repo").unwrap(),
        )
        .with_selection(Selection::Changed(Some(BaselineSpec::explicit("main"))))
    }

    fn document() -> Document {
        let mut ecosystems = BTreeMap::new();
        ecosystems.insert(eid(), RawValue::from(json!({ "release": {} })));
        Document {
            project: ProjectConfig {
                name: "t".to_string(),
                root: ".".to_string(),
                base_ref: None,
                global_inputs: Vec::new(),
            },
            toven: TovenConfig::default(),
            groups: BTreeMap::new(),
            overlays: Vec::new(),
            ecosystems,
            modules: BTreeMap::new(),
            members: Vec::new(),
            hooks: BTreeMap::new(),
            units: BTreeMap::new(),
            sets: BTreeMap::new(),
            doctor: toven_core::config::DoctorConfig::default(),
        }
    }

    /// A document whose `[hooks.tag]` carries `pre`/`post` references, so the
    /// tag-verb release run (the default `ReleaseApplyOptions`) drives them.
    fn document_with_hooks(pre: &[&str], post: &[&str]) -> Document {
        let mut document = document();
        document.hooks.insert(
            VerbId::Tag,
            toven_ports::HooksConfig {
                pre: pre
                    .iter()
                    .map(|reference| (*reference).to_string())
                    .collect(),
                post: post
                    .iter()
                    .map(|reference| (*reference).to_string())
                    .collect(),
            },
        );
        document
    }

    fn provider_with_host_and_push(push: bool) -> FakeProvider {
        provider_with_host_push_and_published(push, Vec::new())
    }

    fn provider_with_host_push_and_published(
        push: bool,
        published: Vec<rskit_version::semver::Version>,
    ) -> FakeProvider {
        let mut response = DiscoverResponse::new(eid());
        response.modules = vec![module("core")];
        let common = CommonEcosystemConfig {
            release: ReleaseConfig {
                registry: Some("crates-io".into()),
                host: Some(HostConfig {
                    forge: Some("github".into()),
                    ..HostConfig::default()
                }),
                push: Some(push),
                ..ReleaseConfig::default()
            },
            ..CommonEcosystemConfig::default()
        };
        let adapter = FakeConfiguredAdapter::new(eid())
            .with_response(response)
            .with_common(common)
            .with_release_target(FakeReleaseTarget::new().with_published_versions(published));
        FakeProvider::new(eid()).with_adapter(adapter)
    }

    // A configured hosted release must NOT be cut when the run does not push: the
    // host phase depends on the pushed tag, so `--no-push` skips it.
    #[test]
    fn host_phase_is_skipped_when_the_run_does_not_push() {
        let provider = provider_with_host_and_push(true);
        let providers: Vec<&dyn Provider> = vec![&provider];
        let plan_reader = FakeVcsReader::new().with_changed_since(vec![ChangeRecord::new(
            "crates/core/src/lib.rs",
            ChangeStatus::Modified,
        )]);
        let readers = MemberVcsReaders::single(&plan_reader, BaselineSpec::explicit("main"));
        let apply_reader = FakeVcsReader::new();
        let writer = FakeVcsWriter::new().with_commit_oid("c1");
        let repos = MemberReleaseRepos::new(vec![MemberReleaseRepo::new(
            None,
            AbsPath::new("/repo").unwrap().as_path().to_path_buf(),
            &apply_reader,
            &writer,
        )]);
        let mut reporter = RecordingReporter::new();

        let stats = release_run(
            &request(),
            &document(),
            &providers,
            &readers,
            &repos,
            &BumpOverrides::new(),
            &mut reporter,
            &RecordingHookRunner::new(),
            VerbId::Publish,
            &ReleaseApplyOptions {
                no_push: true,
                publish: true,
                ..ReleaseApplyOptions::default()
            },
            &test_runner(),
        )
        .unwrap();

        assert_eq!(stats.published_modules, 1);
        assert_eq!(stats.hosted_releases, 0);
    }

    #[test]
    fn host_phase_is_skipped_when_member_config_disables_push() {
        let provider = provider_with_host_and_push(false);
        let providers: Vec<&dyn Provider> = vec![&provider];
        let plan_reader = FakeVcsReader::new().with_changed_since(vec![ChangeRecord::new(
            "crates/core/src/lib.rs",
            ChangeStatus::Modified,
        )]);
        let readers = MemberVcsReaders::single(&plan_reader, BaselineSpec::explicit("main"));
        let apply_reader = FakeVcsReader::new();
        let writer = FakeVcsWriter::new().with_commit_oid("c1");
        let repos = MemberReleaseRepos::new(vec![MemberReleaseRepo::new(
            None,
            AbsPath::new("/repo").unwrap().as_path().to_path_buf(),
            &apply_reader,
            &writer,
        )]);
        let mut reporter = RecordingReporter::new();

        let stats = release_run(
            &request(),
            &document(),
            &providers,
            &readers,
            &repos,
            &BumpOverrides::new(),
            &mut reporter,
            &RecordingHookRunner::new(),
            VerbId::Publish,
            &ReleaseApplyOptions {
                no_push: false,
                publish: true,
                ..ReleaseApplyOptions::default()
            },
            &test_runner(),
        )
        .unwrap();

        assert_eq!(stats.hosted_releases, 0);
        assert!(
            !writer
                .writes()
                .iter()
                .any(|write| matches!(write, toven_testkit::VcsWrite::Push { .. }))
        );
    }

    /// Run `release publish` again on a `HEAD` whose release tag already
    /// exists, with nothing changed since that tag.
    fn rerun_publish(
        tag_commit: &str,
        published: Vec<rskit_version::semver::Version>,
    ) -> (crate::ReleaseStats, Vec<toven_testkit::VcsWrite>) {
        let provider = provider_with_host_push_and_published(true, published);
        let providers: Vec<&dyn Provider> = vec![&provider];
        let tag = toven_ports::TagRef::new("rust/core@0.1.0", toven_ports::Oid::new(tag_commit));
        let plan_reader = FakeVcsReader::new().with_tags(vec![tag.clone()]);
        let readers = MemberVcsReaders::single(&plan_reader, BaselineSpec::explicit("main"));
        let apply_reader = FakeVcsReader::new()
            .with_rev_parse("head")
            .with_tags(vec![tag]);
        let writer = FakeVcsWriter::new().with_commit_oid("c1");
        let repos = MemberReleaseRepos::new(vec![MemberReleaseRepo::new(
            None,
            AbsPath::new("/repo").unwrap().as_path().to_path_buf(),
            &apply_reader,
            &writer,
        )]);
        let mut reporter = RecordingReporter::new();
        let stats = release_run(
            &request(),
            &document(),
            &providers,
            &readers,
            &repos,
            &BumpOverrides::new(),
            &mut reporter,
            &RecordingHookRunner::new(),
            VerbId::Publish,
            &ReleaseApplyOptions {
                no_push: false,
                publish: true,
                ..ReleaseApplyOptions::default()
            },
            &test_runner(),
        )
        .unwrap();
        (stats, writer.writes())
    }

    #[test]
    fn a_rerun_after_a_failed_publish_pushes_and_publishes_the_tagged_release() {
        let (stats, writes) = rerun_publish("head", Vec::new());

        assert!(stats.resumed);
        assert_eq!(stats.published_modules, 1);
        assert_eq!(
            writes,
            vec![toven_testkit::VcsWrite::Push {
                remote: "origin".to_string(),
                refspecs: vec!["refs/heads/main".into(), "refs/tags/rust/core@0.1.0".into()],
            }],
            "only the idempotent push of the existing tag"
        );
    }

    #[test]
    fn a_rerun_does_not_resume_a_release_tagged_on_another_commit() {
        let (stats, writes) = rerun_publish("older", Vec::new());

        assert_eq!(stats.published_modules, 0);
        assert!(writes.is_empty(), "{writes:?}");
    }

    #[test]
    fn a_resumed_apply_skips_git_mutation_and_reports_the_resume() {
        // The planned tag already exists and the version is already published:
        // APPLY resumes — no commit/tag/push — and the operator sees a resume
        // notice. `--no-push` keeps the real hosted-release phase out of this
        // unit test (its `gh` invocation is exercised at the phase level).
        let provider = provider_with_host_push_and_published(
            true,
            vec![rskit_version::semver::Version::new(0, 1, 0)],
        );
        let providers: Vec<&dyn Provider> = vec![&provider];
        let plan_reader = FakeVcsReader::new().with_changed_since(vec![ChangeRecord::new(
            "crates/core/src/lib.rs",
            ChangeStatus::Modified,
        )]);
        let readers = MemberVcsReaders::single(&plan_reader, BaselineSpec::explicit("main"));
        let apply_reader = FakeVcsReader::new()
            .with_rev_parse("deadbee")
            .with_tags(vec![toven_ports::TagRef::new(
                "rust/core@0.1.0",
                toven_ports::Oid::new("deadbee"),
            )]);
        let writer = FakeVcsWriter::new().with_commit_oid("c1");
        let repos = MemberReleaseRepos::new(vec![MemberReleaseRepo::new(
            None,
            AbsPath::new("/repo").unwrap().as_path().to_path_buf(),
            &apply_reader,
            &writer,
        )]);
        let mut reporter = RecordingReporter::new();

        let stats = release_run(
            &request(),
            &document(),
            &providers,
            &readers,
            &repos,
            &BumpOverrides::new(),
            &mut reporter,
            &RecordingHookRunner::new(),
            VerbId::Publish,
            &ReleaseApplyOptions {
                no_push: true,
                publish: true,
                ..ReleaseApplyOptions::default()
            },
            &test_runner(),
        )
        .unwrap();

        assert!(stats.resumed, "the run is marked resumed");
        assert_eq!(stats.tagged_modules, 0);
        assert_eq!(
            stats.published_modules, 0,
            "the version is already published"
        );
        assert!(
            writer.writes().is_empty(),
            "no commit/tag/push may happen on resume: {:?}",
            writer.writes()
        );
        assert!(
            reporter.events().iter().any(|event| matches!(
                event,
                toven_model::Event::Warning { message } if message.contains("already exist")
            )),
            "the operator sees a resume notice: {:?}",
            reporter.events()
        );
    }

    /// A rust `core` module released tag-only (so the unit test needs no
    /// forge/registry mutation). Hooks now live on the [`Document`], not the
    /// release config, so this only shapes the module.
    fn tag_only_core_provider() -> FakeProvider {
        let mut response = DiscoverResponse::new(eid());
        response.modules = vec![module("core")];
        let common = CommonEcosystemConfig {
            release: ReleaseConfig {
                push: Some(false),
                ..ReleaseConfig::default()
            },
            ..CommonEcosystemConfig::default()
        };
        let adapter = FakeConfiguredAdapter::new(eid())
            .with_response(response)
            .with_common(common)
            .with_release_target(FakeReleaseTarget::new());
        FakeProvider::new(eid()).with_adapter(adapter)
    }

    fn changed_core_readers(plan_reader: &FakeVcsReader) -> MemberVcsReaders<'_> {
        MemberVcsReaders::single(plan_reader, BaselineSpec::explicit("main"))
    }

    // A failing `pre` hook must abort the release before ANY mutation: no
    // commit, tag, or push may happen, so a maintainer's gate is honored.
    #[test]
    fn a_failing_pre_hook_aborts_the_release_before_any_mutation() {
        let provider = tag_only_core_provider();
        let providers: Vec<&dyn Provider> = vec![&provider];
        let plan_reader = FakeVcsReader::new().with_changed_since(vec![ChangeRecord::new(
            "crates/core/src/lib.rs",
            ChangeStatus::Modified,
        )]);
        let readers = changed_core_readers(&plan_reader);
        let apply_reader = FakeVcsReader::new();
        let writer = FakeVcsWriter::new().with_commit_oid("c1");
        let repos = MemberReleaseRepos::new(vec![MemberReleaseRepo::new(
            None,
            AbsPath::new("/repo").unwrap().as_path().to_path_buf(),
            &apply_reader,
            &writer,
        )]);
        let mut reporter = RecordingReporter::new();
        let hooks = RecordingHookRunner::failing_on("gate");

        let error = release_run(
            &request(),
            &document_with_hooks(&["gate"], &["notify"]),
            &providers,
            &readers,
            &repos,
            &BumpOverrides::new(),
            &mut reporter,
            &hooks,
            VerbId::Tag,
            &ReleaseApplyOptions::default(),
            &test_runner(),
        )
        .expect_err("a failing pre hook fails the release closed");

        assert!(error.to_string().contains("gate"), "{error}");
        assert_eq!(
            hooks.references(toven_ports::HookPhase::Before),
            vec!["gate".to_string()],
            "the before hook was attempted"
        );
        assert!(
            hooks.references(toven_ports::HookPhase::After).is_empty(),
            "no after hook runs once before aborts"
        );
        assert!(
            writer.writes().is_empty(),
            "no mutation may happen when a before hook fails: {:?}",
            writer.writes()
        );
    }

    // On a successful release, `before` hooks run before the mutation and
    // `after` hooks run after it — proving the configured task references
    // execute in the right order around the release.
    #[test]
    fn pre_hooks_run_before_the_mutation_and_post_hooks_after_success() {
        let provider = tag_only_core_provider();
        let providers: Vec<&dyn Provider> = vec![&provider];
        let plan_reader = FakeVcsReader::new().with_changed_since(vec![ChangeRecord::new(
            "crates/core/src/lib.rs",
            ChangeStatus::Modified,
        )]);
        let readers = changed_core_readers(&plan_reader);
        let apply_reader = FakeVcsReader::new();
        let writer = FakeVcsWriter::new().with_commit_oid("c1");
        let repos = MemberReleaseRepos::new(vec![MemberReleaseRepo::new(
            None,
            AbsPath::new("/repo").unwrap().as_path().to_path_buf(),
            &apply_reader,
            &writer,
        )]);
        let mut reporter = RecordingReporter::new();
        let hooks = RecordingHookRunner::new();

        let stats = release_run(
            &request(),
            &document_with_hooks(&["build"], &["notify"]),
            &providers,
            &readers,
            &repos,
            &BumpOverrides::new(),
            &mut reporter,
            &hooks,
            VerbId::Tag,
            &ReleaseApplyOptions::default(),
            &test_runner(),
        )
        .expect("the release runs");

        assert_eq!(stats.tagged_modules, 1, "the module is tagged (mutated)");
        let calls = hooks.calls();
        assert_eq!(
            calls,
            vec![
                toven_testkit::HookCall {
                    phase: toven_ports::HookPhase::Before,
                    reference: "build".to_string(),
                    version_map: None,
                },
                toven_testkit::HookCall {
                    phase: toven_ports::HookPhase::After,
                    reference: "notify".to_string(),
                    version_map: None,
                },
            ],
            "before runs, then the mutation, then after"
        );
    }
}

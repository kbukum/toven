//! Shared native release-adapter double: [`FakeReleaseTarget`].
//!
//! Release-engine tests configure canned version I/O, scripted publish
//! behaviour, and call recording here instead of standing up a real adapter. It
//! implements every per-phase contract ([`VersionSource`], [`TagGrammar`],
//! [`Packager`], [`ManifestMutator`], [`Publisher`], [`SbomProducer`]), so it is
//! a [`ReleaseAdapter`](toven_ports::ReleaseAdapter) the engine drives as one
//! native trait object. It is `Clone` so a
//! [`FakeConfiguredAdapter`](super::FakeConfiguredAdapter) can hand back a fresh
//! boxed adapter from `release_target` on each call.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use rskit_errors::{AppError, AppResult, ErrorCode};
use rskit_version::semver::Version;
use toven_model::{Module, ModuleRef, RepoPath};
use toven_ports::{
    Artifact, BaselineSourceConfig, ManifestMutator, Packager, PublishOutcome, Publisher,
    ReleaseCredentials, ReleaseDefaults, ReleaseDefaultsSource, ReleaseMutation, ReleaseTemplate,
    SbomProducer, TagGrammar, TagMode, TagScheme, VersionSource, Visibility,
};

/// A single call recorded by [`FakeReleaseTarget`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum ReleaseCall {
    /// `declared_version` was called for a module.
    DeclaredVersion(ModuleRef),
    /// `published_versions` was called for a module.
    PublishedVersions(ModuleRef),
    /// `tag_scheme` was called for a module.
    TagScheme {
        /// Module whose tag scheme was requested.
        module: ModuleRef,
        /// Configured tag format passed by the engine.
        tag_format: Option<String>,
    },
    /// `package` was called for a module.
    Package(ModuleRef),
    /// `apply_release` was called with a module mutation.
    ApplyRelease {
        /// Module being mutated.
        module: ModuleRef,
        /// Mutation passed to the target.
        mutation: ReleaseMutation,
    },
    /// `publish` was called for a module.
    Publish(ModuleRef),
    /// `finalize_release` was called once for the target, with the modules
    /// whose manifests were rewritten, in plan order.
    FinalizeRelease(Vec<ModuleRef>),
    /// `validate_publication` was called at plan time for a module.
    ValidatePublication {
        /// Module whose publication was validated.
        module: ModuleRef,
        /// Registry the module resolved to publish to.
        registry: String,
        /// Exposure the module resolved to publish with.
        visibility: Visibility,
    },
    /// `sbom` was called for a module, with the bounded output directory the
    /// engine passed.
    Sbom {
        /// Module the SBOM was requested for.
        module: ModuleRef,
        /// Output directory the tool invocation was bounded to.
        out_dir: String,
    },
}

/// A native release adapter with canned version I/O, scripted publish
/// behaviour, and call recording.
#[derive(Debug, Clone)]
pub struct FakeReleaseTarget {
    inner: Arc<Mutex<FakeReleaseState>>,
}

#[derive(Debug, Clone)]
struct FakeReleaseState {
    declared: Option<Version>,
    manifest_versions: BTreeMap<String, Version>,
    published: Vec<Version>,
    artifact_path: String,
    tag_scheme: Option<TagScheme>,
    outcomes: Vec<PublishOutcome>,
    publish_index: usize,
    fail_apply: Option<String>,
    written_paths: Option<Vec<RepoPath>>,
    finalized_paths: Vec<RepoPath>,
    fail_finalize: Option<String>,
    reject_publication: Option<String>,
    fail_package: Option<String>,
    fail_publish: Option<String>,
    fail_version_read: Option<String>,
    fail_published_read: Option<String>,
    sbom_artifact: Option<String>,
    fail_sbom: Option<String>,
    release_defaults: ReleaseDefaults,
    calls: Vec<ReleaseCall>,
    publish_token_envs: Vec<Option<String>>,
    publish_registries: Vec<Option<String>>,
    publish_visibilities: Vec<Visibility>,
}

impl Default for FakeReleaseTarget {
    fn default() -> Self {
        Self {
            inner: Arc::new(Mutex::new(FakeReleaseState {
                declared: Some(Version::new(0, 1, 0)),
                manifest_versions: BTreeMap::new(),
                published: Vec::new(),
                artifact_path: "dist/fake.pkg".to_string(),
                tag_scheme: None,
                outcomes: vec![PublishOutcome::Published],
                publish_index: 0,
                fail_apply: None,
                written_paths: None,
                finalized_paths: Vec::new(),
                fail_finalize: None,
                reject_publication: None,
                fail_package: None,
                fail_publish: None,
                fail_version_read: None,
                fail_published_read: None,
                sbom_artifact: Some("sbom/fake.cdx.json".to_string()),
                fail_sbom: None,
                release_defaults: ReleaseDefaults::new(
                    BaselineSourceConfig::RegistryUmbrella,
                    TagMode::Both,
                ),
                calls: Vec::new(),
                publish_token_envs: Vec::new(),
                publish_registries: Vec::new(),
                publish_visibilities: Vec::new(),
            })),
        }
    }
}

impl FakeReleaseTarget {
    /// Construct a target declaring `0.1.0` with nothing published.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Script the version [`VersionSource::version_in_manifest`] returns for
    /// exactly this manifest body; any other body has no version.
    #[must_use]
    pub fn with_manifest_version(self, manifest: impl Into<String>, version: Version) -> Self {
        self.state()
            .manifest_versions
            .insert(manifest.into(), version);
        self
    }

    /// Set the version read from the manifest.
    #[must_use]
    pub fn with_declared_version(self, version: Version) -> Self {
        self.state().declared = Some(version);
        self
    }

    /// Model a module with no released version (a never-released, tagless
    /// module), so `declared_version` reports `None`.
    #[must_use]
    pub fn with_no_declared_version(self) -> Self {
        self.state().declared = None;
        self
    }

    /// Set the release tag scheme returned by `tag_scheme`.
    #[must_use]
    pub fn with_tag_scheme(self, scheme: TagScheme) -> Self {
        self.state().tag_scheme = Some(scheme);
        self
    }

    /// Set the versions the registry reports as already published.
    #[must_use]
    pub fn with_published_versions(self, versions: Vec<Version>) -> Self {
        self.state().published = versions;
        self
    }

    /// Set the classified outcome returned by `publish`.
    #[must_use]
    pub fn with_publish_outcome(self, outcome: PublishOutcome) -> Self {
        self.state().outcomes = vec![outcome];
        self
    }

    /// Set the classified outcomes returned by consecutive `publish` calls.
    #[must_use]
    pub fn with_publish_outcomes(self, outcomes: Vec<PublishOutcome>) -> Self {
        let mut state = self.state();
        state.outcomes = if outcomes.is_empty() {
            vec![PublishOutcome::Published]
        } else {
            outcomes
        };
        state.publish_index = 0;
        drop(state);
        self
    }

    /// Make `apply_release` fail with a typed internal error.
    #[must_use]
    pub fn with_apply_failure(self, message: impl Into<String>) -> Self {
        self.state().fail_apply = Some(message.into());
        self
    }

    /// Script the repo-relative paths `apply_release` reports rewriting.
    ///
    /// By default a target reports rewriting the module's manifest (or its root
    /// when no manifest is set), so a release commits. Passing an empty set
    /// models a tag-only ecosystem (a Go version cut) that writes nothing, so
    /// the engine tags `HEAD` instead of committing.
    #[must_use]
    pub fn with_written_paths(self, paths: Vec<RepoPath>) -> Self {
        self.state().written_paths = Some(paths);
        self
    }

    /// Script the shared repo-relative paths `finalize_release` reports
    /// rewriting (a refreshed lockfile). Defaults to none.
    #[must_use]
    pub fn with_finalized_paths(self, paths: Vec<RepoPath>) -> Self {
        self.state().finalized_paths = paths;
        self
    }

    /// Make `finalize_release` fail with a typed internal error.
    #[must_use]
    pub fn with_finalize_failure(self, message: impl Into<String>) -> Self {
        self.state().fail_finalize = Some(message.into());
        self
    }

    /// Make `validate_publication` reject every registry publication with a
    /// typed `release.registry` error.
    #[must_use]
    pub fn with_publication_rejection(self, message: impl Into<String>) -> Self {
        self.state().reject_publication = Some(message.into());
        self
    }

    /// Make `package` fail with a typed internal error.
    #[must_use]
    pub fn with_package_failure(self, message: impl Into<String>) -> Self {
        self.state().fail_package = Some(message.into());
        self
    }

    /// Make `publish` fail with a typed internal error before returning
    /// outcomes.
    #[must_use]
    pub fn with_publish_failure(self, message: impl Into<String>) -> Self {
        self.state().fail_publish = Some(message.into());
        self
    }

    /// Set the SBOM artifact path `sbom` returns (relative to the output dir).
    #[must_use]
    pub fn with_sbom_artifact(self, path: impl Into<String>) -> Self {
        self.state().sbom_artifact = Some(path.into());
        self
    }

    /// Make `sbom` report the ecosystem as having no SBOM tooling (`Ok(None)`).
    #[must_use]
    pub fn with_sbom_unsupported(self) -> Self {
        self.state().sbom_artifact = None;
        self
    }

    /// Make `sbom` fail with a typed internal error (a tool failure).
    #[must_use]
    pub fn with_sbom_failure(self, message: impl Into<String>) -> Self {
        self.state().fail_sbom = Some(message.into());
        self
    }

    /// Override the adapter's declared default release model (baseline anchor and
    /// tag mode). Defaults to the registry-backed model
    /// ([`BaselineSourceConfig::RegistryUmbrella`] / [`TagMode::Both`]), so a
    /// test that leaves the `baseline`/`tag_mode` knobs unset resolves the same
    /// umbrella/registry-anchored default a Rust-style workspace uses; set it to
    /// model a per-module-tag ecosystem (Go) instead.
    #[must_use]
    pub fn with_release_defaults(self, defaults: ReleaseDefaults) -> Self {
        self.state().release_defaults = defaults;
        self
    }

    /// Make the version-read calls (`declared_version` and `published_versions`)
    /// fail with a typed internal error — e.g. to model a target that cannot
    /// resolve a version for a module that has never been released.
    #[must_use]
    pub fn with_version_read_failure(self, message: impl Into<String>) -> Self {
        self.state().fail_version_read = Some(message.into());
        self
    }

    /// Make **only** the registry read (`published_versions`) fail with a typed
    /// internal error, leaving `declared_version` intact — e.g. to model a
    /// transient registry (crates.io) outage while the local manifest still
    /// resolves, so change detection downgrades to the tag/umbrella anchor
    /// rather than aborting.
    #[must_use]
    pub fn with_published_read_failure(self, message: impl Into<String>) -> Self {
        self.state().fail_published_read = Some(message.into());
        self
    }

    /// Snapshot the recorded release calls in call order.
    #[must_use]
    pub fn calls(&self) -> Vec<ReleaseCall> {
        self.state().calls.clone()
    }

    /// Snapshot the `token_env` name each `publish` call received (via the
    /// [`ReleaseCredentials`] the engine threaded from the resolved release
    /// settings), in call order. `None` entries are ambient-credential publishes.
    #[must_use]
    pub fn publish_token_envs(&self) -> Vec<Option<String>> {
        self.state().publish_token_envs.clone()
    }

    /// Snapshot the configured registry name each `publish` call received (via
    /// the [`ReleaseCredentials`] the engine threaded from the resolved release
    /// settings), in call order. `None` entries publish to the toolchain's
    /// default registry.
    #[must_use]
    pub fn publish_registries(&self) -> Vec<Option<String>> {
        self.state().publish_registries.clone()
    }

    /// Snapshot the [`Visibility`] each `publish` call received, in call order —
    /// the exposure the engine threaded from the resolved release settings.
    #[must_use]
    pub fn publish_visibilities(&self) -> Vec<Visibility> {
        self.state().publish_visibilities.clone()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, FakeReleaseState> {
        self.inner.lock().expect("FakeReleaseTarget mutex poisoned")
    }

    fn record(&self, call: ReleaseCall) {
        self.state().calls.push(call);
    }
}

impl VersionSource for FakeReleaseTarget {
    fn declared_version(&self, module: &Module) -> AppResult<Option<Version>> {
        self.record(ReleaseCall::DeclaredVersion(module.id.clone()));
        let state = self.state();
        if let Some(message) = &state.fail_version_read {
            return Err(fake_error(message));
        }
        Ok(state.declared.clone())
    }

    fn published_versions(
        &self,
        module: &Module,
        _credentials: &ReleaseCredentials,
    ) -> AppResult<Vec<Version>> {
        self.record(ReleaseCall::PublishedVersions(module.id.clone()));
        let state = self.state();
        if let Some(message) = &state.fail_version_read {
            return Err(fake_error(message));
        }
        if let Some(message) = &state.fail_published_read {
            return Err(fake_error(message));
        }
        Ok(state.published.clone())
    }

    fn version_in_manifest(&self, manifest: &str) -> AppResult<Option<Version>> {
        Ok(self.state().manifest_versions.get(manifest).cloned())
    }
}

impl TagGrammar for FakeReleaseTarget {
    fn tag_scheme(&self, module: &Module, tag_format: Option<&str>) -> AppResult<TagScheme> {
        self.record(ReleaseCall::TagScheme {
            module: module.id.clone(),
            tag_format: tag_format.map(str::to_string),
        });
        let cached = self.state().tag_scheme.clone();
        if let Some(scheme) = cached {
            return Ok(scheme);
        }
        if let Some(format) = tag_format {
            return ReleaseTemplate::parse("release.tag_format", format)?.tag_scheme(module);
        }
        Ok(TagScheme::new(
            format!("{}/{}@", module.id.ecosystem.as_str(), module.id.name),
            "",
        ))
    }
}

impl ReleaseDefaultsSource for FakeReleaseTarget {
    fn release_defaults(&self) -> ReleaseDefaults {
        self.state().release_defaults
    }
}

impl Packager for FakeReleaseTarget {
    fn package(&self, module: &Module) -> AppResult<Artifact> {
        self.record(ReleaseCall::Package(module.id.clone()));
        let state = self.state();
        if let Some(message) = &state.fail_package {
            return Err(fake_error(message));
        }
        Ok(Artifact::new(&state.artifact_path))
    }
}

impl ManifestMutator for FakeReleaseTarget {
    fn apply_release(
        &self,
        module: &Module,
        mutation: &ReleaseMutation,
    ) -> AppResult<Vec<RepoPath>> {
        self.record(ReleaseCall::ApplyRelease {
            module: module.id.clone(),
            mutation: mutation.clone(),
        });
        let state = self.state();
        if let Some(message) = &state.fail_apply {
            return Err(fake_error(message));
        }
        // Default: report the module's manifest (falling back to its root) as
        // rewritten so a release commits; a test scripts an empty set to model a
        // tag-only ecosystem that writes nothing.
        Ok(state.written_paths.clone().unwrap_or_else(|| {
            vec![
                module
                    .manifest
                    .clone()
                    .unwrap_or_else(|| module.root.clone()),
            ]
        }))
    }

    fn finalize_release(&self, modules: &[&Module]) -> AppResult<Vec<RepoPath>> {
        self.record(ReleaseCall::FinalizeRelease(
            modules.iter().map(|module| module.id.clone()).collect(),
        ));
        let state = self.state();
        if let Some(message) = &state.fail_finalize {
            return Err(fake_error(message));
        }
        Ok(state.finalized_paths.clone())
    }
}

impl Publisher for FakeReleaseTarget {
    fn publish(
        &self,
        module: &Module,
        _artifact: &Artifact,
        credentials: &ReleaseCredentials,
        visibility: Visibility,
    ) -> AppResult<PublishOutcome> {
        self.record(ReleaseCall::Publish(module.id.clone()));
        let mut state = self.state();
        state
            .publish_token_envs
            .push(credentials.registry_token_env().map(str::to_string));
        state
            .publish_registries
            .push(credentials.registry().map(str::to_string));
        state.publish_visibilities.push(visibility);
        if let Some(message) = &state.fail_publish {
            return Err(fake_error(message));
        }
        let outcome = state
            .outcomes
            .get(state.publish_index)
            .or_else(|| state.outcomes.last())
            .cloned()
            .unwrap_or(PublishOutcome::Published);
        state.publish_index = state.publish_index.saturating_add(1);
        drop(state);
        Ok(outcome)
    }

    fn validate_publication(
        &self,
        module: &Module,
        registry: &str,
        visibility: Visibility,
    ) -> AppResult<()> {
        self.record(ReleaseCall::ValidatePublication {
            module: module.id.clone(),
            registry: registry.to_string(),
            visibility,
        });
        self.state()
            .reject_publication
            .as_ref()
            .map_or(Ok(()), |message| {
                Err(AppError::invalid_input("release.registry", message.clone()))
            })
    }
}

impl SbomProducer for FakeReleaseTarget {
    fn sbom(&self, module: &Module, out_dir: &Path) -> AppResult<Option<Artifact>> {
        self.record(ReleaseCall::Sbom {
            module: module.id.clone(),
            out_dir: out_dir.display().to_string(),
        });
        let state = self.state();
        if let Some(message) = &state.fail_sbom {
            return Err(fake_error(message));
        }
        let sbom_artifact = state.sbom_artifact.clone();
        drop(state);
        let Some(path) = sbom_artifact else {
            return Ok(None);
        };
        // Write a small deterministic CycloneDX document so callers that stage
        // the artifact to a declared asset path have a real file to copy.
        let artifact = out_dir.join(path);
        std::fs::write(&artifact, b"{\"bomFormat\":\"CycloneDX\"}\n").map_err(|error| {
            AppError::new(
                ErrorCode::Internal,
                format!("fake sbom cannot write '{}': {error}", artifact.display()),
            )
        })?;
        Ok(Some(Artifact::new(artifact)))
    }
}

fn fake_error(message: &str) -> AppError {
    AppError::new(ErrorCode::Internal, message.to_string())
}

#[cfg(test)]
mod tests {
    use rskit_version::semver::Version;
    use toven_model::{EcosystemId, Module, ModuleRef, RepoPath};
    use toven_ports::{
        Artifact, BaselineSourceConfig, PublishOutcome, Publisher, ReleaseCredentials,
        ReleaseDefaults, ReleaseDefaultsSource, TagMode, VersionSource, Visibility,
    };

    use super::FakeReleaseTarget;

    fn module() -> Module {
        Module::new(
            ModuleRef::new(EcosystemId::new("rust").expect("valid id"), "errors")
                .expect("valid ref"),
            RepoPath::new("crates/errors").expect("valid path"),
        )
    }

    #[test]
    fn release_defaults_default_to_the_registry_backed_model_and_are_overridable() {
        let target = FakeReleaseTarget::new();
        assert_eq!(
            target.release_defaults(),
            ReleaseDefaults::new(BaselineSourceConfig::RegistryUmbrella, TagMode::Both)
        );

        let go_like = target.with_release_defaults(ReleaseDefaults::new(
            BaselineSourceConfig::OwnTag,
            TagMode::PerModule,
        ));
        assert_eq!(
            go_like.release_defaults(),
            ReleaseDefaults::new(BaselineSourceConfig::OwnTag, TagMode::PerModule)
        );
    }

    #[test]
    fn release_target_returns_scripted_outcome() {
        let target = FakeReleaseTarget::new()
            .with_declared_version(Version::new(1, 2, 3))
            .with_publish_outcome(PublishOutcome::AlreadyPublished);
        let module = module();

        assert_eq!(
            target.declared_version(&module).expect("ok"),
            Some(Version::new(1, 2, 3))
        );
        assert_eq!(
            target
                .publish(
                    &module,
                    &Artifact::new("dist/x"),
                    &ReleaseCredentials::default(),
                    Visibility::Public,
                )
                .expect("ok"),
            PublishOutcome::AlreadyPublished
        );
    }
}

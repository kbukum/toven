use std::collections::BTreeMap;

use rskit_errors::{AppError, AppResult};
use toven_model::{Module, ModuleKey};
use toven_ports::{TagSigner, VcsReader, VcsWriter};

use crate::ReleasePlan;

use super::staging::{module_for, target_for};
use super::tagging::{entry_tag_selected, planned_tag_name, tag_message};

/// Pre-commit target preflight: every planned entry must resolve a release
/// target for its (member, ecosystem) pair. A member without a target fails
/// closed here, before any mutation, instead of being discovered mid-apply.
#[allow(clippy::redundant_pub_crate)]
pub(crate) fn preflight_targets(
    plan: &ReleasePlan,
    module_by_ref: &BTreeMap<ModuleKey, &Module>,
    targets: &crate::ReleaseTargets,
) -> AppResult<()> {
    for entry in &plan.entries {
        let module = module_for(module_by_ref, &entry.module)?;
        target_for(targets, module)?;
    }
    Ok(())
}

/// The pre-commit tag preflight verdict: whether a run is a fresh release or a
/// resume of an already-tagged one.
///
/// Release tags are immutable, so the planned tags that already exist classify
/// the run: none is a normal apply; tags at `HEAD` resume it (the manifest
/// mutation and commit already happened); anything else fails closed.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
#[allow(clippy::redundant_pub_crate)]
pub(crate) enum TagPreflight {
    /// No planned tag exists yet: apply the release normally.
    Fresh,
    /// The release is tagged at `HEAD`: skip the mutation and commit, and
    /// complete the missing tags, push, and publication.
    Resume,
}

/// Pre-commit tag preflight: every planned tag scheme and annotation must
/// resolve, and no two modules in the plan may render the same tag with
/// divergent annotations. The planned tags that already exist then classify the
/// run as [`Fresh`](TagPreflight::Fresh) (none exist),
/// [`Resume`](TagPreflight::Resume) (they are all at `HEAD`, and either none is
/// missing or cutting the missing ones needs no manifest mutation), or a
/// fail-closed conflict. Release tags are immutable: a tag on another commit is
/// never reused or moved.
#[allow(clippy::redundant_pub_crate)]
pub(crate) fn preflight_tags(
    plan: &ReleasePlan,
    module_by_ref: &BTreeMap<ModuleKey, &Module>,
    reader: &dyn VcsReader,
) -> AppResult<TagPreflight> {
    let existing: BTreeMap<String, toven_ports::Oid> = reader
        .list_tags(None)?
        .into_iter()
        .map(|tag| (tag.name, tag.target))
        .collect();
    let planned = planned_tag_annotations(plan, module_by_ref)?;
    if !planned.keys().any(|name| existing.contains_key(name)) {
        return Ok(TagPreflight::Fresh);
    }
    let mutates = plan.entries.iter().any(|entry| {
        entry.planned_version.is_some() && entry.planned_version != entry.current_version
    });
    classify_planned_tags(&planned, &existing, &reader.rev_parse("HEAD")?, mutates)
}

/// Verify every planned release tag already exists for a maintainer-owned
/// release and points at the checked-out `HEAD`, failing closed otherwise.
///
/// The planned tag name encodes the planned version (it is rendered from the
/// module's tag scheme over the planned version), so a tag with that exact name
/// existing on the remote is the tag the maintainer created for this version. A
/// missing tag means either the maintainer has not cut the Release yet or the
/// manifest version and the created tag diverge.
///
/// Existence alone is not enough: a maintainer-owned run packages and publishes
/// artifacts from the checked-out `HEAD`, so a tag that points at a *different*
/// commit than `HEAD` (e.g. CI checks out a branch tip while the maintainer tag
/// references an earlier commit) would attach artifacts built from a commit the
/// tag does not name — a divergent Release. Every required tag must therefore
/// resolve to the `HEAD` commit; a diverging tag fails closed just like an
/// absent one. In neither case does Toven create or move the tag itself.
#[allow(clippy::redundant_pub_crate)]
pub(crate) fn verify_maintainer_tags(
    plan: &ReleasePlan,
    module_by_ref: &BTreeMap<ModuleKey, &Module>,
    reader: &dyn VcsReader,
) -> AppResult<()> {
    let head = reader.rev_parse("HEAD")?;
    let existing = reader.list_tags(None)?;
    let target_by_name: BTreeMap<&str, &toven_ports::Oid> = existing
        .iter()
        .map(|tag| (tag.name.as_str(), &tag.target))
        .collect();
    let planned = planned_tag_annotations(plan, module_by_ref)?;
    let mut missing: Vec<&str> = Vec::new();
    let mut diverging: Vec<String> = Vec::new();
    for name in planned.keys().map(String::as_str) {
        match target_by_name.get(name) {
            None => missing.push(name),
            Some(target) if **target != head => {
                diverging.push(format!("{name} -> {}", target.as_str()));
            }
            Some(_) => {}
        }
    }
    if !missing.is_empty() {
        return Err(AppError::invalid_input(
            "release.entrypoint",
            format!(
                "maintainer-owned release requires the release tag(s) [{}] to already exist for \
                 the planned version, but they are absent; a maintainer must create the tag and \
                 hosted Release in the forge before Toven publishes against them — Toven never \
                 creates or moves a maintainer-owned tag",
                missing.join(", ")
            ),
        ));
    }
    if !diverging.is_empty() {
        return Err(AppError::invalid_input(
            "release.entrypoint",
            format!(
                "maintainer-owned release requires every release tag to point at the checked-out \
                 HEAD ({}), but [{}] reference other commits; Toven packages and publishes from \
                 HEAD, so it fails closed rather than attaching artifacts to a divergent tag — \
                 check out the maintainer's tagged commit before publishing",
                head.as_str(),
                diverging.join(", ")
            ),
        ));
    }
    Ok(())
}

/// Resolve every distinct planned tag with the annotation the first
/// contributing module renders, validating that modules sharing one tag agree
/// on its annotation.
///
/// A single-version workspace collapses many modules onto one shared tag
/// (`tag_format = "v{version}"`): that is one release train, tagged once, not a
/// per-module collision. Modules sharing a tag must agree on its annotation,
/// mirroring the hosted-release phase's shared-tag merge.
pub(super) fn planned_tag_annotations(
    plan: &ReleasePlan,
    module_by_ref: &BTreeMap<ModuleKey, &Module>,
) -> AppResult<BTreeMap<String, Option<String>>> {
    let mut planned: BTreeMap<String, Option<String>> = BTreeMap::new();
    for entry in &plan.entries {
        let Some(version) = &entry.planned_version else {
            continue;
        };
        if !entry_tag_selected(entry) {
            continue;
        }
        let module = module_for(module_by_ref, &entry.module)?;
        let annotation = tag_message(entry, module, version)?;
        let name = planned_tag_name(entry)?;
        if let Some(existing_annotation) = planned.get(name) {
            if existing_annotation != &annotation {
                return Err(AppError::invalid_input(
                    "release.tags",
                    format!(
                        "modules sharing release tag '{name}' disagree on the tag annotation; \
                         module '{}' renders a different tag_message — give the shared tag one \
                         annotation or a distinct tag_format",
                        entry.module
                    ),
                ));
            }
            continue;
        }
        planned.insert(name.to_string(), annotation);
    }
    Ok(planned)
}

/// Classify the planned tags against the tags that already exist, at least one
/// of which is planned.
fn classify_planned_tags(
    planned: &BTreeMap<String, Option<String>>,
    existing: &BTreeMap<String, toven_ports::Oid>,
    head: &toven_ports::Oid,
    mutates: bool,
) -> AppResult<TagPreflight> {
    let mut present = Vec::new();
    let mut elsewhere = Vec::new();
    let mut missing = Vec::new();
    for name in planned.keys() {
        match existing.get(name) {
            None => missing.push(name.as_str()),
            Some(target) if target != head => elsewhere.push(name.as_str()),
            Some(_) => present.push(name.as_str()),
        }
    }
    if !elsewhere.is_empty() {
        return Err(AppError::invalid_input(
            "release.tags",
            format!(
                "release tags [{}] already exist on commits other than HEAD; release tags are \
                 immutable — check out the tagged commit to finish that release, or forward-fix \
                 with a new version",
                elsewhere.join(", ")
            ),
        ));
    }
    if missing.is_empty() || !mutates {
        return Ok(TagPreflight::Resume);
    }
    Err(AppError::invalid_input(
        "release.tags",
        format!(
            "a partial release tag set already exists: [{}] are present but [{}] are not; \
             release tags are immutable, so this interrupted or divergent release must be \
             forward-fixed with a new version rather than reusing or moving a tag",
            present.join(", "),
            missing.join(", ")
        ),
    ))
}

/// Preflight every distinct planned signed tag before manifest mutation.
///
/// Modules may collapse onto one shared tag, so signer settings must agree for
/// that tag. The writer then validates local signer requirements (including an
/// inherited `user.signingkey`) before the release crosses the commit boundary.
#[allow(clippy::redundant_pub_crate)]
pub(crate) fn preflight_tag_signers(plan: &ReleasePlan, writer: &dyn VcsWriter) -> AppResult<()> {
    let mut planned: BTreeMap<String, Option<TagSigner>> = BTreeMap::new();
    for entry in &plan.entries {
        if entry.planned_version.is_none() {
            continue;
        }
        if !entry_tag_selected(entry) {
            continue;
        }
        let name = planned_tag_name(entry)?;
        let signer = entry.signer.clone();
        if let Some(existing) = planned.get(name) {
            if existing != &signer {
                return Err(AppError::invalid_input(
                    "release.sign_tags",
                    format!(
                        "modules sharing release tag '{name}' disagree on tag signing settings; \
                         give the shared tag one signer or a distinct tag_format"
                    ),
                ));
            }
            continue;
        }
        if let Some(signer) = &signer {
            writer.preflight_tag_signer(signer)?;
        }
        planned.insert(name.to_string(), signer);
    }
    Ok(())
}

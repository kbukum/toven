//! The work left by an interrupted release of `HEAD`.
//!
//! A release tags before it pushes and publishes. Once the tag exists, change
//! detection anchors on it and no longer plans the module, so a failed push,
//! publish, or hosted release would never be retried. That work is derived
//! instead from the declared versions already tagged at `HEAD`; the apply then
//! resumes them, where pushing and publishing what is already there is a no-op.

use std::collections::{BTreeMap, BTreeSet};

use rskit_errors::AppResult;
use toven_core::federation::member_repo::MemberReleaseRepos;
use toven_core::plan::PlanContext;
use toven_model::{Module, ModuleKey};
use toven_ports::BumpLevel;
use toven_semver::latest_matching;
use toven_version::{
    BumpConfig, BumpEntry, BumpPlanner, BumpReason, BumpSource, CutIntent, changelog,
};

use super::targets::resolve_release_settings;
use crate::model::tag;
use crate::versioning::bump;
use crate::{
    BumpOverrides, ChangelogEntry, ReleaseBaseline, ReleaseEntry, ReleasePlan, ReleaseTargets,
    ResolvedReleaseSettings,
};

/// Add to `plan` every releasable module whose declared version is already
/// tagged at `HEAD`.
///
/// A plan that cuts a new version is a new release, not a resume, and is left
/// untouched.
///
/// # Errors
/// Propagates settings, version, registry, tag, or history read failures.
pub(crate) fn add_interrupted(
    context: &PlanContext,
    overrides: &BumpOverrides,
    targets: &ReleaseTargets,
    repos: &MemberReleaseRepos<'_>,
    plan: &mut ReleasePlan,
) -> AppResult<()> {
    let cuts_new_version = plan.entries.iter().any(|entry| {
        entry.planned_version.is_some() && entry.planned_version != entry.current_version
    });
    if cuts_new_version {
        return Ok(());
    }
    let settings = resolve_release_settings(context, targets)?;
    let planned: BTreeSet<ModuleKey> = plan.entries.iter().map(|e| e.module.clone()).collect();

    let branches = BTreeMap::new();
    let config = BumpConfig {
        graph: &context.graph,
        branches: &branches,
        policy: plan.policy,
        overrides,
        intent: CutIntent::Verify,
    };
    let modules = context
        .federation
        .modules
        .iter()
        .filter(|module| settings.contains_key(&module.key()))
        .map(Module::key);
    let order = BumpPlanner::new(modules, &config)?.modules().to_vec();

    let mut found = Vec::new();
    for (rank, key) in order.iter().enumerate() {
        if planned.contains(key) {
            continue;
        }
        let (Some(module), Some(resolved)) = (context.graph.module(key), settings.get(key)) else {
            continue;
        };
        if let Some(candidate) = candidate(module, resolved, overrides, targets, repos, rank)? {
            found.push(candidate);
        }
    }
    // A module whose own tag the tag mode skips resumes with its train's
    // umbrella tag.
    let trains: BTreeSet<_> = found
        .iter()
        .filter(|c| c.tagged && settings.get(&c.bump.module).is_some_and(|r| r.umbrella))
        .map(|c| {
            (
                c.bump.module.member.clone(),
                c.bump.module.module.ecosystem.clone(),
            )
        })
        .collect();
    found.retain(|c| {
        c.tagged
            || (c.bump.publish_needed
                && trains.contains(&(
                    c.bump.module.member.clone(),
                    c.bump.module.module.ecosystem.clone(),
                )))
    });

    let changelogs: BTreeMap<ModuleKey, ChangelogEntry> = found
        .iter()
        .map(|c| (c.bump.module.clone(), c.changelog.clone()))
        .collect();
    let module_by_ref = context
        .federation
        .modules
        .iter()
        .map(|module| (module.key(), module))
        .collect::<BTreeMap<_, _>>();
    let changed = BTreeSet::new();
    let baselines = BTreeMap::new();
    let inputs = bump::BumpInputs {
        #[cfg(test)]
        graph: &context.graph,
        modules: &context.federation.modules,
        changed: &changed,
        baselines: &baselines,
        changelogs: &changelogs,
        settings: &settings,
        targets,
        #[cfg(test)]
        branches: &branches,
        #[cfg(test)]
        policy: plan.policy,
        overrides,
        #[cfg(test)]
        intent: CutIntent::Verify,
    };
    for candidate in found {
        let entry: ReleaseEntry = bump::assemble_entry(&inputs, &module_by_ref, &candidate.bump)?;
        plan.entries.push(entry);
    }
    plan.entries.sort_by_key(|entry| entry.topo_rank);
    Ok(())
}

/// A module that may have unfinished release work at `HEAD`.
struct Candidate {
    bump: BumpEntry,
    /// Whether the module's own release tag is at `HEAD`.
    tagged: bool,
    changelog: ChangelogEntry,
}

/// Gather `module`'s declared version and, when it may have work left, the
/// entry that would resume it.
fn candidate(
    module: &Module,
    resolved: &ResolvedReleaseSettings,
    overrides: &BumpOverrides,
    targets: &ReleaseTargets,
    repos: &MemberReleaseRepos<'_>,
    rank: usize,
) -> AppResult<Option<Candidate>> {
    if !resolved.publication.releases() || resolved.entrypoint.is_maintainer_owned() {
        return Ok(None);
    }
    let Some(target) = targets.get(&(module.member.clone(), module.id.ecosystem.clone())) else {
        return Ok(None);
    };
    let Some(reader) = repos.reader_for(module.member.as_ref()) else {
        return Ok(None);
    };
    let Some(current) = target.declared_version(module)? else {
        return Ok(None);
    };
    let scheme = target.tag_scheme(module, resolved.tag_format.as_deref())?;
    let name = tag::format(&scheme, &current);
    let tags = reader.list_tags(None)?;
    let head = reader.rev_parse("HEAD")?;
    let selected = resolved.tag_mode.is_none_or(|mode| {
        if resolved.umbrella {
            mode.creates_umbrella_tag()
        } else {
            mode.creates_per_module_tags()
        }
    });
    let tagged = selected
        && tags
            .iter()
            .any(|tag| tag.name == name && tag.target == head);
    let offline = overrides.offline() || resolved.offline;
    let publish_needed = resolved.publication.publishes_to_registry()
        && !offline
        && !target
            .published_versions(module, &resolved.registry_credentials())?
            .contains(&current);
    if !tagged && (selected || !publish_needed) {
        return Ok(None);
    }

    let earlier: Vec<_> = tags
        .iter()
        .filter(|tag| tag.name != name)
        .cloned()
        .collect();
    let previous = latest_matching(&scheme, &earlier).map(|(_, tag)| tag.name);
    let commits = reader.commits_since(previous.as_deref(), Some(module.root.as_path()))?;
    Ok(Some(Candidate {
        changelog: changelog::entry(module, &commits, previous.is_none()),
        tagged,
        bump: BumpEntry {
            module: module.key(),
            current_version: Some(current.clone()),
            planned_version: Some(current),
            level: BumpLevel::Patch,
            reason: BumpReason::Manifest,
            winning_input: BumpSource::Manifest,
            cascade_origin: None,
            prerelease_channel: None,
            up_to_date: !publish_needed,
            publish_needed,
            dep_floor_updates: BTreeMap::new(),
            topo_rank: rank,
            baseline: ReleaseBaseline::initial(module.key()),
        },
    }))
}

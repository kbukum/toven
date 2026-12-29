//! Trust in the programs repository configuration picks for planning.
//!
//! Planning spawns out-of-process drivers and toolchain probes. A repository
//! can name those programs, so reading an untrusted repository would run its
//! code. Such choices are refused unless the user trusts the configuration.
//! Drivers found on `PATH` and probes of `PATH` programs with a version flag
//! stay allowed: the user, not the repository, picks them.

use std::collections::BTreeSet;

use rskit_errors::{AppError, AppResult};
use rskit_fs::safe_join;
use toven_model::{AbsPath, EcosystemId};

use crate::config::{CanonicalRegistry, Document, load};

/// Arguments that only make a program report its version.
const VERSION_FLAGS: [&str; 3] = ["--version", "-V", "-version"];

/// Fail when the umbrella `document`, or a member it declares, picks a program
/// Toven would run while planning.
///
/// Members whose config is absent are left for composition to report.
///
/// # Errors
/// Returns a typed invalid-input error naming every such key, or propagates a
/// member config load failure.
pub fn require_trusted_programs(
    project_root: &AbsPath,
    document: &Document,
    loaded: &BTreeSet<EcosystemId>,
    canonical: &CanonicalRegistry,
) -> AppResult<()> {
    let mut picked = program_choices(document);
    for member in &document.members {
        let config = safe_join(project_root.as_path(), &member.root)
            .map_err(|error| {
                AppError::invalid_input("members.root", error.to_string()).with_cause(error)
            })?
            .join("toven.toml");
        if !config.is_file() {
            continue;
        }
        let member_document = load(&config, loaded, canonical)?.document;
        picked.extend(
            program_choices(&member_document)
                .into_iter()
                .map(|key| format!("{key} (member '{}')", member.name)),
        );
    }
    if picked.is_empty() {
        return Ok(());
    }
    Err(AppError::invalid_input(
        "toven.toml",
        format!(
            "the configuration picks programs Toven would run while planning: {}; review them, then pass --trust-config to allow it",
            picked.join(", ")
        ),
    ))
}

/// The config keys in `document` that name a program planning would run.
fn program_choices(document: &Document) -> Vec<String> {
    let mut picked = Vec::new();
    for (id, raw) in &document.ecosystems {
        if raw.get("driver").is_some() {
            picked.push(format!("ecosystems.{id}.driver"));
        }
        if raw.get("toolchain").is_some_and(picks_a_probe) {
            picked.push(format!("ecosystems.{id}.toolchain"));
        }
    }
    for (id, pin) in &document.toven.drivers {
        if pin.is_string() || pin.get("path").is_some() {
            picked.push(format!("toven.drivers.{id}"));
        }
    }
    picked
}

/// Whether a `toolchain` table runs more than a `PATH` program's version flag.
fn picks_a_probe(toolchain: &rskit_config::RawValue) -> bool {
    let Some(program) = toolchain.get("program") else {
        return false;
    };
    let bare_name = program
        .as_str()
        .is_some_and(|program| !program.contains(['/', '\\']));
    let version_only = match toolchain.get("args").map(|args| args.as_array()) {
        None => true,
        Some(Some(args)) => {
            args.is_empty()
                || (args.len() == 1
                    && args[0]
                        .as_str()
                        .is_some_and(|arg| VERSION_FLAGS.contains(&arg)))
        }
        Some(None) => false,
    };
    !(bare_name && version_only)
}

#[cfg(test)]
mod tests {
    use super::picks_a_probe;

    #[test]
    fn only_a_path_program_version_flag_is_trusted() {
        for (toolchain, picked) in [
            (r#"{"label": "x"}"#, false),
            (r#"{"program": "npm", "args": ["--version"]}"#, false),
            (r#"{"program": "npm"}"#, false),
            (r#"{"program": "./probe.sh"}"#, true),
            (r#"{"program": "/bin/sh"}"#, true),
            (r#"{"program": "sh", "args": ["-c", "id"]}"#, true),
            (r#"{"program": "python", "args": ["version"]}"#, true),
            (r#"{"program": "npm", "args": "--version"}"#, true),
            (r#"{"program": 1}"#, true),
        ] {
            let value = serde_json::from_str(toolchain).expect("json");
            assert_eq!(picks_a_probe(&value), picked, "{toolchain}");
        }
    }
}

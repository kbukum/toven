//! Blast-radius and resource-group annotations layered onto discovered units.
//!
//! These are cargo-specific defaults the planner reads back through the typed
//! [`Module::resource_group`], [`Workspace::blast_radius`], and
//! [`Workspace::cache_inputs`] fields: every member of a Cargo workspace shares
//! one `Cargo.lock` (a blast-radius input) and one `target/` directory (a
//! serialization resource), so they are grouped by workspace root.

use std::path::Path;

use rskit_errors::AppResult;
use toven_model::{Module, RepoPath, Workspace};

/// The lockfile every member of a Cargo workspace shares.
const LOCKFILE: &str = "Cargo.lock";

/// Toolchain and lint settings cargo tools read from a workspace root or any
/// directory above it.
const INHERITED_SETTINGS: [&str; 8] = [
    ".cargo/config.toml",
    ".cargo/config",
    "rust-toolchain.toml",
    "rust-toolchain",
    "clippy.toml",
    ".clippy.toml",
    "rustfmt.toml",
    ".rustfmt.toml",
];

/// Stamp the default resource group (`cargo:<workspace-root>`) on a module so
/// the executor serializes cargo invocations that contend on one `target/` dir.
pub(crate) fn annotate_module(module: &mut Module, workspace_root: &RepoPath) {
    module.resource_group = Some(resource_group(workspace_root));
}

/// Stamp the workspace-wide blast-radius globs (the shared `Cargo.lock`) so a
/// lockfile change invalidates every member of the workspace, and the files
/// outside the crates that every build reads (the workspace manifest and tool
/// settings) as cache inputs.
pub(crate) fn annotate_workspace(
    workspace: &mut Workspace,
    workspace_root: &RepoPath,
) -> AppResult<()> {
    workspace.blast_radius = vec![lockfile_glob(workspace_root)];
    let mut inputs = vec![workspace_root.as_path().join("Cargo.toml")];
    for dir in workspace_root
        .as_path()
        .ancestors()
        .filter(|dir| !dir.as_os_str().is_empty() && *dir != Path::new("."))
        .chain([Path::new("")])
    {
        inputs.extend(INHERITED_SETTINGS.iter().map(|file| dir.join(file)));
    }
    workspace.cache_inputs = inputs
        .into_iter()
        .map(|path| RepoPath::new(path.strip_prefix(".").unwrap_or(&path)))
        .collect::<AppResult<_>>()?;
    Ok(())
}

/// The `cargo:<workspace-root>` resource-group label.
fn resource_group(workspace_root: &RepoPath) -> String {
    format!("cargo:{}", workspace_root.as_path().display())
}

/// The repo-relative `Cargo.lock` glob for a workspace root.
fn lockfile_glob(workspace_root: &RepoPath) -> String {
    let label = workspace_root.as_path().display().to_string();
    if label == "." {
        LOCKFILE.to_string()
    } else {
        format!("{label}/{LOCKFILE}")
    }
}

#[cfg(test)]
mod tests {
    use toven_model::EcosystemId;
    use toven_model::{Module, ModuleRef, RepoPath, ToolchainTag, Workspace, WorkspaceId};

    use super::{annotate_module, annotate_workspace};

    fn module() -> Module {
        let id = ModuleRef::new(EcosystemId::new("rust").unwrap(), "app").unwrap();
        Module::new(id, RepoPath::new("crates/app").unwrap())
    }

    #[test]
    fn module_gets_workspace_scoped_resource_group() {
        let mut m = module();
        annotate_module(&mut m, &RepoPath::new(".").unwrap());
        assert_eq!(m.resource_group.as_deref(), Some("cargo:."));
    }

    #[test]
    fn workspace_gets_lockfile_blast_radius() {
        let mut ws = Workspace::new(
            WorkspaceId::new("rust").unwrap(),
            RepoPath::new(".").unwrap(),
            ToolchainTag::new("cargo"),
        );
        annotate_workspace(&mut ws, &RepoPath::new(".").unwrap()).unwrap();
        assert_eq!(ws.blast_radius, vec!["Cargo.lock".to_string()]);
    }

    #[test]
    fn workspace_inputs_cover_the_manifest_and_inherited_settings() {
        let mut ws = Workspace::new(
            WorkspaceId::new("rust:tools").unwrap(),
            RepoPath::new("tools").unwrap(),
            ToolchainTag::new("cargo"),
        );
        annotate_workspace(&mut ws, &RepoPath::new("tools").unwrap()).unwrap();
        for input in [
            "tools/Cargo.toml",
            "tools/.cargo/config.toml",
            "rust-toolchain.toml",
            "clippy.toml",
        ] {
            assert!(
                ws.cache_inputs.contains(&RepoPath::new(input).unwrap()),
                "{input}: {:?}",
                ws.cache_inputs
            );
        }
        assert!(
            !ws.cache_inputs
                .contains(&RepoPath::new("Cargo.toml").unwrap())
        );
    }

    #[test]
    fn nested_workspace_lockfile_is_prefixed() {
        let mut ws = Workspace::new(
            WorkspaceId::new("rust:contrib").unwrap(),
            RepoPath::new("contrib").unwrap(),
            ToolchainTag::new("cargo"),
        );
        annotate_workspace(&mut ws, &RepoPath::new("contrib").unwrap()).unwrap();
        assert_eq!(ws.blast_radius, vec!["contrib/Cargo.lock".to_string()]);
    }
}

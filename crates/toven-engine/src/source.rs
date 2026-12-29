//! The filesystem-backed content-digest adapter.
//!
//! Hashing is a filesystem side effect, so the planner injects the
//! [`SourceDigest`] port and this consuming crate owns the production
//! [`FsSourceDigest`], which walks the project tree with bounded reads.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rskit_errors::{AppError, AppResult, ErrorCode};
use rskit_fs::sync_io::tree::{IgnoreWalkOptions, WalkControl, walk_tree_ignoring};
use rskit_fs::{safe_join, sync_io::file};
use rskit_git::{EntryKind, Repository, TreeReader};
use rskit_util::hash::ContentHasher;
use toven_model::{AbsPath, Module, RepoPath};
use toven_ports::SourceDigest;

/// Per-file read cap (16 MiB): large enough for any source/lock file, bounded
/// so a pathological file cannot exhaust memory.
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// Cap on the number of files hashed under a single module root, bounding the
/// walk against a runaway tree.
const MAX_FILES: usize = 100_000;

/// Content-hashing walk policy: honour `.gitignore`/`.ignore` rules so build
/// output (`target/`, generated dirs) never enters the digest, but keep hidden
/// configuration (`.cargo/config.toml`, `.gitignore`) because it is source that
/// affects builds. `.git` and gitignored artifacts are always excluded.
const HASH_WALK: IgnoreWalkOptions = IgnoreWalkOptions {
    respect_gitignore: true,
    skip_hidden: false,
    follow_symlinks: false,
};

/// Output-hashing walk policy: declared outputs are usually git-ignored build
/// artifacts (`dist/`), so ignore rules do not apply inside them.
const OUTPUT_WALK: IgnoreWalkOptions = IgnoreWalkOptions {
    respect_gitignore: false,
    skip_hidden: false,
    follow_symlinks: false,
};

/// The production [`SourceDigest`]: a BLAKE3 content hash (via
/// `rskit_util::hash`) over the on-disk project tree.
///
/// Rooted at the absolute project root; module roots and shared-input paths are
/// joined under it with traversal-safe [`safe_join`].
#[derive(Debug, Clone)]
pub struct FsSourceDigest {
    project_root: PathBuf,
}

impl FsSourceDigest {
    /// Construct a digest rooted at `project_root`.
    #[must_use]
    pub fn new(project_root: &AbsPath) -> Self {
        Self {
            project_root: project_root.as_path().to_path_buf(),
        }
    }

    /// Read one file's bounded contents and fold it into `hasher` as a framed
    /// `content` field.
    fn hash_file_into(absolute: &Path, hasher: &mut ContentHasher) -> AppResult<()> {
        let bytes = file::read_bounded(absolute, MAX_FILE_BYTES).map_err(|error| {
            // Only the size-cap breach gets the "likely a build artifact" hint; any other
            // IO failure (missing file, permission denied, …) keeps its own accurate
            // message and cause.
            if file::is_file_too_large_error(&error) {
                AppError::invalid_input(
                    "source_file",
                    format!(
                        "file '{}' exceeds the {MAX_FILE_BYTES}-byte source-digest cap; \
                         this is usually a build artifact that should be git-ignored \
                         (e.g. under 'target/') rather than tracked source",
                        absolute.display()
                    ),
                )
                .with_cause(error)
            } else {
                error
            }
        })?;
        hasher.update_framed(b"content", &bytes);
        Ok(())
    }

    /// Hash a directory subtree as a stable, order-independent identity,
    /// leaving out every `excluded` root-relative subtree.
    fn hash_tree(root: &Path, excluded: &[RepoPath]) -> AppResult<String> {
        // Collect files relative to the root, sorted for a stable identity independent
        // of directory-iteration order.
        let mut files = collect_files(root, HASH_WALK, excluded)?;
        // A committed file is source even when an ignore rule matches it.
        for relative in committed_files(root)? {
            let absolute = root.join(&relative);
            if !is_excluded(&relative, excluded)
                && std::fs::symlink_metadata(&absolute).is_ok_and(|meta| meta.is_file())
            {
                files.insert(relative, absolute);
            }
        }

        let mut hasher = ContentHasher::new();
        for (relative, absolute) in &files {
            hasher.update_framed(b"path", relative.to_string_lossy().as_bytes());
            Self::hash_file_into(absolute, &mut hasher)?;
        }
        Ok(hasher.finalize_hex())
    }
}

impl FsSourceDigest {
    /// Hash one project-relative external root: a directory subtree or a
    /// single file (for example a packed package tarball). It may sit outside
    /// the project on purpose (discovery recorded it from the module's own
    /// build config), so it is resolved and must exist rather than confined.
    fn external_tree(&self, module: &Module, external: &str) -> AppResult<String> {
        let root = rskit_fs::path::canonicalize(&self.project_root.join(external))?;
        if root.is_dir() {
            return Self::hash_tree(&root, &[]);
        }
        if !file::exists(&root)? {
            return Err(AppError::new(
                ErrorCode::NotFound,
                format!(
                    "module '{}' external root '{external}' is not a file or directory",
                    module.id
                ),
            ));
        }
        let mut hasher = ContentHasher::new();
        Self::hash_file_into(&root, &mut hasher)?;
        Ok(hasher.finalize_hex())
    }
}

impl SourceDigest for FsSourceDigest {
    fn module(&self, module: &Module) -> AppResult<String> {
        let root = safe_join(&self.project_root, module.root.as_path()).map_err(|error| {
            AppError::invalid_input("module.root", error.to_string()).with_cause(error)
        })?;
        if !root.is_dir() {
            return Err(AppError::new(
                rskit_errors::ErrorCode::NotFound,
                format!(
                    "module '{}' root '{}' is not a directory; a vanished or invalid module tree cannot be cached",
                    module.id,
                    module.root.as_path().display()
                ),
            ));
        }
        let tree = Self::hash_tree(&root, &module.excluded_subtrees)?;
        if module.external_roots.is_empty() {
            return Ok(tree);
        }
        let mut hasher = ContentHasher::new();
        hasher.update_framed(b"module", tree.as_bytes());
        for external in &module.external_roots {
            hasher.update_framed(b"external", external.as_bytes());
            hasher.update_framed(b"tree", self.external_tree(module, external)?.as_bytes());
        }
        Ok(hasher.finalize_hex())
    }

    fn path(&self, repo_relative: &Path) -> AppResult<String> {
        let absolute = safe_join(&self.project_root, repo_relative).map_err(|error| {
            AppError::invalid_input("shared_inputs", error.to_string()).with_cause(error)
        })?;
        // A shared input may be a file or a directory; `file::exists` is true only for
        // regular files, so directories are detected separately and hashed as a
        // subtree, matching the documented file-or-directory shape.
        if absolute.is_dir() {
            return Self::hash_tree(&absolute, &[]);
        }
        if !file::exists(&absolute)? {
            return Ok(empty_digest());
        }
        let mut hasher = ContentHasher::new();
        Self::hash_file_into(&absolute, &mut hasher)?;
        Ok(hasher.finalize_hex())
    }
}

/// Fingerprint a unit's declared outputs under `project_root`.
///
/// Each output is a repo-relative file or directory; a directory covers every
/// file under it, ignore rules included. The fingerprint folds each file's
/// path, size, and modification time rather than its bytes: it is checked on
/// every plan, must stay cheap for large bundles, and only needs to notice that
/// an output was deleted or rebuilt since the run that recorded it.
///
/// Returns `None` when any output is missing, since a cache record is only
/// valid while every output exists. An empty list fingerprints to the stable
/// empty identity.
///
/// # Errors
/// Propagates a traversal-unsafe path or an output read failure.
pub fn outputs_fingerprint(project_root: &Path, outputs: &[RepoPath]) -> AppResult<Option<String>> {
    let mut hasher = ContentHasher::new();
    for output in outputs {
        let absolute = safe_join(project_root, output.as_path()).map_err(|error| {
            AppError::invalid_input("outputs", error.to_string()).with_cause(error)
        })?;
        hasher.update_framed(b"output", output.as_path().to_string_lossy().as_bytes());
        if absolute.is_dir() {
            for (relative, path) in collect_files(&absolute, OUTPUT_WALK, &[])? {
                hasher.update_framed(b"path", relative.to_string_lossy().as_bytes());
                stamp_into(&path, &mut hasher)?;
            }
        } else if file::exists(&absolute)? {
            stamp_into(&absolute, &mut hasher)?;
        } else {
            return Ok(None);
        }
    }
    Ok(Some(hasher.finalize_hex()))
}

/// Fold one file's size and modification time into `hasher`.
fn stamp_into(path: &Path, hasher: &mut ContentHasher) -> AppResult<()> {
    let meta = file::metadata(path)?;
    hasher.update_framed(b"len", &meta.len.to_le_bytes());
    let modified = meta
        .modified
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_nanos());
    hasher.update_framed(b"modified", &modified.to_le_bytes());
    Ok(())
}

/// The stable identity of absent content.
fn empty_digest() -> String {
    ContentHasher::new().finalize_hex()
}

/// The files committed at `HEAD` under `root`, relative to it; none when
/// `root` is not in a Git work tree or `HEAD` does not contain it.
fn committed_files(root: &Path) -> AppResult<Vec<PathBuf>> {
    let Ok(repo) = rskit_git::discover(root) else {
        return Ok(Vec::new());
    };
    let work_tree = rskit_fs::path::canonicalize(repo.root())?;
    let Ok(prefix) = rskit_fs::path::canonicalize(root)?
        .strip_prefix(&work_tree)
        .map(Path::to_path_buf)
    else {
        return Ok(Vec::new());
    };
    let prefix = prefix.to_str().ok_or_else(|| {
        AppError::invalid_input("path", format!("non-UTF-8 path '{}'", prefix.display()))
    })?;
    if repo.resolve_ref(&format!("HEAD:{prefix}")).is_err() {
        return Ok(Vec::new());
    }

    let mut files = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(dir) = pending.pop() {
        let tree_path = Path::new(prefix).join(&dir);
        let tree_path = tree_path.to_string_lossy();
        for entry in repo.list_entries("HEAD", tree_path.trim_end_matches('/'))? {
            let path = dir.join(&entry.name);
            match entry.kind {
                EntryKind::Tree => pending.push(path),
                EntryKind::Blob => files.push(path),
                // Submodules are their own work trees.
                _ => {}
            }
            if files.len() > MAX_FILES {
                return Err(AppError::new(
                    ErrorCode::Internal,
                    format!(
                        "source tree under '{}' exceeds {MAX_FILES} files",
                        root.display()
                    ),
                ));
            }
        }
    }
    Ok(files)
}

fn is_excluded(relative: &Path, excluded: &[RepoPath]) -> bool {
    excluded
        .iter()
        .any(|subtree| relative.starts_with(subtree.as_path()))
}

/// Collect every source file under `root` (ignoring `.git` and gitignored build
/// output), keyed by its path relative to `root`.
///
/// Files under an `excluded` root-relative subtree are left out and do not
/// count toward the cap. Symlinks are skipped and the walk is bounded at
/// [`MAX_FILES`]. The returned [`BTreeMap`] is ordered by relative path, giving
/// a stable identity that is independent of directory-iteration order.
fn collect_files(
    root: &Path,
    walk: IgnoreWalkOptions,
    excluded: &[RepoPath],
) -> AppResult<BTreeMap<PathBuf, PathBuf>> {
    let mut files = BTreeMap::new();
    walk_tree_ignoring(root, walk, |entry| {
        if is_excluded(&entry.relative_path, excluded) {
            return Ok(WalkControl::Continue);
        }
        if files.len() >= MAX_FILES {
            return Err(AppError::new(
                ErrorCode::Internal,
                format!(
                    "source tree under '{}' exceeds {MAX_FILES} files",
                    root.display()
                ),
            ));
        }
        files.insert(entry.relative_path.clone(), entry.path.clone());
        Ok(WalkControl::Continue)
    })?;
    Ok(files)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use toven_model::{AbsPath, EcosystemId, Module, ModuleRef, RepoPath};
    use toven_testkit::TestWorkspace;

    use super::{FsSourceDigest, SourceDigest};

    fn module(root: &str) -> Module {
        Module::new(
            ModuleRef::new(EcosystemId::new("rust").unwrap(), "errors").unwrap(),
            RepoPath::new(root).unwrap(),
        )
    }

    #[test]
    fn module_digest_changes_with_content() {
        let workspace = TestWorkspace::new("source-digest");
        workspace.write_file("core/lib.rs", b"fn a() {}").unwrap();
        let root = AbsPath::new(workspace.path()).unwrap();

        let digest = FsSourceDigest::new(&root);
        let before = digest.module(&module("core")).unwrap();

        workspace.write_file("core/lib.rs", b"fn b() {}").unwrap();
        let after = digest.module(&module("core")).unwrap();
        assert_ne!(before, after);
    }

    #[test]
    fn a_committed_file_matching_an_ignore_rule_changes_the_digest() {
        let workspace = TestWorkspace::new("source-digest-tracked-ignored");
        let scenario = toven_testkit::git::GitScenario::init(workspace.path()).unwrap();
        scenario
            .commit_file("core/build/gen.rs", "fn a() {}", "generated")
            .unwrap();
        scenario
            .commit_file(".gitignore", "build/\n", "ignore build output")
            .unwrap();
        let root = AbsPath::new(workspace.path()).unwrap();
        let digest = FsSourceDigest::new(&root);
        let before = (
            digest.module(&module("core")).unwrap(),
            digest.path(Path::new("core/build")).unwrap(),
        );

        workspace
            .write_file("core/build/gen.rs", b"fn b() {}")
            .unwrap();

        assert_ne!(digest.module(&module("core")).unwrap(), before.0);
        assert_ne!(digest.path(Path::new("core/build")).unwrap(), before.1);
    }

    #[test]
    fn excluded_subtrees_stay_out_of_the_module_digest() {
        let workspace = TestWorkspace::new("source-digest-excluded");
        workspace.write_file("kit/lib.go", b"package kit").unwrap();
        workspace
            .write_file("kit/auth/auth.go", b"package auth")
            .unwrap();
        workspace
            .write_file("kit/authz/authz.go", b"package authz")
            .unwrap();
        let root = AbsPath::new(workspace.path()).unwrap();
        let digest = FsSourceDigest::new(&root);
        let mut kit = module("kit");
        kit.excluded_subtrees = vec![RepoPath::new("auth").unwrap()];
        let before = digest.module(&kit).unwrap();

        workspace
            .write_file("kit/auth/auth.go", b"package auth // edited")
            .unwrap();
        assert_eq!(before, digest.module(&kit).unwrap());

        // A sibling sharing the excluded name as a text prefix is still source.
        workspace
            .write_file("kit/authz/authz.go", b"package authz // edited")
            .unwrap();
        assert_ne!(before, digest.module(&kit).unwrap());
    }

    #[test]
    fn external_roots_join_the_module_digest() {
        let workspace = TestWorkspace::new("source-digest-external");
        workspace
            .write_file("repo/core/lib.rs", b"fn a() {}")
            .unwrap();
        workspace
            .write_file("sibling/lib.rs", b"fn s() {}")
            .unwrap();
        let root = AbsPath::new(workspace.path().join("repo")).unwrap();
        let digest = FsSourceDigest::new(&root);
        let plain = digest.module(&module("core")).unwrap();

        let mut core = module("core");
        core.external_roots = vec!["../sibling".to_string()];
        let before = digest.module(&core).unwrap();
        assert_ne!(plain, before);

        workspace
            .write_file("sibling/lib.rs", b"fn t() {}")
            .unwrap();
        assert_ne!(before, digest.module(&core).unwrap());

        core.external_roots = vec!["../missing".to_string()];
        assert!(digest.module(&core).is_err());
    }

    #[test]
    fn external_file_roots_join_the_module_digest() {
        let workspace = TestWorkspace::new("source-digest-external-file");
        workspace
            .write_file("repo/web/index.js", b"export {}")
            .unwrap();
        workspace.write_file("repo/vendor/std.tgz", b"one").unwrap();
        let root = AbsPath::new(workspace.path().join("repo")).unwrap();
        let digest = FsSourceDigest::new(&root);

        let mut web = module("web");
        web.external_roots = vec!["vendor/std.tgz".to_string()];
        let before = digest.module(&web).unwrap();
        assert_ne!(digest.module(&module("web")).unwrap(), before);

        workspace.write_file("repo/vendor/std.tgz", b"two").unwrap();
        assert_ne!(before, digest.module(&web).unwrap());
    }

    #[test]
    fn missing_module_root_is_not_found() {
        let workspace = TestWorkspace::new("source-digest-empty");
        let root = AbsPath::new(workspace.path()).unwrap();
        let digest = FsSourceDigest::new(&root);
        let error = digest.module(&module("absent")).unwrap_err();
        assert_eq!(error.code(), rskit_errors::ErrorCode::NotFound);
    }

    #[test]
    fn ignored_build_output_is_excluded_from_digest() {
        // A large, git-ignored build artifact under `target/` must neither abort
        // planning (16 MiB cap) nor perturb the cache key when it changes.
        let workspace = TestWorkspace::new("source-digest-ignored");
        workspace
            .write_file("core/.gitignore", b"target/\n")
            .unwrap();
        workspace.write_file("core/lib.rs", b"fn a() {}").unwrap();
        let big = vec![b'x'; 18 * 1024 * 1024];
        workspace
            .write_file("core/target/release/deps/lib.rlib", &big)
            .unwrap();
        let root = AbsPath::new(workspace.path()).unwrap();

        let digest = FsSourceDigest::new(&root);
        let before = digest.module(&module("core")).unwrap();

        // Mutating the ignored artifact must not move the digest.
        let mut bigger = big;
        bigger.extend_from_slice(b"more");
        workspace
            .write_file("core/target/release/deps/lib.rlib", &bigger)
            .unwrap();
        let after = digest.module(&module("core")).unwrap();
        assert_eq!(before, after, "ignored artifact churn must not move digest");

        // But a real source change still moves it.
        workspace.write_file("core/lib.rs", b"fn b() {}").unwrap();
        let changed = digest.module(&module("core")).unwrap();
        assert_ne!(before, changed);
    }

    #[test]
    fn oversize_tracked_file_reports_the_source_digest_cap() {
        // A large *tracked* file (not git-ignored) still trips the cap, and the error
        // must carry the build-artifact hint so the fix is actionable.
        let workspace = TestWorkspace::new("source-digest-oversize");
        workspace.write_file("core/lib.rs", b"fn a() {}").unwrap();
        workspace
            .write_file("core/huge.bin", &vec![b'x'; 18 * 1024 * 1024])
            .unwrap();
        let root = AbsPath::new(workspace.path()).unwrap();

        let error = FsSourceDigest::new(&root)
            .module(&module("core"))
            .unwrap_err();
        assert_eq!(error.code(), rskit_errors::ErrorCode::InvalidInput);
        assert!(
            error.to_string().contains("source-digest cap"),
            "oversize tracked file keeps the cap hint, got: {error}"
        );
    }

    #[test]
    fn non_oversize_read_failure_is_not_mislabeled_as_oversize() {
        // A directory is not a regular file, so the bounded read fails with a distinct
        // error that must surface as-is, never disguised as a size-cap breach.
        use rskit_util::hash::ContentHasher;

        let workspace = TestWorkspace::new("source-digest-nonregular");
        workspace.write_file("pkg/keep.rs", b"fn a() {}").unwrap();
        let dir = workspace.path().join("pkg");

        let mut hasher = ContentHasher::new();
        let error = FsSourceDigest::hash_file_into(&dir, &mut hasher).unwrap_err();
        assert!(
            !error.to_string().contains("source-digest cap"),
            "a non-oversize failure must not claim the size cap, got: {error}"
        );
    }

    #[test]
    fn missing_shared_input_cannot_alias_a_present_file() {
        // A declared-but-missing shared input hashes to the empty digest. That absent
        // state must stay distinct from every present state — including a present but
        // empty file — so a vanished shared input can never collide with a real one and
        // register a false cache hit.
        let workspace = TestWorkspace::new("source-digest-missing-shared");
        let root = AbsPath::new(workspace.path()).unwrap();
        let digest = FsSourceDigest::new(&root);
        let path = std::path::Path::new("config/base.toml");

        let absent = digest.path(path).unwrap();

        workspace.write_file("config/base.toml", b"").unwrap();
        let empty_present = digest.path(path).unwrap();

        workspace
            .write_file("config/base.toml", b"key = 1")
            .unwrap();
        let populated = digest.path(path).unwrap();

        assert_ne!(
            absent, empty_present,
            "an absent input must not alias a present but empty file"
        );
        assert_ne!(
            absent, populated,
            "an absent input must not alias a populated file"
        );
        assert_ne!(
            empty_present, populated,
            "content must still move the shared-input digest"
        );
    }

    #[test]
    fn directory_shared_input_hashes_its_subtree() {
        let workspace = TestWorkspace::new("source-digest-dir");
        workspace
            .write_file("shared/schema.sql", b"create table a();")
            .unwrap();
        let root = AbsPath::new(workspace.path()).unwrap();
        let digest = FsSourceDigest::new(&root);

        // A directory shared input is hashed as a subtree, so a change under it moves
        // the digest (a regression for `file::exists` rejecting dirs).
        let before = digest.path(std::path::Path::new("shared")).unwrap();
        let empty = digest.path(std::path::Path::new("absent")).unwrap();
        assert_ne!(before, empty, "a populated dir must not hash as empty");

        workspace
            .write_file("shared/schema.sql", b"create table b();")
            .unwrap();
        let after = digest.path(std::path::Path::new("shared")).unwrap();
        assert_ne!(before, after);
    }
}

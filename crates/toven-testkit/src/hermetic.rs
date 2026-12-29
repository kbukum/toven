//! Isolation from the git repository variables a hook exports.

use std::collections::BTreeMap;
use std::path::Path;

use toven_ports::REPOSITORY_ENV_VARS;

use super::exec::capture;
use super::git::{GitScenario, ref_map_at};

/// Marks the re-executed test process of [`assert_ignores_inherited_repository`].
const CHILD_MARKER: &str = "TOVEN_TEST_INHERITED_REPOSITORY";

/// The other variables `git rev-parse --local-env-vars` names, which the
/// harness also drops so nothing from a hook reaches a test repository.
const HOOK_ONLY_ENV_VARS: [&str; 7] = [
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_REPLACE_REF_BASE",
    "GIT_PREFIX",
];

/// The inherited environment without git's repository-local variables.
///
/// Every harness spawn uses it, so a test run from a git hook cannot reach the
/// repository the hook belongs to.
#[must_use]
pub fn scrubbed_env() -> BTreeMap<String, String> {
    std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
        .filter(|(key, _)| {
            !REPOSITORY_ENV_VARS.contains(&key.as_str())
                && !HOOK_ONLY_ENV_VARS.contains(&key.as_str())
        })
        .collect()
}

/// Run `body` in a child test process whose git repository variables point at a
/// sentinel repository, and assert the sentinel is left untouched.
///
/// `test_name` is the full libtest path of the calling test.
///
/// # Panics
/// Panics when the child test fails or the sentinel repository changes.
pub fn assert_ignores_inherited_repository(test_name: &str, body: impl FnOnce()) {
    if std::env::var(CHILD_MARKER).is_ok_and(|name| name == test_name) {
        body();
        return;
    }

    let root = rskit_fs::TempDir::new().expect("sentinel dir");
    let sentinel = GitScenario::init(root.path()).expect("init sentinel");
    sentinel
        .commit_file("sentinel.txt", "untouched\n", "sentinel")
        .expect("commit sentinel");
    let before = snapshot(root.path());

    let git_dir = root.path().join(".git");
    let env = BTreeMap::from([
        (CHILD_MARKER.to_string(), test_name.to_string()),
        ("GIT_DIR".to_string(), git_dir.display().to_string()),
        (
            "GIT_WORK_TREE".to_string(),
            root.path().display().to_string(),
        ),
        (
            "GIT_INDEX_FILE".to_string(),
            git_dir.join("index").display().to_string(),
        ),
    ]);
    let args = ["--exact", test_name, "--test-threads=1", "--nocapture"].map(String::from);
    let binary = std::env::current_exe().expect("current test binary");
    let result = capture(&binary, root.path(), &args, &env).expect("run child test");

    assert_eq!(
        snapshot(root.path()),
        before,
        "'{test_name}' changed the repository named by GIT_DIR"
    );
    assert!(
        result.code == Some(0) && result.stdout.contains("1 passed"),
        "child test '{test_name}' failed\n{}\n{}",
        result.stdout,
        result.stderr
    );
}

/// The sentinel's config, `HEAD`, index, and refs.
fn snapshot(root: &Path) -> (Vec<Vec<u8>>, BTreeMap<String, String>) {
    let files = ["config", "HEAD", "index"]
        .iter()
        .map(|name| std::fs::read(root.join(".git").join(name)).expect("read sentinel file"))
        .collect();
    (files, ref_map_at(root).expect("sentinel refs"))
}

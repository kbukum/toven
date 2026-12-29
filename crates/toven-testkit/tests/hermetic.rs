//! The harness leaves the repository named by inherited git variables alone.

use std::collections::BTreeMap;
use std::path::Path;

use rskit_git::ConfigReader;
use toven_testkit::git::GitScenario;
use toven_testkit::hermetic::assert_ignores_inherited_repository;

#[test]
fn git_helpers_and_spawns_ignore_an_inherited_repository() {
    assert_ignores_inherited_repository(
        "git_helpers_and_spawns_ignore_an_inherited_repository",
        || {
            let root = rskit_fs::TempDir::new().expect("temp dir");
            let scenario = GitScenario::init(root.path()).expect("init");
            scenario
                .commit_file("a.txt", "one\n", "first")
                .expect("commit");
            scenario.branch_and_checkout("feature").expect("branch");
            scenario
                .commit_file("b.txt", "two\n", "second")
                .expect("commit");
            scenario.checkout("main").expect("checkout");
            scenario.merge_no_ff("feature", "merge").expect("merge");

            let capture = toven_testkit::exec::capture(
                Path::new("git"),
                root.path(),
                &["config", "user.name", "Spawned"].map(String::from),
                &BTreeMap::new(),
            )
            .expect("spawn git");
            assert_eq!(capture.code, Some(0), "{}", capture.stderr);
            assert!(root.path().join("b.txt").is_file(), "merge applied here");
            assert_eq!(
                scenario.repo().config_get("user.name").expect("config"),
                "Spawned"
            );
        },
    );
}

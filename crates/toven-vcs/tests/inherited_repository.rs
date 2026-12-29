//! The VCS adapter never acts on the repository named by inherited git
//! variables.

use std::path::Path;

use rskit_errors::ErrorCode;
use toven_ports::{VcsReader, VcsWriter};
use toven_testkit::git::GitScenario;
use toven_testkit::hermetic::assert_ignores_inherited_repository;
use toven_vcs::RskitGitVcs;

#[test]
fn adapter_reads_its_own_repository_and_refuses_cli_mutation() {
    assert_ignores_inherited_repository(
        "adapter_reads_its_own_repository_and_refuses_cli_mutation",
        || {
            let root = rskit_fs::TempDir::new().expect("temp dir");
            let scenario = GitScenario::init(root.path()).expect("init");
            let head = scenario
                .commit_file("a.txt", "one\n", "first")
                .expect("commit");
            scenario.write_file("a.txt", "two\n").expect("edit");

            let vcs = RskitGitVcs::open(root.path()).expect("open");

            assert_eq!(
                vcs.rev_parse("HEAD").expect("rev").as_str(),
                head.to_string()
            );
            let error = vcs.restore_worktree().expect_err("cli reset is refused");
            assert_eq!(error.code(), ErrorCode::InvalidInput, "{error}");
            assert!(error.to_string().contains("GIT_DIR"), "{error}");
            let error = vcs.checkout("HEAD").expect_err("cli checkout is refused");
            assert_eq!(error.code(), ErrorCode::InvalidInput, "{error}");
            assert_eq!(
                std::fs::read_to_string(root.path().join(Path::new("a.txt"))).expect("read"),
                "two\n"
            );
        },
    );
}

//! A dry run previews the plan without running the verb's lifecycle hooks.

use std::path::PathBuf;

use toven_testkit::TestWorkspace;
use toven_testkit::git::GitScenario;
use toven_testkit::smoke::run;

const CONFIG: &str = r#"
[project]
name = "hooks"
root = "."

[hooks.run]
pre = ["prepare"]

[ecosystems.command]

[[ecosystems.command.modules]]
name = "site"
root = "."

[ecosystems.command.tasks.prepare]
argv = ["sh", "-c", "touch prepared"]
fan_out = "whole-workspace"

[ecosystems.command.tasks.check]
argv = ["true"]
fan_out = "whole-workspace"
"#;

#[test]
fn a_dry_run_runs_no_hooks() {
    let workspace = TestWorkspace::new("dry-run-hooks");
    let scenario = GitScenario::init(workspace.path()).expect("git init");
    scenario
        .commit_file("toven.toml", CONFIG, "hooks")
        .expect("commit");
    let toven = PathBuf::from(env!("CARGO_BIN_EXE_toven"));

    for argv in [
        ["run", "check", "--dry-run"].as_slice(),
        &["check", "--dry-run"],
        &["check", "--explain"],
    ] {
        run(&toven, workspace.path(), argv).expect_success();
        assert!(
            !workspace.path().join("prepared").exists(),
            "{argv:?} ran the pre hook"
        );
    }

    run(&toven, workspace.path(), &["check"]).expect_success();
    assert!(workspace.path().join("prepared").exists());
}

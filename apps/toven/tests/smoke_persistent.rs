//! A persistent task keeps the run alive until it exits or the run is stopped.

use std::path::PathBuf;

use toven_testkit::TestWorkspace;
use toven_testkit::git::GitScenario;
use toven_testkit::smoke::run;

fn toven() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_toven"))
}

fn serve_project(name: &str, script: &str) -> TestWorkspace {
    let workspace = TestWorkspace::new(name);
    let config = format!(
        r#"
[project]
name = "serve"
root = "."

[ecosystems.command]

[[ecosystems.command.modules]]
name = "site"
root = "."

[ecosystems.command.tasks.serve]
argv = ["sh", "-c", "{script}"]
fan_out = "whole-workspace"
persistent = true
"#
    );
    let scenario = GitScenario::init(workspace.path()).expect("git init");
    scenario
        .commit_file("toven.toml", &config, "serve")
        .expect("commit");
    workspace
}

#[test]
fn the_run_stays_on_a_persistent_task_until_it_exits() {
    let workspace = serve_project("persistent-exit", "sleep 1; touch served");

    run(&toven(), workspace.path(), &["serve"]).expect_success();

    assert!(
        workspace.path().join("served").exists(),
        "the persistent task was stopped before it finished"
    );
}

#[test]
fn a_crashing_persistent_task_fails_the_run() {
    let workspace = serve_project("persistent-crash", "sleep 0.5; exit 7");

    let result = run(&toven(), workspace.path(), &["serve"]);

    assert!(!result.success(), "{}", result.stderr);
    result.expect_stderr_contains("7");
}

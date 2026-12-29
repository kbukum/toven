//! Planning never runs a program that repository configuration picked unless the
//! user passes `--trust-config`.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use toven_testkit::TestWorkspace;
use toven_testkit::git::GitScenario;
use toven_testkit::smoke::run;

fn toven() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_toven"))
}

/// A project committed to git, as planning requires.
fn project(name: &str, files: &[(&str, &str)]) -> TestWorkspace {
    let workspace = TestWorkspace::new(name);
    let scenario = GitScenario::init(workspace.path()).expect("git init");
    for (path, content) in files {
        scenario.write_file(path, content).expect("write");
    }
    scenario.commit_all("project").expect("commit");
    workspace
}

/// A script that leaves a marker when it runs.
fn write_tripwire(workspace: &TestWorkspace, name: &str) {
    let script = format!("#!/bin/sh\ntouch \"$(dirname \"$0\")/{name}.ran\"\necho 1.0.0\n");
    workspace
        .write_file(name, script.as_bytes())
        .expect("script");
    let path = workspace.path().join(name);
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

fn ran(root: &Path, name: &str) -> bool {
    root.join(format!("{name}.ran")).exists()
}

const PROBE_CONFIG: &str = r#"
[project]
name = "untrusted"
root = "."

[ecosystems.command]

[[ecosystems.command.modules]]
name = "site"
root = "."

[ecosystems.command.toolchain]
program = "./probe.sh"

[ecosystems.command.tasks.check]
argv = ["true"]
fan_out = "whole-workspace"
"#;

#[test]
fn a_declared_toolchain_program_needs_trust() {
    let workspace = project("trust-probe", &[("toven.toml", PROBE_CONFIG)]);
    write_tripwire(&workspace, "probe.sh");

    for args in [
        &["plan", "check"][..],
        &["check", "--dry-run"],
        &["modules"],
    ] {
        let result = run(&toven(), workspace.path(), args);
        result
            .expect_stderr_contains("ecosystems.command.toolchain")
            .expect_stderr_contains("--trust-config");
        assert!(!result.success(), "{args:?} must be refused");
        assert!(!ran(workspace.path(), "probe.sh"), "{args:?} ran the probe");
    }

    run(
        &toven(),
        workspace.path(),
        &["--trust-config", "plan", "check"],
    )
    .expect_success();
    assert!(ran(workspace.path(), "probe.sh"), "trusted probe runs");
}

#[test]
fn driver_path_pins_need_trust_in_members_too() {
    for (name, pin) in [
        ("section", "[ecosystems.python]\ndriver = \"./driver.sh\"\n"),
        (
            "table",
            "[ecosystems.python]\n[toven.drivers]\npython = \"./driver.sh\"\n",
        ),
    ] {
        let member = format!("[project]\nname = \"member\"\nroot = \".\"\n\n{pin}");
        let umbrella = "[project]\nname = \"umbrella\"\nroot = \".\"\n\n[[members]]\nname = \"member\"\nroot = \"member\"\n";
        let workspace = project(
            &format!("trust-pin-{name}"),
            &[("member/toven.toml", &member), ("toven.toml", umbrella)],
        );
        write_tripwire(&workspace, "driver.sh");

        let result = run(&toven(), workspace.path(), &["modules"]);

        result
            .expect_stderr_contains("member 'member'")
            .expect_stderr_contains("--trust-config");
        assert!(!ran(workspace.path(), "driver.sh"), "{name}: driver ran");
    }
}

//! A stop signal during a release reaps the running tool and cuts nothing.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use toven_testkit::TestWorkspace;
use toven_testkit::git::GitScenario;

const CONFIG: &str = r#"
[project]
name = "interrupt"

[ecosystems.rust]
manifests = ["Cargo.toml"]

[ecosystems.rust.release]
registry = "crates-io"
offline = true
push = false
"#;

#[test]
fn ctrl_c_during_packaging_stops_the_release_and_the_tool() {
    let workspace = TestWorkspace::new("release-interrupt");
    let repo = GitScenario::init(workspace.path()).expect("git init");
    repo.write_file(
        "Cargo.toml",
        "[package]\nname = \"interrupt\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("manifest");
    repo.write_file("src/lib.rs", "").expect("source");
    repo.write_file(".gitignore", "bin/\ntarget/\nCargo.lock\n")
        .expect("ignore");
    repo.commit_file("toven.toml", CONFIG, "initial")
        .expect("commit");

    // A `cargo` that hangs on `package`, recording its pid first.
    let marker = workspace.path().join("target/packaging");
    let bin = workspace.path().join("bin");
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(marker.parent().expect("parent")).expect("target");
    let script = format!(
        "#!/bin/sh\nif [ \"$1\" = package ]; then echo $$ > '{}'; exec sleep 60; fi\nexec '{}' \"$@\"\n",
        marker.display(),
        env!("CARGO"),
    );
    std::fs::write(bin.join("cargo"), script).expect("fake cargo");
    std::fs::set_permissions(bin.join("cargo"), std::fs::Permissions::from_mode(0o755))
        .expect("executable");

    let path = std::env::var("PATH").expect("PATH");
    let mut toven = Command::new(env!("CARGO_BIN_EXE_toven"))
        .args(["release", "tag", "--yes"])
        .current_dir(workspace.path())
        .env("PATH", format!("{}:{path}", bin.display()))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn toven");

    let pid = wait_for(|| {
        std::fs::read_to_string(&marker)
            .ok()
            .filter(|pid| pid.ends_with('\n'))
    });
    signal("-INT", &toven.id().to_string());
    let status = wait_for(|| toven.try_wait().expect("wait"));

    assert_eq!(status.code(), Some(130));
    assert!(
        !signal("-0", pid.trim()),
        "the packaging tool outlived the release"
    );
    assert!(
        !workspace
            .path()
            .join(".git/refs/tags")
            .join("rust")
            .exists(),
        "an interrupted release cut a tag"
    );
}

fn signal(flag: &str, pid: &str) -> bool {
    Command::new("kill")
        .args([flag, pid])
        .stderr(Stdio::null())
        .status()
        .expect("kill")
        .success()
}

fn wait_for<T>(mut ready: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_mins(1);
    loop {
        if let Some(value) = ready() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(50));
    }
}

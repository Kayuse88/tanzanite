//! Check the actual stdout contract with offline projects and no container engine.
use std::{fs, path::Path, process::Command};

use anyhow::Result;
use serde_json::Value;

fn cli(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tanzanite"));
    cmd.current_dir(dir).env("CARGO_NET_OFFLINE", "true");
    cmd
}

fn report(cmd: &mut Command, code: i32) -> Result<Value> {
    let output = cmd.arg("--json").output()?;
    assert_eq!(
        output.status.code(),
        Some(code),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    for stream in [&output.stdout, &output.stderr] {
        assert!(!String::from_utf8_lossy(stream).contains("private-child-output"));
    }
    let result: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(result["ok"], code == 0);
    Ok(result)
}

#[test]
fn scaffold_reports_which_manifest_changed() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let project = root.join("demo");
    let created = report(cli(root).args(["new", "demo", "--template", "minimal"]), 0)?;
    assert_eq!(created["command"], "new");
    assert_eq!(created["template"], "minimal");
    let manifest = project.join("host/Cargo.toml");
    assert_eq!(
        Path::new(created["manifest"].as_str().unwrap()).canonicalize()?,
        manifest.canonicalize()?
    );
    for changed in [true, false] {
        let added = report(cli(&project).args(["add", "testing"]), 0)?;
        assert_eq!(added["command"], "add");
        assert_eq!(added["section"], "dev-dependencies");
        assert_eq!(added["integration"], "testing");
        assert_eq!(added["changed"], changed);
    }
    let init = report(cli(root).arg("init"), 0)?;
    assert_eq!(init["command"], "init");
    assert_eq!(init["template"], "http");
    assert!(root.join("web/src/main.rs").is_file());
    Ok(())
}

#[test]
fn doctor_keeps_individual_checks_on_failure() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let result = report(
        cli(tmp.path())
            .env("PATH", tmp.path())
            .env("CARGO", tmp.path().join("unavailable"))
            .args(["doctor", "--runtime", "rust"]),
        1,
    )?;
    assert_eq!(result["command"], "doctor");
    assert_eq!(result["runtime"]["name"], "rust");
    assert_eq!(result["runtime"]["ok"], true);
    assert!(result["tools"]["cargo"].is_null());
    assert_eq!(result["error"]["code"], "doctor_failed");
    assert_eq!(result["exit_code"], 1);
    Ok(())
}

#[test]
fn publisher_keeps_stdout_parseable_and_preserves_child_status() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::create_dir(root.join("src"))?;
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname='host'\nversion='0.1.0'\nedition='2021'\n[workspace]\n",
    )?;
    fs::write(
        root.join("src/main.rs"),
        r#"use std::{env, fs, path::PathBuf};
fn main() {
    println!("private-child-output");
    eprintln!("private-child-output");
    if env::var("TANZANITE_PUBLISH_MODE").unwrap() == "deploy" {
        std::process::exit(17);
    }
    let dir = PathBuf::from(env::var_os("TANZANITE_PUBLISH_DIR").unwrap());
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("compose.yaml"), "").unwrap();
    fs::write(env::var_os("TANZANITE_PUBLISH_RECEIPT").unwrap(), "").unwrap();
}"#,
    )?;
    for (args, mode, code) in [
        (&["publish"][..], "publish", 0),
        (&["deploy", "--dry-run"][..], "validate", 0),
        (&["deploy"][..], "deploy", 17),
    ] {
        let result = report(cli(root).args(args), code)?;
        assert_eq!(result["command"], args[0]);
        assert_eq!(result["mode"], mode);
        assert_eq!(result["exit_code"], code);
        if code != 0 {
            assert_eq!(result["error"]["code"], "compose_failed");
        }
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn down_reports_compose_status_and_omits_child_output() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    for name in ["compose.yaml", ".env.example"] {
        fs::write(root.join(name), tanzanite::COMPOSE_HEADER)?;
    }
    let docker = root.join("docker");
    fs::write(
        &docker,
        "#!/bin/sh\necho private-child-output\necho private-child-output >&2\nexit 5\n",
    )?;
    fs::set_permissions(docker, fs::Permissions::from_mode(0o700))?;
    let result = report(cli(root).env("PATH", root).args(["down", "-o", "."]), 5)?;
    assert_eq!(result["command"], "down");
    assert_eq!(result["mode"], "down");
    assert_eq!(result["exit_code"], 5);
    assert_eq!(result["error"]["code"], "compose_failed");
    Ok(())
}

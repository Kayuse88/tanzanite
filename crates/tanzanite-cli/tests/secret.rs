//! Local secret commands must work without building or running the selected Host.
// Avoid support::checked, which prints child output on failure.
#[allow(dead_code)]
mod support;

use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Output, Stdio},
    time::Duration,
};

use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

fn cli(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tanzanite"));
    command
        .current_dir(root)
        .env("TANZANITE_DATA_DIR", root.join("data"))
        .env("TANZANITE_RUNTIME_DIR", root.join("runtime"))
        .env_remove("CUSTOM_SOURCE")
        .env_remove("TANZANITE_CONNECTION_STRING_ORDERS")
        .env_remove("ConnectionStrings__orders")
        .env_remove("TANZANITE_PARAMETER_REGION")
        .env_remove("Parameters__region");
    command
}

fn check_output(output: &Output, success: bool) -> Result<()> {
    for stream in [&output.stdout, &output.stderr] {
        ensure!(
            !String::from_utf8_lossy(stream).contains("private-fixture-"),
            "CLI disclosed a secret"
        );
    }
    ensure!(
        output.status.success() == success,
        "unexpected CLI status {}",
        output.status
    );
    Ok(())
}

fn invoke(command: &mut Command, input: Option<&str>, success: bool) -> Result<Value> {
    command.arg("--json");
    let output = if let Some(value) = input {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child
            .stdin
            .take()
            .context("missing input pipe")?
            .write_all(value.as_bytes())?;
        child.wait_with_output()?
    } else {
        command.output()?
    };
    check_output(&output, success)?;
    let reply: Value = serde_json::from_slice(&output.stdout)?;
    ensure!(reply["ok"] == success);
    Ok(reply)
}

#[test]
fn secrets_are_masked_and_scoped_to_the_selected_host() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    for project in ["host", "other"] {
        let dir = root.join(project);
        fs::create_dir_all(dir.join("src"))?;
        fs::write(
            dir.join("Cargo.toml"),
            "[workspace]\n[package]\nname='host'\nversion='0.0.0'\nedition='2021'\n",
        )?;
        fs::write(
            dir.join("src/main.rs"),
            "compile_error!(\"must not build\");",
        )?;
    }
    let secret = |args: &[&str], success| invoke(cli(root).arg("secret").args(args), None, success);
    for args in [
        &["set", "web-token", "private-fixture-argument"][..],
        &["set", "web-token", "--stdin", "--from-env", "INPUT"],
        &["set", "../private-fixture-invalid", "--stdin"],
    ] {
        check_output(&cli(root).arg("secret").args(args).output()?, false)?;
        ensure!(secret(args, false)?["error"]["code"] == "invalid_arguments");
    }
    let rejected = invoke(
        cli(root).args(["secret", "set", "web-token", "--stdin"]),
        Some("private-fixture-unsafe\0"),
        false,
    )?;
    ensure!(rejected["error"]["code"] == "invalid_arguments");
    ensure!(!root.join("data").exists());
    let set = invoke(
        cli(root).args(["secret", "set", "web-token", "--stdin"]),
        Some("private-fixture-web\r\n"),
        true,
    )?;
    ensure!(set["command"] == "secret set" && set["name"] == "web-token");
    let get = secret(&["get", "web-token"], true)?;
    ensure!(get["command"] == "secret get" && get["name"] == "web-token");
    ensure!(get["configured"] == true && get.get("value").is_none());
    check_output(
        &cli(root).args(["secret", "get", "web-token"]).output()?,
        true,
    )?;
    let conflict = secret(&["generate", "web-token"], false)?;
    ensure!(conflict["error"]["code"] == "secret_exists");
    secret(&["generate", "api-key"], true)?;
    secret(&["generate", "api-key", "--force"], true)?;
    let list = secret(&["list"], true)?;
    ensure!(list["command"] == "secret list" && list["secrets"] == json!(["api-key", "web-token"]));
    let other = invoke(
        cli(root).args(["secrets", "list", "--manifest-path", "other/Cargo.toml"]),
        None,
        true,
    )?;
    ensure!(other["secrets"] == json!([]));
    secret(&["remove", "web-token"], true)?;
    for op in ["get", "remove"] {
        let missing = secret(&[op, "web-token"], false)?;
        ensure!(missing["error"]["code"] == "not_found");
    }
    ensure!(secret(&["list"], true)?["secrets"] == json!(["api-key"]));
    Ok(())
}

#[tokio::test]
#[ignore = "builds a Host and starts local workloads"]
async fn host_resolves_secrets_before_launch_and_masks_task_logs() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let sdk = support::workspace_root().join("crates/tanzanite");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/secret_host.rs");
    let manifest = format!(
        r#"[workspace]
[package]
name = "secret-host-test"
version = "0.0.0"
edition = "2021"
[[bin]]
name = "secret-host-test"
path = {}
[dependencies]
tokio = {{ version = "1", features = ["rt", "macros"] }}
tanzanite = {{ path = {} }}
"#,
        support::toml_path(&source)?,
        support::toml_path(&sdk)?,
    );
    fs::write(root.join("Cargo.toml"), manifest)?;
    fs::copy(
        support::workspace_root().join("Cargo.lock"),
        root.join("Cargo.lock"),
    )?;
    invoke(
        cli(root).args(["secret", "set", "api-key", "--stdin"]),
        Some("private-fixture-stored\r\n"),
        true,
    )?;
    invoke(
        cli(root)
            .env("TEST_INPUT", "private-fixture-connection")
            .args(["secret", "set", "orders", "--from-env", "TEST_INPUT"]),
        None,
        true,
    )?;
    // A regular parameter with the same name must never receive this value.
    invoke(
        cli(root).args(["secret", "set", "region", "--stdin"]),
        Some("private-fixture-unused"),
        true,
    )?;
    let backend = std::env::var("TANZANITE_RUNTIME").unwrap_or_else(|_| "rust".into());
    for override_source in [false, true] {
        let mut cmd = cli(root);
        cmd.args(["run", "--no-dashboard", "--runtime", &backend])
            .env("CARGO_TARGET_DIR", support::cargo_target_dir());
        if override_source {
            cmd.env("CUSTOM_SOURCE", "private-fixture-override");
        }
        let output = support::run(&mut cmd.into(), Duration::from_secs(600)).await?;
        check_output(&output, true)?;
        let expected = if override_source {
            "override"
        } else {
            "stored"
        };
        ensure!(String::from_utf8_lossy(&output.stderr)
            .contains(&format!("{expected} values: *** and ***")));
    }
    Ok(())
}

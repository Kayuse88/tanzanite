//! Check the public agent contract. The ignored test starts real local processes.
use std::{fs, path::Path, process::Command};

use anyhow::{ensure, Context, Result};
use serde_json::Value;

fn cli(runtime: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tanzanite"));
    cmd.env("TANZANITE_RUNTIME_DIR", runtime)
        .env("TANZANITE_DATA_DIR", runtime.join("data"))
        .arg("--json");
    cmd
}

fn invoke(command: &mut Command, code: i32) -> Result<Value> {
    let output = command.output()?;
    ensure!(
        output.status.code() == Some(code),
        "expected {code}, got {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    let response: Value = serde_json::from_slice(&output.stdout)?;
    if code != 0 {
        ensure!(response["ok"] == false && response["error"]["code"].is_string());
    }
    Ok(response)
}

#[test]
fn json_failures_are_parseable_without_echoing_interactive_input() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let runtime = temp.path().join("runtime");
    for (args, expected, code) in [
        (
            vec!["send", "api", "private-input", "--run", "missing"],
            "no_session",
            1,
        ),
        (
            vec!["send", "api", "private-input", "extra"],
            "invalid_arguments",
            2,
        ),
        (
            vec!["logs", "api", "--tail", "2", "--follow"],
            "invalid_arguments",
            2,
        ),
        (vec!["shutdown"], "invalid_arguments", 2),
        (vec!["dap"], "invalid_arguments", 1),
    ] {
        let result = invoke(cli(&runtime).args(args), code)?;
        ensure!(result["error"]["code"] == expected);
        ensure!(!result.to_string().contains("private-input"));
    }
    let empty = invoke(cli(&runtime).args(["sessions", "--all"]), 0)?;
    ensure!(empty["sessions"].as_array().unwrap().is_empty());
    Ok(())
}

#[test]
fn history_selects_a_host_without_building_or_starting_it() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let runtime = temp.path().join("runtime");
    let host = temp.path().join("host");
    fs::create_dir_all(host.join("src"))?;
    fs::write(
        host.join("Cargo.toml"),
        "[package]\nname = 'host'\nversion = '0.0.0'\nedition = '2021'\n",
    )?;
    fs::write(
        host.join("src/main.rs"),
        "compile_error!(\"must not build\");",
    )?;
    let result = invoke(cli(&runtime).current_dir(temp.path()).arg("history"), 0)?;
    ensure!(result == serde_json::json!({"ok":true,"command":"history","runs":[]}));
    let missing = invoke(
        cli(&runtime)
            .args([
                "ps",
                "--run",
                "aaaaaaaa-bbbb-cccc-dddd-0123456789ab",
                "--manifest-path",
            ])
            .arg(host.join("Cargo.toml")),
        1,
    )?;
    ensure!(missing["error"]["code"] == "no_session");
    Ok(())
}

#[test]
#[ignore = "builds and launches the local hello-http example"]
fn detached_session_is_ready_discoverable_and_controllable() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let runtime = temp.path().join("runtime");
    let runtime = runtime.as_path();
    let manifest =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/hello-http/Cargo.toml");
    let project = || {
        let mut cmd = cli(runtime);
        cmd.arg("--manifest-path").arg(&manifest);
        cmd
    };
    let backend = std::env::var("TANZANITE_RUNTIME").unwrap_or_else(|_| "rust".into());
    let run = invoke(
        project().args(["run", "--detach", "--no-dashboard", "--runtime", &backend]),
        0,
    )?;
    let id = run["run_id"].as_str().context("missing run ID")?;
    let target = |args: &[&str], code| invoke(cli(runtime).args(args).args(["--run", id]), code);
    let check = || -> Result<()> {
        ensure!(run["ok"] == true && run["ready"] == true && run["detached"] == true);
        ensure!(run["resources"][0]["health"] == "Healthy");
        ensure!(run["runtime"] == backend);
        let descriptor: Value = serde_json::from_slice(&fs::read(
            runtime.join("sessions").join(format!("{id}.json")),
        )?)?;
        let sessions = invoke(project().arg("sessions"), 0)?;
        ensure!(sessions["sessions"][0]["run_id"] == id);
        for response in [&run, &sessions] {
            for field in ["token", "address"] {
                ensure!(!response
                    .to_string()
                    .contains(descriptor[field].as_str().unwrap()));
            }
        }
        let wait = target(&["wait", "web", "--until", "healthy", "--timeout", "10"], 0)?;
        ensure!(wait["status"]["health"] == "Healthy");
        let logs = target(&["logs", "web", "--tail", "1"], 0)?;
        ensure!(logs["lines"].as_array().unwrap().len() == 1);
        let before = target(&["ps"], 0)?;
        ensure!(before.is_array() && before[0]["pid"].as_u64().is_some());
        for op in ["restart", "stop", "start"] {
            let reply = target(&[op, "web"], 0)?;
            ensure!(reply["ok"] == true && reply["command"] == op && reply["run_id"] == id);
            if op == "stop" {
                target(&["wait", "web", "--until", "stopped"], 0)?;
                let error = target(&["wait", "web", "--timeout", "1"], 1)?;
                ensure!(error["error"]["code"] == "timeout");
            }
        }
        let after = target(&["wait", "web"], 0)?;
        ensure!(after["status"]["pid"] != before[0]["pid"]);
        Ok(())
    };
    let result = check();
    let shutdown = target(&["shutdown"], 0)?;
    ensure!(shutdown["run_id"] == id);
    ensure!(invoke(project().arg("sessions"), 0)?["sessions"]
        .as_array()
        .unwrap()
        .is_empty());
    result
}

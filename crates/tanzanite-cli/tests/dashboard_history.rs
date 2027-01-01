//! Reopen a headless run from a later dashboard, using a private data directory.
#[path = "support/otel.rs"]
mod otel;
mod support;

use std::{fs, path::Path, process::Stdio, time::Duration};

use anyhow::{ensure, Context, Result};
use reqwest::{Client, StatusCode, Url};
use serde_json::{json, Value};
use tanzanite::SessionDescriptor;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    time::timeout,
};

const SECRET: &str = "history-only-fixture-secret";

async fn check_history(
    dashboard: &Url,
    previous: &SessionDescriptor,
    current: &SessionDescriptor,
    same_host: bool,
) -> Result<()> {
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()?;
    let token = dashboard
        .fragment()
        .and_then(|s| s.strip_prefix("token="))
        .context("missing dashboard token")?;
    let origin = dashboard.origin().ascii_serialization();
    let id = &previous.run_id;
    let get = |path: &str| client.get(format!("{origin}/api/{path}"));
    let read = async |path: &str| -> Result<String> {
        ensure!(get(path).send().await?.status() == StatusCode::UNAUTHORIZED);
        let text = get(path)
            .header("x-tanzanite-token", token)
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        for credential in [SECRET, &previous.token, &current.token, token] {
            ensure!(!text.contains(credential), "credential exposed by {path}");
        }
        Ok(text)
    };
    let data =
        async |path: &str| -> Result<Value> { Ok(serde_json::from_str(&read(path).await?)?) };
    let runs = data("runs").await?;
    let pin = |run_id: &str, pinned: bool| {
        client
            .post(format!("{origin}/api/runs/{run_id}/pin"))
            .header("origin", &origin)
            .header("x-tanzanite", "dashboard")
            .json(&json!({ "pinned": pinned }))
    };
    ensure!(pin(id, true).send().await?.status() == StatusCode::UNAUTHORIZED);
    let update = async |run_id: &str, pinned: bool| -> Result<StatusCode> {
        Ok(pin(run_id, pinned)
            .header("x-tanzanite-token", token)
            .send()
            .await?
            .status())
    };
    ensure!(update(&current.run_id, true).await? == StatusCode::NOT_FOUND);
    let current_as_recording = get(&format!("runs/{}", current.run_id))
        .header("x-tanzanite-token", token)
        .send()
        .await?;
    ensure!(current_as_recording.status() == StatusCode::NOT_FOUND);
    if !same_host {
        ensure!(update(id, false).await? == StatusCode::NOT_FOUND);
        ensure!(runs == json!([]), "other Host can list a recording");
        for suffix in ["", "/telemetry", "/logs?name=api&source=stdout"] {
            let response = get(&format!("runs/{id}{suffix}"))
                .header("x-tanzanite-token", token)
                .send()
                .await?;
            ensure!(response.status() == StatusCode::NOT_FOUND);
        }
        return Ok(());
    }
    ensure!(runs.as_array().is_some_and(|rows| rows.len() == 1));
    let past = &runs[0];
    ensure!(past["id"] == *id && past["state"] == "completed");
    ensure!(past["pinned"] == true); // Set by the CLI while the Host was offline.
    for pinned in [false, true] {
        ensure!(update(id, pinned).await? == StatusCode::NO_CONTENT);
        ensure!(data("runs").await?[0]["pinned"] == pinned);
    }
    ensure!(
        past["endedAt"].as_u64().context("missing end time")?
            >= past["startedAt"].as_u64().context("missing start time")?
    );
    let session = data(&format!("runs/{id}")).await?;
    ensure!(session["id"] == *id && session["endedAt"] == past["endedAt"]);
    let resource = &session["resources"][0];
    ensure!(resource["name"] == "api" && resource["actions"] == json!([]));
    ensure!(resource["commands"].as_array().is_none_or(Vec::is_empty));
    ensure!(resource["interactive"] != true);

    let telemetry = data(&format!("runs/{id}/telemetry?since=0")).await?;
    ensure!(telemetry["logs"]
        .as_array()
        .is_some_and(|logs| logs.iter().any(|row| row["message"] == "failed ***")));
    ensure!(telemetry["spans"]
        .as_array()
        .is_some_and(|spans| spans.len() == 2));
    ensure!(telemetry["metrics"][0]["name"] == "jobs");
    let future = data(&format!("runs/{id}/telemetry?since=9999999999999")).await?;
    ensure!(future == json!({"logs":[],"spans":[],"metrics":[]}));
    for (source, expected) in [("stdout", "console only"), ("stderr", "private ***")] {
        let text = read(&format!("runs/{id}/logs?name=api&source={source}")).await?;
        ensure!(text.contains(expected), "missing recorded {source}");
    }

    let following = get(&format!("runs/{id}/logs?name=api&follow=true"))
        .header("x-tanzanite-token", token)
        .send()
        .await?;
    ensure!(following.status() == StatusCode::BAD_REQUEST);

    // Even a fully authenticated dashboard cannot submit commands against history.
    for path in [
        format!("runs/{id}/resources/api/restart"),
        format!("sessions/{id}/resources/viewer/start"),
        format!("sessions/{id}/stop"),
    ] {
        let response = client
            .post(format!("{origin}/api/{path}"))
            .header("origin", &origin)
            .header("x-tanzanite", "dashboard")
            .header("x-tanzanite-token", token)
            .send()
            .await?;
        ensure!(response.status().is_client_error(), "accepted POST {path}");
    }
    let live = data("sessions").await?;
    ensure!(live[0]["id"] == current.run_id && live[0]["resources"][0]["name"] == "viewer");
    ensure!(data("telemetry").await? == json!({"logs":[],"spans":[],"metrics":[]}));
    Ok(())
}

#[tokio::test]
#[ignore = "builds a fixture and opens local listeners"]
async fn dashboard_reads_completed_runs_only_for_its_host() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let runtime = dir.path().join("runtime");
    let mut previous = None;
    for (folder, viewer) in [("original", false), ("other", true), ("original", true)] {
        let host = dir.path().join(folder);
        if !host.exists() {
            fs::create_dir(&host)?;
            otel::write_host(&host)?;
        }
        let cli = || command(&host, &runtime, dir.path());
        let mut cmd = cli();
        cmd.arg("run");
        if viewer {
            cmd.arg("--no-open").env("TEST_OTEL_VIEWER", "1");
        } else {
            cmd.arg("--no-dashboard").env("TEST_SECRET", SECRET);
        }
        let mut child = cmd.stderr(Stdio::piped()).kill_on_drop(true).spawn()?;
        let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
        let mut dashboard = None;
        timeout(Duration::from_secs(600), async {
            let mut ready = false;
            while !ready || (viewer && dashboard.is_none()) {
                let line = lines
                    .next_line()
                    .await?
                    .context("Host exited before readiness")?;
                if let Some(url) = line.strip_prefix("Dashboard: ") {
                    dashboard = Some(Url::parse(url)?);
                } else if line == "Application ready" {
                    ready = true;
                } else {
                    eprintln!("{line}");
                }
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        let (_, current) =
            support::session_descriptor(&runtime)?.context("missing live session")?;
        let result = match (&dashboard, &previous) {
            (Some(url), Some(old)) => check_history(url, old, &current, folder == "original").await,
            (None, None) => Ok(()),
            _ => anyhow::bail!("unexpected dashboard state"),
        };
        support::checked(
            cli().args(["shutdown", "--run", &current.run_id]),
            Duration::from_secs(90),
        )
        .await?;
        ensure!(timeout(Duration::from_secs(60), child.wait())
            .await??
            .success());
        result?;
        if folder == "original" {
            let id = previous.as_ref().unwrap_or(&current).run_id.as_str();
            let (action, pinned) = if viewer {
                ("unpin", false)
            } else {
                ("pin", true)
            };
            let output = support::checked(
                cli().args(["history", action, id, "--json"]),
                Duration::from_secs(30),
            )
            .await?;
            ensure!(
                serde_json::from_str::<Value>(&output)?
                    == json!({
                        "command": format!("history {action}"), "ok": true,
                        "run_id": id, "pinned": pinned
                    })
            );
            let list = support::checked(cli().args(["history", "--json"]), Duration::from_secs(30))
                .await?;
            let history: Value = serde_json::from_str(&list)?;
            ensure!(history["runs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["run_id"] == id && r["pinned"] == pinned));
        }
        previous.get_or_insert(current);
    }
    Ok(())
}

fn command(host: &Path, runtime: &Path, root: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tanzanite"));
    cmd.current_dir(host)
        .env("CARGO_TARGET_DIR", support::cargo_target_dir())
        .env("TANZANITE_RUNTIME_DIR", runtime)
        .env("TANZANITE_DATA_DIR", root.join("data"))
        .env(
            "TANZANITE_RUNTIME",
            std::env::var("TANZANITE_RUNTIME").unwrap_or_else(|_| "rust".into()),
        )
        .env_remove("TEST_OTEL_VIEWER")
        .env_remove("TEST_SECRET")
        .env_remove("TANZANITE_DASHBOARD")
        .env_remove("TANZANITE_DASHBOARD_URL")
        .env_remove("OTEL_SERVICE_NAME")
        .env_remove("OTEL_EXPORTER_OTLP_ENDPOINT")
        .env_remove("OTEL_EXPORTER_OTLP_PROTOCOL");
    cmd
}

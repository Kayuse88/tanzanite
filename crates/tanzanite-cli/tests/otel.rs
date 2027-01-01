//! Real OTLP ingestion and authenticated CLI queries without the dashboard.
#[path = "support/otel.rs"]
mod otel;
mod support;

use std::time::Duration;

use anyhow::{ensure, Context, Result};
use serde_json::Value;
use tokio::process::Command;

const TRACE: &str = "1234567890abcdef1234567890abcdef";
const SECRET: &str = "private-otel-fixture-value";

#[tokio::test]
#[ignore = "builds a fixture and opens local listeners"]
async fn otel_queries_are_independent_of_the_dashboard() -> Result<()> {
    let dir = tempfile::tempdir()?;
    otel::write_host(dir.path())?;
    let runtime = dir.path().join("runtime");
    let cli = || {
        let mut cli = Command::new(env!("CARGO_BIN_EXE_tanzanite"));
        cli.current_dir(dir.path())
            .env("CARGO_TARGET_DIR", support::cargo_target_dir())
            .env("TANZANITE_RUNTIME_DIR", &runtime)
            .env("TANZANITE_DATA_DIR", dir.path().join("data"))
            .arg("--json");
        cli
    };
    let backend = std::env::var("TANZANITE_RUNTIME").unwrap_or_else(|_| "rust".into());
    let result = support::checked(
        cli()
            .args(["run", "--detach", "--no-dashboard", "--runtime", &backend])
            .env("TEST_SECRET", SECRET)
            .env_remove("TANZANITE_DASHBOARD_URL")
            .env_remove("OTEL_SERVICE_NAME")
            .env_remove("OTEL_EXPORTER_OTLP_ENDPOINT")
            .env_remove("OTEL_EXPORTER_OTLP_PROTOCOL"),
        Duration::from_secs(600),
    )
    .await?;
    let run: Value = serde_json::from_str(&result)?;
    let id = run["run_id"].as_str().context("missing run ID")?;
    let query = async |args: &[&str]| -> Result<Value> {
        let result = support::checked(
            cli().args(args).args(["--run", id]),
            Duration::from_secs(70),
        )
        .await?;
        ensure!(!result.contains(SECRET), "unmasked secret in CLI response");
        let reply: Value = serde_json::from_str(&result)?;
        ensure!(reply["ok"] == true && reply["run_id"] == id);
        if args[0] == "otel" {
            ensure!(reply["command"] == format!("otel {}", args[1]));
        }
        Ok(reply)
    };
    let check_data = async || -> Result<()> {
        let logs = query(&[
            "otel",
            "logs",
            "api",
            "--severity",
            "error",
            "--since",
            "5m",
        ])
        .await?;
        ensure!(logs["logs"].as_array().context("missing logs")?.len() == 1);
        ensure!(logs["logs"][0]["message"] == "failed ***" && logs["logs"][0]["traceId"] == TRACE);
        let console = query(&["logs", "api"]).await?;
        ensure!(console["lines"] == serde_json::json!(["console only"]));
        let stderr = query(&["logs", "api", "--source", "stderr", "--tail", "1"]).await?;
        ensure!(stderr["lines"] == serde_json::json!(["private ***"]));

        let traces = query(&["otel", "traces", "worker", "--errors-only", "--limit", "1"]).await?;
        let trace = &traces["traces"][0];
        ensure!(trace["traceId"] == TRACE && trace["spanCount"] == 2 && trace["error"] == true);
        ensure!(trace["service"] == "api" && trace["name"] == "checkout");
        ensure!(trace["services"] == serde_json::json!(["api", "worker"]));
        let spans = query(&["otel", "spans", "--trace-id", TRACE]).await?;
        ensure!(spans["spans"][0]["spanId"] == "1111111111111111");
        let retry = &spans["spans"][0]["events"][0];
        ensure!(retry["name"] == "retry" && retry["attributes"]["reason"] == "***");
        ensure!(spans["spans"][1]["parentSpanId"] == spans["spans"][0]["spanId"]);
        ensure!(spans["spans"][1]["service"] == "worker");
        let link = &spans["spans"][1]["links"][0];
        ensure!(link["traceId"] == TRACE && link["spanId"] == "1111111111111111");
        let metrics = query(&["otel", "metrics", "api", "--name", "jobs"]).await?;
        ensure!(metrics["metrics"][0]["value"].as_f64() == Some(9.0));
        let sample = &metrics["metrics"][0]["exemplars"][0];
        ensure!(sample["traceId"] == TRACE && sample["spanId"] == "2222222222222222");
        ensure!(sample["attributes"]["queue"] == "***");
        Ok(())
    };
    let check = async {
        ensure!(run["runtime"] == backend);
        let (_, session) = support::session_descriptor(&runtime)?.context("missing session")?;
        let denied = reqwest::Client::builder()
            .no_proxy()
            .build()?
            .get(format!("http://{}/v1/otel/logs", session.address))
            .send()
            .await?;
        ensure!(denied.status() == reqwest::StatusCode::UNAUTHORIZED);
        check_data().await
    }
    .await;
    query(&["shutdown"]).await?;
    check?;
    ensure!(support::session_descriptor(&runtime)?.is_none());
    let read = async |args: &[&str]| -> Result<Value> {
        let result = support::checked(cli().args(args), Duration::from_secs(30)).await?;
        ensure!(!result.contains(SECRET), "unmasked secret in recorded run");
        Ok(serde_json::from_str(&result)?)
    };
    let recorded = read(&["history"]).await?;
    ensure!(recorded["command"] == "history" && recorded["ok"] == true);
    let entry = &recorded["runs"][0];
    ensure!(
        entry["run_id"] == id && entry["runtime"] == backend && entry["state"] == "completed",
        "expected completed run {id}, got {recorded}"
    );
    ensure!(
        entry["ended_at"].as_u64().context("missing end")?
            >= entry["started_at"].as_u64().context("missing start")?
    );
    let resources = read(&["ps", "--run", id]).await?;
    ensure!(resources[0]["name"] == "api" && resources[0]["actions"] == serde_json::json!([]));
    check_data().await?;

    let other = dir.path().join("other");
    std::fs::create_dir(&other)?;
    otel::write_host(&other)?;
    let unrelated = read(&["history", "--manifest-path", "other/Cargo.toml"]).await?;
    ensure!(unrelated["runs"] == serde_json::json!([]));

    // Read-only snapshots must never be selected implicitly, followed or controlled.
    for args in [
        vec!["ps"],
        vec!["ps", "--run", id, "--manifest-path", "other/Cargo.toml"],
        vec!["logs", "api", "--follow", "--run", id],
        vec!["restart", "api", "--run", id],
        vec!["shutdown", "--run", id],
    ] {
        let result = support::run(cli().args(&args), Duration::from_secs(30)).await?;
        let reply: Value = serde_json::from_slice(&result.stdout)?;
        ensure!(
            !result.status.success() && reply["ok"] == false,
            "unexpected success for {args:?}"
        );
    }
    Ok(())
}

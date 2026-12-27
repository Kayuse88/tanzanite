//! Real OTLP ingestion and authenticated CLI queries without the dashboard.
mod support;

use std::{fs, path::Path, time::Duration};

use anyhow::{ensure, Context, Result};
use serde_json::Value;
use tokio::process::Command;

const TRACE: &str = "1234567890abcdef1234567890abcdef";
const SECRET: &str = "private-otel-fixture-value";

fn write_host(dir: &Path) -> Result<()> {
    let root = support::workspace_root();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/otel_host.rs");
    let manifest = format!(
        r#"[workspace]
[package]
name = "headless-otel-test"
version = "0.0.0"
edition = "2021"
[[bin]]
name = "headless-otel-test"
path = {}
[dependencies]
tokio = {{ version = "1", features = ["rt", "macros"] }}
reqwest = {{ version = "0.12", default-features = false, features = ["json"] }}
serde_json = "1"
tanzanite = {{ path = {} }}
"#,
        support::toml_path(&source)?,
        support::toml_path(&root.join("crates/tanzanite"))?,
    );
    fs::write(dir.join("Cargo.toml"), manifest)?;
    fs::copy(root.join("Cargo.lock"), dir.join("Cargo.lock"))?;
    Ok(())
}

#[tokio::test]
#[ignore = "builds a fixture and opens local listeners"]
async fn otel_queries_are_independent_of_the_dashboard() -> Result<()> {
    let dir = tempfile::tempdir()?;
    write_host(dir.path())?;
    let runtime = dir.path().join("runtime");
    let cli = || {
        let mut cli = Command::new(env!("CARGO_BIN_EXE_tanzanite"));
        cli.current_dir(dir.path())
            .env("CARGO_TARGET_DIR", support::cargo_target_dir())
            .env("TANZANITE_RUNTIME_DIR", &runtime)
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

        let traces = query(&["otel", "traces", "worker", "--errors-only", "--limit", "1"]).await?;
        let trace = &traces["traces"][0];
        ensure!(trace["traceId"] == TRACE && trace["spanCount"] == 2 && trace["error"] == true);
        ensure!(trace["service"] == "api" && trace["name"] == "checkout");
        ensure!(trace["services"] == serde_json::json!(["api", "worker"]));
        let spans = query(&["otel", "spans", "--trace-id", TRACE]).await?;
        ensure!(spans["spans"][0]["spanId"] == "1111111111111111");
        ensure!(spans["spans"][1]["parentSpanId"] == spans["spans"][0]["spanId"]);
        ensure!(spans["spans"][1]["service"] == "worker");
        let metrics = query(&["otel", "metrics", "api", "--name", "jobs"]).await?;
        ensure!(metrics["metrics"][0]["value"].as_f64() == Some(9.0));
        Ok::<_, anyhow::Error>(())
    }
    .await;
    query(&["shutdown"]).await?;
    check
}

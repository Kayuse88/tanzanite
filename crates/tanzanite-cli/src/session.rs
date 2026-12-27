use std::fs;
use std::io::ErrorKind;
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use reqwest::{redirect::Policy, Client, Response, Url};
use serde_json::json;
use tanzanite::{sessions_dir, ResourceStatus, SessionDescriptor};
use tokio::time::{sleep, timeout};

use crate::output;

pub struct ActiveSession {
    pub descriptor: SessionDescriptor,
    pub resources: Vec<ResourceStatus>,
    pub snapshot: serde_json::Value,
    pub ready: Option<bool>,
    pub runtime: Option<String>,
    client: Client,
}

fn host_url(address: SocketAddr, segments: &[&str]) -> Result<Url> {
    let mut url = Url::parse(&format!("http://{address}/v1"))?;
    url.path_segments_mut()
        .expect("HTTP URL supports path segments")
        .extend(segments);
    Ok(url)
}

async fn discover(workspace: Option<&Path>, run: Option<&str>) -> Result<Vec<ActiveSession>> {
    let client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(2))
        .build()?;
    let mut active = Vec::new();
    for entry in fs::read_dir(sessions_dir()?)? {
        let path = entry?.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let file_id = path.file_stem().and_then(|stem| stem.to_str());
        if run.is_some() && file_id != run {
            continue;
        }
        let contents = match fs::read(&path) {
            Ok(data) => data,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
        };
        let session: SessionDescriptor = serde_json::from_slice(&contents)
            .with_context(|| format!("invalid session descriptor {}", path.display()))?;
        if workspace.is_some_and(|wanted| wanted != session.workspace) {
            continue;
        }
        if !session.address.ip().is_loopback() || file_id != Some(&session.run_id) {
            bail!("invalid Host address or run ID in {}", path.display());
        }
        // A hard exit can leave an old descriptor. Probe the authenticated Host
        // endpoint before offering a session for selection.
        let request = client
            .get(host_url(session.address, &["resources"])?)
            .bearer_auth(&session.token)
            .timeout(Duration::from_secs(4));
        let response = match request.send().await {
            Ok(response) => response,
            Err(err) if run.is_none() && (err.is_connect() || err.is_timeout()) => continue,
            Err(err) => return Err(err).context("could not contact Host"),
        };
        // Another local server may have claimed a crashed session's old port.
        if run.is_none()
            && matches!(
                response.status(),
                reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::NOT_FOUND
            )
        {
            continue;
        }
        let response = checked(response).await?;
        let ready = response
            .headers()
            .get("x-tanzanite-ready")
            .and_then(|value| value.to_str().ok()?.parse().ok());
        let runtime = response
            .headers()
            .get("x-tanzanite-runtime")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let snapshot: serde_json::Value = response
            .json()
            .await
            .context("invalid Host resource list")?;
        active.push(ActiveSession {
            descriptor: session,
            resources: serde_json::from_value(snapshot.clone())
                .context("invalid resource details")?,
            snapshot,
            ready,
            runtime,
            client: client.clone(),
        });
    }
    active.sort_by(|a, b| a.descriptor.run_id.cmp(&b.descriptor.run_id));
    Ok(active)
}

pub async fn list(workspace: Option<&Path>, json: bool) -> Result<()> {
    let sessions = discover(workspace, None).await?;
    if json {
        // SessionDescriptor also contains the private control token and address.
        let items: Vec<_> = sessions.iter().map(ActiveSession::summary).collect();
        output::emit(json!({"ok":true, "command":"sessions", "sessions":items}))?;
    } else {
        println!("{:<36}  {:>7}  WORKSPACE", "RUN", "PID");
        for host in sessions {
            let d = &host.descriptor;
            println!("{:<36}  {:>7}  {}", d.run_id, d.pid, d.workspace.display());
        }
    }
    Ok(())
}

pub async fn select(workspace: Option<&Path>, run: Option<&str>) -> Result<ActiveSession> {
    let mut active = discover(workspace, run).await?;
    if active.len() > 1 {
        let ids: Vec<_> = active
            .iter()
            .map(|s| s.descriptor.run_id.as_str())
            .collect();
        return Err(output::error(
            "ambiguous_session",
            format!(
                "multiple active sessions; select one with --run: {}",
                ids.join(", ")
            ),
        ));
    }
    active.pop().ok_or_else(|| {
        output::error(
            "no_session",
            match run {
                Some(id) => format!("no active Tanzanite session with run ID {id}"),
                None => "no active Tanzanite session for this workspace".into(),
            },
        )
    })
}

async fn checked(response: Response) -> Result<Response> {
    let status = response.status();
    if !status.is_success() {
        let detail = response.text().await.unwrap_or_default();
        let code = match status.as_u16() {
            404 => "not_found",
            409 => "conflict",
            401 | 403 => "access_denied",
            _ => "host_error",
        };
        return Err(output::error(
            code,
            format!("Host returned {status}: {}", detail.trim()),
        ));
    }
    Ok(response)
}

fn resource_table(resources: &[ResourceStatus]) -> String {
    let show_health = resources.iter().any(|row| row.health.is_some());
    let mut lines = vec![format!(
        "{:<20} {:<12} {:<14} {:>7}  ENDPOINTS",
        "NAME", "KIND", "STATE", "PID"
    )];
    for row in resources {
        let mut endpoints = row
            .endpoints
            .iter()
            .map(|(name, address)| format!("{name}={address}"))
            .collect::<Vec<_>>()
            .join(", ");
        if show_health && endpoints.is_empty() {
            endpoints.push('-');
        }
        let pid = row.pid.map(|n| n.to_string()).unwrap_or_else(|| "-".into());
        lines.push(format!(
            "{:<20} {:<12} {:<14} {:>7}  {}",
            row.name, row.kind, row.state, pid, endpoints
        ));
    }

    // Keep the original columns and output for sessions without health checks.
    if show_health {
        let width = lines.iter().map(String::len).max().unwrap();
        lines[0] = format!("{:<width$}  HEALTH", lines[0]);
        for (line, row) in lines[1..].iter_mut().zip(resources) {
            let status = row
                .health
                .map(|h| format!("{h:?}"))
                .unwrap_or_else(|| "-".into());
            *line = format!("{line:<width$}  {status}");
        }
    }
    for (line, row) in lines[1..].iter_mut().zip(resources) {
        for message in row.message.iter().chain(&row.health_message) {
            line.push_str("\n  ");
            line.push_str(message);
        }
    }
    lines.join("\n")
}

impl ActiveSession {
    pub fn debug_pid(&self, resource: Option<&str>) -> Result<u32> {
        match resource {
            None => Ok(self.descriptor.pid),
            Some(name) => resource_pid(&self.snapshot, name),
        }
    }

    pub fn print_json(&self) -> Result<()> {
        println!("{}", serde_json::to_string_pretty(&self.snapshot)?);
        Ok(())
    }

    pub async fn post(&self, parts: &[&str], body: Option<String>) -> Result<()> {
        let request = self
            .client
            .post(host_url(self.descriptor.address, parts)?)
            .bearer_auth(&self.descriptor.token);
        let request = match body {
            Some(line) => request.body(line),
            None => request,
        };
        checked(request.send().await?).await?;
        Ok(())
    }

    pub fn print_resources(&self) {
        println!("RUN {}", self.descriptor.run_id);
        println!("{}", resource_table(&self.resources));
    }

    pub async fn control(&self, name: &str, action: &str) -> Result<()> {
        // The Host owns the resource timeout, which can exceed the session probe timeout.
        let response = self
            .client
            .post(host_url(
                self.descriptor.address,
                &["resources", name, action],
            )?)
            .bearer_auth(&self.descriptor.token)
            .send()
            .await
            .with_context(|| format!("could not {action} resource '{name}'"))?;
        checked(response).await?;
        Ok(())
    }

    pub async fn logs(&self, name: &str, follow: bool, source: &str) -> Result<Response> {
        let response = self
            .client
            .get(host_url(self.descriptor.address, &["logs", name])?)
            .bearer_auth(&self.descriptor.token)
            .query(&[
                ("follow", if follow { "true" } else { "false" }),
                ("source", source),
            ])
            .send()
            .await
            .context("could not open Host logs")?;
        checked(response).await
    }

    pub async fn telemetry(
        &self,
        signal: &str,
        filters: &[(&str, String)],
    ) -> Result<Vec<serde_json::Value>> {
        let response = self
            .client
            .get(host_url(self.descriptor.address, &["otel", signal])?)
            .bearer_auth(&self.descriptor.token)
            .query(filters)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .context("could not query Host telemetry")?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(output::error(
                "unsupported_host",
                "This Host does not support telemetry queries. Rebuild and restart it with a newer Tanzanite SDK.",
            ));
        }
        let mut snapshot: serde_json::Map<String, serde_json::Value> = checked(response)
            .await?
            .json()
            .await
            .context("invalid Host telemetry response")?;
        match snapshot.remove(signal) {
            Some(serde_json::Value::Array(rows)) => Ok(rows),
            _ => bail!("expected an array of {signal} from the Host"),
        }
    }

    pub fn summary(&self) -> serde_json::Value {
        let d = &self.descriptor;
        json!({"run_id":d.run_id, "pid":d.pid, "workspace":d.workspace,
            "ready":self.ready, "runtime":self.runtime, "resource_count":self.resources.len()})
    }

    pub async fn shutdown(&self) -> Result<()> {
        let file = sessions_dir()?.join(format!("{}.json", self.descriptor.run_id));
        timeout(Duration::from_secs(60), async {
            self.post(&["stop"], None).await?;
            // The Host unpublishes only after shutdown hooks and runtime cleanup.
            while file.try_exists()? {
                sleep(Duration::from_millis(100)).await;
            }
            Ok(())
        })
        .await
        .map_err(|_| output::error("timeout", "Host shutdown not confirmed within 60 seconds"))?
    }

    pub async fn wait(&self, name: &str, until: Condition, seconds: u64, json: bool) -> Result<()> {
        let wait = async {
            let mut rows = self.resources.clone();
            loop {
                let row = rows.iter().find(|r| r.name == name).ok_or_else(|| {
                    output::error("not_found", format!("unknown resource '{name}'"))
                })?;
                if until.matches(row) {
                    if json {
                        output::emit(
                            json!({"ok":true,"command":"wait","run_id":self.descriptor.run_id,
                            "resource":name,"status":row}),
                        )?;
                    } else {
                        println!("{}", resource_table(std::slice::from_ref(row)));
                    }
                    return Ok(());
                }
                sleep(Duration::from_millis(250)).await;
                let response = self
                    .client
                    .get(host_url(self.descriptor.address, &["resources"])?)
                    .bearer_auth(&self.descriptor.token)
                    .timeout(Duration::from_secs(4))
                    .send()
                    .await?;
                rows = checked(response).await?.json().await?;
            }
        };
        timeout(Duration::from_secs(seconds), wait)
            .await
            .map_err(|_| {
                output::error(
                    "timeout",
                    format!("timed out after {seconds}s waiting for '{name}' to become {until:?}"),
                )
            })?
    }
}

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub enum Condition {
    Ready,
    Running,
    Healthy,
    Stopped,
}

impl Condition {
    fn matches(self, row: &ResourceStatus) -> bool {
        let running = row.state.eq_ignore_ascii_case("running");
        let healthy = row.health == Some(tanzanite::HealthStatus::Healthy);
        match self {
            Self::Ready => running && (row.health.is_none() || healthy),
            Self::Running => running,
            Self::Healthy => running && healthy,
            Self::Stopped => row.state.eq_ignore_ascii_case("stopped"),
        }
    }
}

fn resource_pid(snapshot: &serde_json::Value, name: &str) -> Result<u32> {
    for row in snapshot.as_array().context("invalid Host resource list")? {
        let group = row["name"] == name;
        let replica = row["replicas"].get(name);
        if !group && replica.is_none() {
            continue;
        }
        ensure!(
            row["kind"] == "process",
            "'{name}' is not a local service process"
        );
        if let Some(state @ ("Stopping" | "Restarting" | "Starting")) = row["state"].as_str() {
            bail!("'{name}' is {state}, wait for the process to be running");
        }
        if group {
            if let Some(replicas) = row["replicas"].as_object().filter(|r| !r.is_empty()) {
                bail!(
                    "'{name}' has multiple replicas, choose one of: {}",
                    replicas.keys().cloned().collect::<Vec<_>>().join(", ")
                );
            }
        }
        let state = replica
            .unwrap_or(&row["state"])
            .as_str()
            .unwrap_or("unknown");
        ensure!(
            state == "Running",
            "'{name}' is {state}, expected a running process"
        );
        let pid = if group {
            &row["pid"]
        } else {
            &row["replica_pids"][name]
        };
        return pid
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|pid| *pid > 0)
            .with_context(|| {
                format!("no live PID for '{name}', check tanzanite ps --json and the Host version")
            });
    }
    bail!("unknown resource '{name}', check tanzanite ps --json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_targets_must_be_live_and_unambiguous() {
        let rows = serde_json::json!([
            {"name":"api","kind":"process","state":"Running","pid":15},
            {"name":"worker","kind":"process","replicas":{"worker-1":"Running","worker-2":"Stopped"},"replica_pids":{"worker-1":16,"worker-2":20}},
            {"name":"db","kind":"container","state":"Running","pid":17},
            {"name":"old","kind":"process","state":"Stopped","pid":18},
            {"name":"missing","kind":"process","state":"Running","pid":0},
            {"name":"busy","kind":"process","state":"Restarting","replicas":{"busy-1":"Running"},"replica_pids":{"busy-1":19}}
        ]);
        assert_eq!(resource_pid(&rows, "api").unwrap(), 15);
        assert_eq!(resource_pid(&rows, "worker-1").unwrap(), 16);
        for name in [
            "worker", "worker-2", "old", "db", "missing", "absent", "busy-1",
        ] {
            assert!(resource_pid(&rows, name).is_err(), "{name}");
        }
    }

    #[test]
    fn ps_appends_health_only_when_reported_and_preserves_existing_columns() {
        let worker: ResourceStatus = serde_json::from_value(serde_json::json!({
            "name": "worker", "kind": "process", "state": "Running", "pid": 13, "endpoints": {}
        }))
        .unwrap();
        let original = resource_table(std::slice::from_ref(&worker));
        assert!(original.lines().next().unwrap().ends_with("  ENDPOINTS"));
        assert!(original.lines().nth(1).unwrap().ends_with("13  "));

        let api = ResourceStatus {
            name: "api".into(),
            endpoints: [("http".into(), "127.0.0.1:8000".into())].into(),
            health: Some(tanzanite::HealthStatus::Unhealthy),
            health_message: Some("HTTP 503".into()),
            ..worker.clone()
        };
        let table = resource_table(&[worker, api]);
        let mut lines = table.lines();
        assert!(lines.next().unwrap().ends_with("  HEALTH"));
        assert!(lines
            .next()
            .unwrap()
            .split_whitespace()
            .eq(["worker", "process", "Running", "13", "-", "-"]));
        assert!(lines.next().unwrap().split_whitespace().eq([
            "api",
            "process",
            "Running",
            "13",
            "http=127.0.0.1:8000",
            "Unhealthy"
        ]));
        assert_eq!(lines.next(), Some("  HTTP 503"));
    }

    #[test]
    fn resource_name_is_one_path_segment() {
        let address = "127.0.0.1:12345".parse().unwrap();
        let url = host_url(address, &["resources", "../stop?x#y", "start"]).unwrap();
        assert_eq!(
            url.as_str(),
            "http://127.0.0.1:12345/v1/resources/..%2Fstop%3Fx%23y/start"
        );
    }
}

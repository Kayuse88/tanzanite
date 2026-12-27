//! Run the local Docker or Podman CLI directly. Never remove a resource by
//! name alone. Only container IDs obtained from create and private session
//! labels are eligible for teardown.
use std::collections::{BTreeMap, BTreeSet};
use std::net::{Ipv4Addr, SocketAddr};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use tokio::process::Command;
use tokio::sync::Mutex;
use tokio::task::JoinSet;
use tokio::time::timeout;
use tokio_util::task::TaskTracker;

use super::Logs;
use crate::host::parameters::Parameters;
use spec::{array, field, matches_config, published_ports};

mod spec;
#[cfg(test)]
mod tests;

const SESSION: &str = "dev.tanzanite.session";
const OWNER: &str = "dev.tanzanite.owner";

#[derive(Clone)]
pub(super) struct Engine(Arc<Inner>);

struct Inner {
    cli: &'static str,
    parameters: Arc<Parameters>,
    label: String,
    network: OnceLock<Network>,
    built: Mutex<BTreeSet<String>>,
    mutations: TaskTracker,
}

struct Network {
    name: String,
    host: Ipv4Addr,
}

pub(super) struct Container {
    engine: Engine,
    id: String,
    persistent: bool,
    pub(super) ports: BTreeMap<u16, SocketAddr>,
    readers: JoinSet<()>,
}

impl Engine {
    pub(super) async fn detect(parameters: Arc<Parameters>) -> Result<Self> {
        let candidates: &[&str] = match std::env::var("TANZANITE_CONTAINER_RUNTIME").as_deref() {
            Ok("docker") => &["docker"],
            Ok("podman") => &["podman"],
            Err(std::env::VarError::NotPresent) => &["docker", "podman"],
            _ => bail!("TANZANITE_CONTAINER_RUNTIME must be docker or podman"),
        };
        let mut errors = Vec::new();
        for cli in candidates {
            let engine = Self::new(cli, parameters.clone());
            match timeout(
                Duration::from_secs(10),
                engine.run(&mut engine.command("info")),
            )
            .await
            {
                Ok(Ok(_)) => return Ok(engine),
                Ok(Err(error)) => errors.push(format!("{error:#}")),
                Err(_) => errors.push(format!("{cli} info timed out")),
            }
        }
        bail!(
            "start a local Docker or Podman engine for this app: {}",
            errors.join(", ")
        )
    }

    fn new(cli: &'static str, parameters: Arc<Parameters>) -> Self {
        Self(Arc::new(Inner {
            cli,
            parameters,
            label: format!("{SESSION}={}", uuid::Uuid::new_v4()),
            network: OnceLock::new(),
            built: Mutex::new(BTreeSet::new()),
            mutations: TaskTracker::new(),
        }))
    }

    fn command(&self, verb: &str) -> Command {
        let mut cmd = Command::new(self.0.cli);
        self.0.parameters.remove_sources(&mut cmd);
        cmd.env_remove("TANZANITE_BUNDLED_CLI")
            .arg(verb)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        cmd
    }

    async fn run(&self, cmd: &mut Command) -> Result<String> {
        let cli = self.0.cli;
        let verb = cmd
            .as_std()
            .get_args()
            .next()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        // Builds and image pulls can take minutes. The Host controls the
        // resource startup deadline. A wait runs for the container's lifetime.
        let output = match verb.as_str() {
            "build" | "wait" | "create" => cmd.output().await,
            _ => timeout(Duration::from_secs(20), cmd.output())
                .await
                .with_context(|| format!("{cli} {verb} timed out"))?,
        }
        .with_context(|| format!("run {cli} {verb}"))?;
        if !output.status.success() {
            let error = self
                .0
                .parameters
                .redactor
                .redact(&String::from_utf8_lossy(&output.stderr));
            let detail: String = error.trim().chars().take(1024).collect();
            bail!("{cli} {verb} failed ({}): {detail}", output.status);
        }
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    }

    async fn inspect(&self, kind: &str, name: &str) -> Result<Value> {
        let text = self.run(self.command(kind).args(["inspect", name])).await?;
        let mut objects: Vec<Value> =
            serde_json::from_str(&text).context("decode engine inspection")?;
        objects.pop().context("empty engine inspection")
    }

    pub(super) async fn network(&self, name: &str, persistent: bool) -> Result<()> {
        let engine = self.clone();
        let name = name.to_owned();
        self.0
            .mutations
            .spawn(async move { engine.create_network(name, persistent).await })
            .await?
    }

    async fn create_network(&self, name: String, persistent: bool) -> Result<()> {
        let label = if persistent {
            format!("{OWNER}={name}")
        } else {
            self.0.label.clone()
        };
        let network = if persistent {
            self.inspect("network", &name).await.ok()
        } else {
            None
        };
        let info = match network {
            Some(info) => {
                ensure!(
                    info["Labels"][OWNER] == name || info["labels"][OWNER] == name,
                    "network '{name}' already exists and is not owned by this Host"
                );
                info
            }
            None => {
                self.run(
                    self.command("network")
                        .args(["create", "--label", &label, &name]),
                )
                .await?;
                self.inspect("network", &name).await?
            }
        };
        // Docker Desktop forwards host-gateway to host loopback. On a local
        // Linux bridge, listen on that bridge's gateway only, never 0.0.0.0.
        let host = info
            .pointer("/IPAM/Config/0/Gateway")
            .or_else(|| info.pointer("/subnets/0/gateway"))
            .and_then(Value::as_str)
            .and_then(|ip| ip.parse::<Ipv4Addr>().ok())
            .filter(|ip| {
                cfg!(target_os = "linux")
                    && !ip.is_unspecified()
                    && std::net::TcpListener::bind((*ip, 0)).is_ok()
            })
            .unwrap_or(Ipv4Addr::LOCALHOST);
        ensure!(
            self.0.network.set(Network { name, host }).is_ok(),
            "duplicate session network"
        );
        Ok(())
    }

    pub(super) fn host_ip(&self) -> Ipv4Addr {
        self.0.network.get().map_or(Ipv4Addr::LOCALHOST, |n| n.host)
    }

    async fn build(&self, image: &str, build: &Value) -> Result<()> {
        // All replicas share the same image and build context.
        let mut built = self.0.built.lock().await;
        if built.contains(image) {
            return Ok(());
        }
        let mut cmd = self.command("build");
        cmd.args([
            "--quiet",
            "--tag",
            image,
            "--file",
            field(build, "dockerfile")?,
        ]);
        if let Some(stage) = build["stage"].as_str() {
            cmd.args(["--target", stage]);
        }
        for arg in array(build, "args") {
            cmd.arg("--build-arg")
                .arg(format!("{}={}", field(arg, "name")?, field(arg, "value")?));
        }
        self.run(cmd.arg(field(build, "context")?)).await?;
        built.insert(image.to_owned());
        Ok(())
    }

    pub(super) async fn launch(
        &self,
        instance: &str,
        spec: &Value,
        logs: Logs,
    ) -> Result<Container> {
        if let Some(build) = spec.get("build") {
            self.build(field(spec, "image")?, build).await?;
        }
        let engine = self.clone();
        let spec = spec.clone();
        let name = spec["containerName"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("tanzanite-{instance}-{}", uuid::Uuid::new_v4().simple()));
        // A cancelled CLI create can still succeed in the daemon. Track the
        // whole mutation until we have an ID and can account for its teardown.
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.0.mutations.spawn(async move {
            let result = engine.launch_inner(&name, &spec, logs).await;
            if let Err(Ok(mut container)) = tx.send(result) {
                let _ = container.remove().await;
            }
        });
        rx.await.context("container launch interrupted")?
    }

    async fn launch_inner(&self, name: &str, spec: &Value, logs: Logs) -> Result<Container> {
        let persistent = spec["persistent"] == true;
        let previous = if persistent {
            self.inspect("container", name).await.ok()
        } else {
            None
        };
        let (id, running) = match previous {
            Some(info) => {
                ensure!(
                    info["Config"]["Labels"][OWNER] == name,
                    "container '{name}' already exists and is not owned by this Host"
                );
                ensure!(matches_config(spec, &info),
                    "persistent container '{name}' has different settings, reconcile it before restarting");
                (
                    field(&info, "Id")?.to_owned(),
                    info["State"]["Running"] == true,
                )
            }
            None => {
                let (mut command, _env_file) = self.create_command(spec, name, persistent)?;
                let id = self.run(&mut command).await?;
                ensure!(
                    !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit()),
                    "invalid container ID"
                );
                (id, false)
            }
        };
        let mut container = Container {
            engine: self.clone(),
            id,
            persistent,
            ports: BTreeMap::new(),
            readers: JoinSet::new(),
        };
        if let Err(error) = container.attach(spec, running, logs).await {
            let _ = container.remove().await;
            return Err(error);
        }
        Ok(container)
    }

    pub(super) async fn shutdown(&self) -> Result<()> {
        self.0.mutations.close();
        timeout(Duration::from_secs(120), self.0.mutations.wait())
            .await
            .context("timed out waiting for container operations")?;
        // Also covers a dropped receiver between a successful launch and the
        // Host taking ownership. A new UUID is used for every Engine instance.
        let filter = format!("label={}", self.0.label);
        let containers = self
            .run(
                self.command("ps")
                    .args(["-aq", "--no-trunc", "--filter", &filter]),
            )
            .await?;
        for id in containers.lines() {
            self.run(self.command("rm").args(["-fv", id])).await?;
        }
        let networks = self
            .run(
                self.command("network")
                    .args(["ls", "-q", "--filter", &filter]),
            )
            .await?;
        for id in networks.lines() {
            self.run(self.command("network").args(["rm", id])).await?;
        }
        Ok(())
    }
}

impl Container {
    async fn attach(&mut self, spec: &Value, running: bool, logs: Logs) -> Result<()> {
        if !running {
            self.engine
                .run(self.engine.command("start").arg(&self.id))
                .await?;
        }
        let info = self.engine.inspect("container", &self.id).await?;
        self.ports = published_ports(spec, &info)?;
        let mut child = self
            .engine
            .command("logs")
            .args(["--follow", &self.id])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("follow container logs")?;
        let stdout = child.stdout.take().context("missing container stdout")?;
        let stderr = child.stderr.take().context("missing container stderr")?;
        self.readers.spawn(async move {
            let _ = tokio::join!(
                logs.stdout.pump(stdout),
                logs.stderr.pump(stderr),
                child.wait()
            );
        });
        Ok(())
    }

    pub(super) async fn wait(&mut self) -> Result<i32> {
        let code = self
            .engine
            .run(self.engine.command("wait").arg(&self.id))
            .await?;
        self.drain().await;
        code.parse().context("invalid container exit code")
    }

    async fn drain(&mut self) {
        if timeout(Duration::from_secs(2), self.readers.join_next())
            .await
            .is_err()
        {
            self.readers.shutdown().await;
        }
    }

    pub(super) async fn stop(&mut self) -> Result<()> {
        self.engine
            .run(self.engine.command("stop").args(["--time", "5", &self.id]))
            .await?;
        self.drain().await;
        Ok(())
    }

    pub(super) async fn remove(&mut self) -> Result<()> {
        if self.persistent {
            self.readers.shutdown().await;
            return Ok(());
        }
        // Give services a chance to flush mounted data on normal shutdown.
        // A failed stop must not prevent removal of a session container.
        if !self.readers.is_empty() {
            let _ = self.stop().await;
        }
        self.readers.shutdown().await;
        self.engine
            .run(self.engine.command("rm").args(["-fv", &self.id]))
            .await?;
        Ok(())
    }
}

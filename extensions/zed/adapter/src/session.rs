//! The session descriptor and its control token stay inside this process.
use std::{
    env, fs,
    net::{Ipv4Addr, SocketAddrV4},
    num::{NonZeroU16, NonZeroU32},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::Context;
use anyhow::{bail, ensure, Result};
use reqwest::{redirect::Policy, Client, Method, Response, StatusCode};
use serde::Deserialize;
use tokio::task::JoinSet;
use uuid::Uuid;

pub fn runtime_dir() -> Result<PathBuf> {
    let root = if let Some(dir) = env::var_os("TANZANITE_RUNTIME_DIR") {
        PathBuf::from(dir)
    } else {
        #[cfg(unix)]
        {
            env::var_os("XDG_RUNTIME_DIR")
                .map(|dir| PathBuf::from(dir).join("tanzanite"))
                .unwrap_or_else(|| {
                    env::temp_dir()
                        .join(format!("tanzanite-{}", rustix::process::getuid().as_raw()))
                })
        }
        #[cfg(windows)]
        {
            PathBuf::from(env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is unavailable")?)
                .join("Tanzanite")
                .join("run")
        }
    };
    ensure!(root.is_absolute(), "TANZANITE_RUNTIME_DIR must be absolute");
    Ok(root)
}

fn check_private(path: &Path, directory: bool) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    let valid = if directory {
        meta.is_dir()
    } else {
        meta.is_file()
    };
    #[cfg(unix)]
    let valid = {
        use std::os::unix::fs::MetadataExt;
        valid && meta.uid() == rustix::process::getuid().as_raw() && meta.mode() & 0o077 == 0
    };
    ensure!(
        valid,
        "Expected a private session path at {}",
        path.display()
    );
    Ok(())
}

#[derive(Deserialize)]
pub struct Session {
    run_id: String,
    address: SocketAddrV4,
    token: String,
    pid: NonZeroU32,
    workspace: PathBuf,
}

fn valid_id(id: &str) -> bool {
    id.len() == 36 && Uuid::parse_str(id).is_ok()
}

fn sessions(root: &Path, workspace: &Path, run_id: Option<&str>) -> Result<Vec<Session>> {
    if let Some(id) = run_id {
        ensure!(valid_id(id), "Set runId to the UUID printed by the Host");
    }
    let dir = root.join("sessions");
    if !dir.try_exists()? {
        return Ok(Vec::new());
    }
    check_private(root, true)?;
    check_private(&dir, true)?;
    let workspace = workspace.canonicalize()?;
    // Descriptors can disappear at any point during enumeration.
    Ok(fs::read_dir(dir)?
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            let id = path.file_name()?.to_str()?.strip_suffix(".json")?;
            if !valid_id(id) || run_id.is_some_and(|run| run != id) {
                return None;
            }
            check_private(&path, false).ok()?;
            let session: Session = serde_json::from_slice(&fs::read(&path).ok()?).ok()?;
            (session.run_id == id
                && valid_id(&session.token)
                && *session.address.ip() == Ipv4Addr::LOCALHOST
                && session.workspace.canonicalize().ok()? == workspace)
                .then_some(session)
        })
        .collect())
}

pub fn owned(workspace: &Path, run_id: &str) -> Result<Option<Session>> {
    Ok(sessions(&runtime_dir()?, workspace, Some(run_id))?.pop())
}

#[derive(Deserialize)]
pub struct Snapshot {
    version: u8,
    run_id: String,
    targets: Vec<Target>,
}

#[derive(Deserialize)]
struct Target {
    kind: String,
    name: String,
    resource: Option<String>,
    language: String,
    debug: Option<DebugInfo>,
    pid: NonZeroU32,
    #[serde(rename = "program")]
    _program: String,
}

#[derive(Debug, Deserialize)]
struct DebugInfo {
    id: String,
    adapter: String,
    port: Option<NonZeroU16>,
}

/// Only adapters for matching languages on an owned local process are automatic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Rust(u32),
    Go(u16),
    Python(u16),
    JavaScript(u16),
}

impl Target {
    fn backend(&self) -> Option<Backend> {
        let info = self.debug.as_ref()?;
        if self.kind != "process" || !valid_id(&info.id) {
            return None;
        }
        match (self.language.as_str(), info.adapter.as_str(), info.port) {
            ("rust", "lldb", None) => Some(Backend::Rust(self.pid.get())),
            ("go", "delve", Some(port)) => Some(Backend::Go(port.get())),
            ("python", "debugpy", Some(port)) => Some(Backend::Python(port.get())),
            ("javascript", "node", Some(port)) => Some(Backend::JavaScript(port.get())),
            _ => None,
        }
    }
}

impl Session {
    async fn control(&self, method: Method, route: &str) -> Result<Response> {
        let response = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(4))
            .build()?
            .request(method, format!("http://{}/v1/{route}", self.address))
            .bearer_auth(&self.token)
            .send()
            .await?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND && route == "debug/targets" {
            bail!("Rebuild the Host with a Tanzanite version that supports /v1/debug/targets");
        }
        ensure!(
            status.is_success(),
            "Host control request failed ({status})"
        );
        Ok(response)
    }

    pub async fn stop(&self) -> Result<()> {
        // Zed can stop the coordinator and its LLDB child concurrently.
        // Their shutdown requests may race with descriptor removal.
        if let Err(error) = self.control(Method::POST, "stop").await {
            if owned(&self.workspace, &self.run_id)?.is_some() {
                return Err(error);
            }
        }
        Ok(())
    }

    pub async fn wait_for_cleanup(&self) -> Result<()> {
        // The Host removes its descriptor after the runtime finishes shutdown.
        while owned(&self.workspace, &self.run_id)?.is_some() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok(())
    }

    pub async fn targets(self) -> Result<Snapshot> {
        let mut response = self.control(Method::GET, "debug/targets").await?;
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                data.len() + chunk.len() <= 8 * 1024 * 1024,
                "Host response too large"
            );
            data.extend_from_slice(&chunk);
        }
        self.snapshot(&data)
    }

    fn snapshot(&self, data: &[u8]) -> Result<Snapshot> {
        let snapshot: Snapshot = serde_json::from_slice(data)
            .map_err(|_| anyhow::anyhow!("Invalid Host debug target response"))?;
        ensure!(
            snapshot.version == 1
                && snapshot.run_id == self.run_id
                && snapshot
                    .targets
                    .iter()
                    .any(|t| t.kind == "host" && t.pid == self.pid)
                && snapshot.targets.iter().all(|t| !t.name.is_empty()
                    && (t.kind == "host" || (t.kind == "process" && t.resource.is_some()))),
            "Unexpected debug target response from the Host"
        );
        Ok(snapshot)
    }
}

impl Snapshot {
    pub fn has_javascript(&self) -> bool {
        self.targets.iter().any(|t| t.language == "javascript")
    }

    pub fn resources(&self) -> impl Iterator<Item = (&str, &str)> {
        self.targets.iter().filter_map(|t| {
            t.backend()?;
            Some((t.name.as_str(), t.debug.as_ref()?.id.as_str()))
        })
    }

    // A resource may have restarted since the coordinator requested this session.
    pub fn backend(&self, resource: &str, id: &str) -> Result<Backend> {
        self.targets
            .iter()
            .find(|t| t.name == resource && t.debug.as_ref().is_some_and(|info| info.id == id))
            .and_then(Target::backend)
            .context("This resource is no longer waiting for this debugger")
    }

    fn select(&self, resource: Option<&str>) -> Result<u32> {
        let mut matches = self.targets.iter().filter(|target| match resource {
            Some(name) => target.kind == "process" && target.name == name,
            None => target.kind == "host",
        });
        let Some(target) = matches.next() else {
            let replicas: Vec<_> = self
                .targets
                .iter()
                .filter(|t| t.resource.as_deref() == resource)
                .map(|t| t.name.as_str())
                .collect();
            ensure!(
                replicas.is_empty(),
                "Choose an exact replica from {}",
                replicas.join(", ")
            );
            bail!(
                "No running local process named {}",
                resource.unwrap_or("Host")
            );
        };
        ensure!(matches.next().is_none(), "Ambiguous debug target");
        ensure!(
            matches!(target.language.as_str(), "rust" | "native"),
            "Use a {} debugger for {}",
            target.language,
            target.name
        );
        Ok(target.pid.get())
    }
}

pub async fn attach(workspace: &Path, run_id: Option<&str>, resource: Option<&str>) -> Result<u32> {
    // Probe concurrently so stale descriptors cannot delay each other.
    let mut probes = JoinSet::new();
    for session in sessions(&runtime_dir()?, workspace, run_id)? {
        probes.spawn(session.targets());
    }
    let mut active = Vec::new();
    let mut failure = None;
    while let Some(result) = probes.join_next().await {
        match result? {
            Ok(snapshot) => active.push(snapshot),
            Err(e) => {
                if !e
                    .downcast_ref::<reqwest::Error>()
                    .is_some_and(reqwest::Error::is_connect)
                {
                    failure = Some(e);
                }
            }
        }
    }
    match active.as_slice() {
        [session] => session.select(resource),
        [] => Err(failure.unwrap_or_else(|| {
            anyhow::anyhow!(
                "No active Tanzanite Host in this workspace. Start or resume the Host first."
            )
        })),
        _ => {
            let mut runs: Vec<_> = active.iter().map(|s| s.run_id.as_str()).collect();
            runs.sort_unstable();
            bail!("Multiple Hosts. Set runId to one of {}", runs.join(", "))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn automatic_attach_checks_run_instance_and_backend() {
        let rust = Uuid::new_v4().to_string();
        let js = Uuid::new_v4().to_string();
        let py = Uuid::new_v4().to_string();
        let go = Uuid::new_v4().to_string();
        let snapshot: Snapshot = serde_json::from_value(json!({
            "version": 1, "run_id": "test", "targets": [
                {"kind":"host", "name":"host", "language":"rust", "pid":1, "program":"demo"},
                {"kind":"process", "name":"api-2", "resource":"api", "language":"rust", "pid":2, "program":"api",
                    "debug":{"id":rust, "adapter":"lldb"}},
                {"kind":"process", "name":"web", "resource":"web", "language":"javascript", "pid":3, "program":"node",
                    "debug":{"id":js, "adapter":"node", "port":8000}},
                {"kind":"process", "name":"jobs", "resource":"jobs", "language":"python", "pid":4, "program":"python",
                    "debug":{"id":py, "adapter":"debugpy", "port":9000}},
                {"kind":"process", "name":"other", "resource":"other", "language":"python", "pid":5, "program":"other",
                    "debug":{"id":Uuid::new_v4().to_string(), "adapter":"node", "port":8000}},
                {"kind":"process", "name":"manual", "resource":"manual", "language":"rust", "pid":6, "program":"manual"},
                {"kind":"process", "name":"worker", "resource":"worker", "language":"go", "pid":7, "program":"dlv",
                    "debug":{"id":go, "adapter":"delve", "port":12345}},
                {"kind":"process", "name":"missing", "resource":"missing", "language":"go", "pid":8, "program":"dlv",
                    "debug":{"id":Uuid::new_v4().to_string(), "adapter":"delve"}},
                {"kind":"process", "name":"wrong", "resource":"wrong", "language":"rust", "pid":9, "program":"wrong",
                    "debug":{"id":Uuid::new_v4().to_string(), "adapter":"delve", "port":12345}}
            ]
        })).unwrap();
        assert_eq!(snapshot.resources().count(), 4);
        assert_eq!(snapshot.backend("worker", &go).unwrap(), Backend::Go(12345));
        assert!(snapshot.backend("worker", &rust).is_err());
        assert!(snapshot.select(Some("worker")).is_err());
        assert_eq!(snapshot.backend("api-2", &rust).unwrap(), Backend::Rust(2));
        assert_eq!(
            snapshot.backend("web", &js).unwrap(),
            Backend::JavaScript(8000)
        );
        assert_eq!(
            snapshot.backend("jobs", &py).unwrap(),
            Backend::Python(9000)
        );
        assert!(snapshot.backend("api", &rust).is_err());
        assert!(snapshot.backend("api-2", &js).is_err());
        assert!(snapshot
            .backend("jobs", &Uuid::new_v4().to_string())
            .is_err());
    }

    #[test]
    fn rejects_wrong_run_or_stale_host_pid() -> Result<()> {
        let session = Session {
            run_id: Uuid::new_v4().to_string(),
            token: Uuid::new_v4().to_string(),
            pid: NonZeroU32::new(42).unwrap(),
            address: "127.0.0.1:1234".parse()?,
            workspace: PathBuf::new(),
        };
        let mut snapshot = json!({
            "version": 1, "run_id": session.run_id, "targets": [
                {"kind":"host", "name":"host", "language":"rust", "pid":42, "program":"demo"}
            ]
        });
        assert_eq!(
            session
                .snapshot(&serde_json::to_vec(&snapshot)?)?
                .select(None)?,
            42
        );
        snapshot["targets"][0]["pid"] = json!(43);
        assert!(session.snapshot(&serde_json::to_vec(&snapshot)?).is_err());
        snapshot["targets"][0]["pid"] = json!(42);
        snapshot["run_id"] = json!(Uuid::new_v4().to_string());
        assert!(session.snapshot(&serde_json::to_vec(&snapshot)?).is_err());
        Ok(())
    }

    #[test]
    fn selects_host_and_exact_native_replica_names() {
        let snapshot: Snapshot = serde_json::from_value(json!({
            "version": 1, "run_id": "test", "targets": [
                {"kind":"host", "name":"host", "language":"rust", "pid":1, "program":"demo"},
                {"kind":"process", "name":"host", "resource":"host", "language":"native", "pid":2, "program":"worker"},
                {"kind":"process", "name":"api-2", "resource":"api", "language":"rust", "pid":3, "program":"api"},
                {"kind":"process", "name":"jobs", "resource":"jobs", "language":"python", "pid":4, "program":"python"}
            ]
        })).unwrap();
        assert_eq!(snapshot.select(None).unwrap(), 1);
        assert_eq!(snapshot.select(Some("host")).unwrap(), 2);
        assert_eq!(snapshot.select(Some("api-2")).unwrap(), 3);
        assert!(snapshot
            .select(Some("api"))
            .unwrap_err()
            .to_string()
            .contains("api-2"));
        assert!(snapshot.select(Some("jobs")).is_err());
        assert!(snapshot.select(Some("missing")).is_err());
    }

    #[test]
    fn only_discovers_private_local_descriptors_for_this_workspace() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().join("sessions");
        fs::create_dir(&dir)?;
        #[cfg(unix)]
        for path in [root.path(), &dir] {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
        }
        let run = Uuid::new_v4().to_string();
        let mut descriptor = json!({
            "pid": 42, "workspace": root.path(), "run_id": run,
            "token": Uuid::new_v4().to_string(), "address": "127.0.0.1:1234"
        });
        let path = dir.join(format!("{run}.json"));
        tempfile::NamedTempFile::new_in(&dir)?.persist(&path)?;
        fs::write(&path, descriptor.to_string())?;
        let discover = || sessions(root.path(), root.path(), Some(&run));
        assert_eq!(discover()?.len(), 1);
        assert!(sessions(root.path(), &dir, None)?.is_empty());
        assert!(sessions(root.path(), root.path(), Some("invalid")).is_err());
        descriptor["address"] = json!("192.0.2.1:1234");
        fs::write(&path, descriptor.to_string())?;
        assert!(discover()?.is_empty());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o755))?;
            assert!(discover().is_err());
        }
        Ok(())
    }
}

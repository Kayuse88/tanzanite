//! Debug adapters run on the same machine as the services. Only use paths
//! selected by the local editor or a local tool installation.
use std::{
    env, fs,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncWrite, BufReader},
    net::TcpStream,
    process::{Child, Command},
    sync::mpsc::Receiver,
    time::timeout,
};

use crate::{protocol::packets, target};

fn adapters_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    let data = PathBuf::from(env::var_os("HOME")?).join("Library/Application Support/Zed");
    #[cfg(windows)]
    let data = PathBuf::from(env::var_os("LOCALAPPDATA")?).join("Zed");
    #[cfg(not(any(windows, target_os = "macos")))]
    let data = env::var_os("FLATPAK_XDG_DATA_HOME")
        .or_else(|| env::var_os("XDG_DATA_HOME"))
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))?
        .join("zed");
    Some(data.join("debug_adapters"))
}

pub fn debugpy_path() -> Option<PathBuf> {
    let dir = adapters_dir()?.join("Debugpy");
    dir.join("debugpy/__init__.py").is_file().then_some(dir)
}

fn on_path(file: &str) -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(file))
        .find(|path| executable(path))
}

fn executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    path.is_file()
}

fn installed_js_debug(dir: &Path) -> Option<PathBuf> {
    fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("JavaScript_")
        })
        .map(|entry| entry.path().join("js-debug/src/dapDebugServer.js"))
        .filter(|path| path.is_file())
        .max_by_key(|path| path.metadata().and_then(|m| m.modified()).ok())
}

pub fn js_debug() -> Option<PathBuf> {
    let path = if let Some(file) = env::var_os("TANZANITE_JS_DEBUG_DAP") {
        let path = PathBuf::from(file);
        path.is_file().then_some(path)?
    } else {
        adapters_dir()
            .and_then(|dir| installed_js_debug(&dir.join("JavaScript")))
            .or_else(|| {
                on_path(if cfg!(windows) {
                    "js-debug-adapter.exe"
                } else {
                    "js-debug-adapter"
                })
            })?
    };
    if is_script(&path) {
        node()?;
    } else if !executable(&path) {
        return None;
    }
    Some(path)
}

fn node() -> Option<PathBuf> {
    on_path(if cfg!(windows) { "node.exe" } else { "node" })
}

fn is_script(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|s| s.to_str()),
        Some("js" | "cjs" | "mjs")
    )
}

fn spawn(cmd: &mut Command) -> std::io::Result<Child> {
    for key in target::RESERVED {
        cmd.env_remove(key);
    }
    cmd.stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
}

fn start_lldb() -> Result<Child> {
    let launch = |cmd: &mut Command| spawn(cmd.stdin(Stdio::piped()));
    if let Some(path) = env::var_os("TANZANITE_LLDB_DAP") {
        return launch(&mut Command::new(path)).context("Cannot start the configured lldb-dap");
    }
    let result = launch(&mut Command::new("lldb-dap"));
    #[cfg(target_os = "macos")]
    let result = match result {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            launch(Command::new("xcrun").arg("lldb-dap"))
        }
        other => other,
    };
    result.context("Cannot start lldb-dap. Install LLVM or set lldbPath.")
}

pub struct Connection {
    pub input: Box<dyn AsyncWrite + Unpin>,
    pub output: Receiver<Result<Value>>,
    pub child: Option<Child>,
    pub js_port: Option<u16>,
}

impl Connection {
    pub fn lldb() -> Result<Self> {
        let mut child = start_lldb()?;
        Ok(Self {
            input: Box::new(child.stdin.take().context("missing LLDB stdin")?),
            output: packets(child.stdout.take().context("missing LLDB stdout")?),
            child: Some(child),
            js_port: None,
        })
    }

    async fn tcp(port: u16) -> Result<Self> {
        ensure!(port > 0, "Invalid debugger port");
        let connection = TcpStream::connect((Ipv4Addr::LOCALHOST, port));
        let stream = timeout(Duration::from_secs(5), connection)
            .await
            .context("Timed out connecting to local debug adapter")?
            .context("Cannot reach local debug adapter")?;
        stream.set_nodelay(true)?;
        let (reader, writer) = stream.into_split();
        Ok(Self {
            input: Box::new(writer),
            output: packets(reader),
            child: None,
            js_port: None,
        })
    }

    pub async fn go(port: u16, message: &mut Value) -> Result<Self> {
        // The Host already started Delve with the executable and arguments.
        // Its "remote" mode attaches to that target over the local DAP socket.
        message["arguments"] = json!({
            "name": "Go", "type":"go", "request":"attach",
            "mode":"remote", "stopOnEntry":false
        });
        Self::tcp(port).await
    }

    pub async fn python(port: u16, message: &mut Value) -> Result<Self> {
        message["arguments"] = json!({
            "name": "Python", "type":"debugpy", "request":"attach",
            "connect":{"host":"127.0.0.1","port":port},
            "subProcess":false
        });
        Self::tcp(port).await
    }

    pub async fn javascript(port: u16, root: &Path, message: &mut Value) -> Result<Self> {
        let (server, child) = if let Some(port) = message["arguments"].get("__tanzaniteJs") {
            // vscode-js-debug asks for another DAP session for the actual
            // Node target. Reuse its server and opaque pending-target ID.
            let port: u16 = serde_json::from_value(port.clone())?;
            let id = message["arguments"]["__pendingTargetId"]
                .as_str()
                .filter(|id| !id.is_empty())
                .context("Missing pending JavaScript target")?;
            message["arguments"] = json!({
                "name":message["arguments"]["name"],"type":"pwa-node",
                "request":"attach","__pendingTargetId":id,
            });
            (port, None)
        } else {
            message["arguments"] = json!({
                "type": "pwa-node", "request":"attach", "name":"Node",
                "address":"127.0.0.1","port":port,"continueOnAttach":true,
                "restart":false,"cwd":root,"__workspaceFolder":root,
                "skipFiles":["<node_internals>/**"]
            });
            let (port, child) = timeout(Duration::from_secs(15), start_js_debug())
                .await
                .context("Timed out starting vscode-js-debug")??;
            (port, Some(child))
        };
        let mut connection = Self::tcp(server).await?;
        connection.child = child;
        connection.js_port = Some(server);
        Ok(connection)
    }

    pub async fn finish(self) -> Result<()> {
        let Some(mut child) = self.child else {
            return Ok(());
        };
        drop(self.input);
        if self.js_port.is_some() {
            // The standalone JS debug server keeps listening after a detach.
            child.kill().await?;
        } else {
            let status = timeout(Duration::from_secs(3), child.wait())
                .await
                .context("LLDB did not exit")??;
            ensure!(status.success(), "LLDB exited with {status}");
        }
        Ok(())
    }
}

async fn start_js_debug() -> Result<(u16, Child)> {
    let path = js_debug().context("Install vscode-js-debug or set TANZANITE_JS_DEBUG_DAP")?;
    let mut command = if is_script(&path) {
        let mut command = Command::new(node().context("Node.js is needed to run vscode-js-debug")?);
        command.arg(path);
        command
    } else {
        Command::new(path)
    };
    // Let the OS choose the port. Only accept the address printed by our child.
    let mut child = spawn(command.args(["0", "127.0.0.1"]).stdin(Stdio::null()))?;
    let mut lines = BufReader::new(child.stdout.take().context("missing js-debug output")?).lines();
    while let Some(line) = lines.next_line().await? {
        if let Some(port) = line
            .trim()
            .strip_prefix("Debug server listening at 127.0.0.1:")
        {
            let port = port.parse::<u16>().context("Invalid js-debug port")?;
            tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
            return Ok((port, child));
        }
    }
    anyhow::bail!("vscode-js-debug exited without opening a loopback port")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn finds_zed_js_debug_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir
            .path()
            .join("JavaScript_1.2.3/js-debug/src/dapDebugServer.js");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "").unwrap();
        assert_eq!(installed_js_debug(dir.path()).unwrap(), path);
    }
}

//! Native stdio adapter for Zed. LLDB owns the debugger protocol except for
//! target selection and the lifetime of a Tanzanite launch.
mod project;
mod protocol;
mod session;
mod target;

use std::{collections::VecDeque, env, path::Path, process::Stdio, time::Duration};

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use tokio::{
    io::{self, AsyncWriteExt},
    process::{Child, ChildStdin, Command},
    sync::mpsc::Receiver,
    time::timeout,
};

use protocol::{packets, send};
use target::Target;

fn start_lldb() -> Result<Child> {
    let spawn = |cmd: &mut Command| {
        for key in target::RESERVED {
            cmd.env_remove(key);
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
    };
    if let Some(path) = env::var_os("TANZANITE_LLDB_DAP") {
        return spawn(&mut Command::new(path)).context("Cannot start the configured lldb-dap");
    }
    let result = spawn(&mut Command::new("lldb-dap"));
    #[cfg(target_os = "macos")]
    let result = match result {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            spawn(Command::new("xcrun").arg("lldb-dap"))
        }
        other => other,
    };
    result.context("Cannot start lldb-dap. Install LLVM or set lldbPath.")
}

async fn interrupted() -> Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate())?;
        tokio::select! {
            _ = term.recv() => {}
            result = tokio::signal::ctrl_c() => result?,
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await?;
    Ok(())
}

struct Bridge {
    input: ChildStdin,
    output: Receiver<Result<Value>>,
    target: Target,
    last_request: u64,
    last_response: u64,
}

impl Bridge {
    async fn reject(&mut self, message: &Value, error: &str) -> Result<()> {
        self.last_response += 1;
        send(
            &mut io::stdout(),
            &json!({
                "type":"response", "seq":self.last_response, "request_seq":message["seq"],
                "command":message["command"], "success":false, "message":error,
                "body":{"error":{"id":1, "format":error, "showUser":true}},
            }),
        )
        .await
    }

    async fn run(&mut self, root: &Path) -> Result<Option<Value>> {
        let mut editor = packets(io::stdin());
        let mut queued = VecDeque::new();
        let mut stdout = io::stdout();
        loop {
            let mut message = tokio::select! {
                response = self.output.recv() => {
                    let Some(mut response) = response.transpose()? else { return Ok(None) };
                    self.last_response = response["seq"].as_u64().unwrap_or(self.last_response);
                    if response["type"] == "response" && response["command"] == "initialize" && response["body"].is_object() {
                        // Restart would reuse a stale run ID and bypass Cargo.
                        response["body"]["supportsRestartRequest"] = json!(false);
                        response["body"]["supportsTerminateRequest"] = json!(false);
                    }
                    send(&mut stdout, &response).await?;
                    continue;
                }
                request = async {
                    match queued.pop_front() {
                        Some(request) => Some(Ok(request)),
                        None => editor.recv().await,
                    }
                } => {
                    let Some(request) = request.transpose()? else { return Ok(None) };
                    request
                }
            };
            self.last_request = message["seq"].as_u64().unwrap_or(self.last_request);
            if message["type"] != "request" {
                send(&mut self.input, &message).await?;
                continue;
            }
            match message["command"].as_str() {
                Some("disconnect") => return Ok(Some(message)),
                Some("restart" | "terminate") => {
                    self.reject(
                        &message,
                        "Disconnect the debugger before starting a new session.",
                    )
                    .await?;
                }
                Some("launch" | "attach") => {
                    if !matches!(self.target, Target::Pending) {
                        self.reject(&message, "Start a new session to change the target.")
                            .await?;
                        continue;
                    }
                    // Zed may disconnect while Cargo is still building. Dropping
                    // the future also stops Cargo, before any Host can launch.
                    let outcome = {
                        let prepare = target::prepare(root, &mut message);
                        tokio::pin!(prepare);
                        loop {
                            tokio::select! {
                                next = editor.recv() => {
                                    let Some(next) = next.transpose()? else { return Ok(None) };
                                    if next["type"] == "request" && next["command"] == "disconnect" {
                                        return Ok(Some(next));
                                    }
                                    anyhow::ensure!(queued.len() < 16, "Too many requests before launch");
                                    queued.push_back(next);
                                }
                                result = &mut prepare => break result,
                            }
                        }
                    };
                    match outcome {
                        Ok(target) => self.target = target,
                        Err(error) => {
                            self.reject(&message, &format!("{error:#}")).await?;
                            continue;
                        }
                    }
                    send(&mut self.input, &message).await?;
                }
                _ => send(&mut self.input, &message).await?,
            }
        }
    }

    async fn disconnect(&mut self, packet: Option<Value>) -> Result<()> {
        let explicit = packet.is_some();
        let mut request = packet.unwrap_or_else(|| {
            json!({
                "type":"request", "command":"disconnect","seq":self.last_request.saturating_add(1),
            })
        });
        let owned = self.target.disconnect(&mut request)?;
        send(&mut self.input, &request).await?;
        self.input.shutdown().await?;
        let drain = async {
            while let Some(message) = self.output.recv().await {
                let message = message?;
                if message["type"] == "response" && message["command"] == "disconnect" {
                    return Ok(message);
                }
                if explicit {
                    send(&mut io::stdout(), &message).await?;
                }
            }
            bail!("LLDB exited before acknowledging disconnect");
        };
        let shutdown = async {
            if let Some(session) = owned {
                session.stop().await?;
            }
            Ok::<_, anyhow::Error>(())
        };
        // The client can close the adapter as soon as it receives the reply.
        let (reply, stopped) = tokio::join!(drain, shutdown);
        stopped?;
        if explicit {
            send(&mut io::stdout(), &reply?).await?;
        }
        Ok(())
    }
}

async fn serve() -> Result<()> {
    let root = env::current_dir()?;
    let mut lldb = start_lldb()?;
    let mut bridge = Bridge {
        input: lldb.stdin.take().context("Missing LLDB stdin")?,
        output: packets(lldb.stdout.take().context("Missing LLDB stdout")?),
        target: Target::Pending,
        last_request: 0,
        last_response: 0,
    };
    let result = tokio::select! {
        result = bridge.run(&root) => result,
        result = interrupted() => result.map(|_| None),
    };
    let reply = timeout(
        Duration::from_secs(6),
        bridge.disconnect(result.as_ref().ok().cloned().flatten()),
    )
    .await;
    drop(bridge);
    let status = timeout(Duration::from_secs(3), lldb.wait()).await;
    result?;
    reply.context("Debugger shutdown timed out")??;
    let status = status.context("LLDB did not exit")??;
    anyhow::ensure!(status.success(), "LLDB exited with {status}");
    Ok(())
}

fn main() -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(serve());
    // Zed can leave stdin open after the disconnect response.
    runtime.shutdown_background();
    result
}

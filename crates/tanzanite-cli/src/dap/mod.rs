//! A single stdio session. LLDB handles debugging, including reverse requests.
//! Tanzanite resolves only explicitly marked launch and attach targets.
mod protocol;
mod setup;
mod target;

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::{bail, Context, Result};
use clap::{Args, Subcommand};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncRead, BufReader},
    process::{Child, Command},
    sync::mpsc,
    time::timeout,
};

use tanzanite::Runtime;

const HOST: &str = "tanzanite:host";
const RESOURCE: &str = "tanzanite:resource:";

#[derive(Args, Default)]
pub struct Options {
    #[command(subcommand)]
    action: Option<Action>,
    /// LLDB DAP executable (defaults to TANZANITE_LLDB_DAP or lldb-dap)
    #[arg(long, global = true, value_name = "PATH")]
    adapter: Option<PathBuf>,
    /// Attach to a specific running Host session
    #[arg(long)]
    run: Option<String>,
    /// Host binary target to build on launch
    #[arg(long, global = true)]
    bin: Option<String>,
    /// Runtime to use when launching a Host
    #[arg(long, global = true, value_name = "rust|microsoft")]
    runtime: Option<Runtime>,
}

#[derive(Subcommand)]
enum Action {
    /// Create local editor profiles without replacing existing files
    Setup(setup::Setup),
}

fn start(options: &Options) -> Result<Child> {
    let path = options
        .adapter
        .clone()
        .or_else(|| std::env::var_os("TANZANITE_LLDB_DAP").map(PathBuf::from));
    let spawn = |command: &mut Command| {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .env_remove("TANZANITE_CLI_PARENT")
            .env_remove("TANZANITE_PUBLISH_MODE")
            .env_remove("TANZANITE_PUBLISH_DIR")
            .kill_on_drop(true)
            .spawn()
    };
    if let Some(path) = path {
        return spawn(&mut Command::new(&path))
            .with_context(|| format!("start LLDB DAP adapter {}", path.display()));
    }
    let child = spawn(&mut Command::new("lldb-dap"));
    #[cfg(target_os = "macos")]
    let child = match child {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            spawn(Command::new("xcrun").arg("lldb-dap"))
        }
        other => other,
    };
    child.context(
        "could not start lldb-dap, install LLVM or set TANZANITE_LLDB_DAP to its executable",
    )
}

// Keep partially read frames alive when the other direction becomes ready.
// A bounded queue lets the pipes apply backpressure to large variable dumps.
fn messages(input: impl AsyncRead + Unpin + Send + 'static) -> mpsc::Receiver<Result<Value>> {
    let (tx, rx) = mpsc::channel(1);
    tokio::spawn(async move {
        let mut input = BufReader::new(input);
        loop {
            let message = match protocol::read(&mut input).await {
                Ok(None) => break,
                Ok(Some(value)) => Ok(value),
                Err(error) => Err(error),
            };
            let done = message.is_err();
            if tx.send(message).await.is_err() || done {
                break;
            }
        }
    });
    rx
}

pub async fn run(manifest: Option<&Path>, options: Options) -> Result<i32> {
    if let Some(Action::Setup(setup)) = &options.action {
        anyhow::ensure!(
            options.run.is_none(),
            "--run only applies when attaching to an existing session"
        );
        setup::create(manifest, &options, setup)?;
        return Ok(0);
    }
    let mut child = start(&options)?;
    let mut target = target::Target::default();
    let mut backend = messages(child.stdout.take().context("missing lldb-dap stdout")?);
    let mut input = child.stdin.take().context("missing lldb-dap stdin")?;
    let mut last_request = 0;
    // Keep cancellation live during Cargo builds too. Dropping a pending build
    // cancels its child process, so a closed editor cannot launch a late Host.
    let result = tokio::select! {
        _ = crate::termination() => Ok(None),
        result = bridge(manifest, &options, &mut target, &mut input, &mut backend, &mut last_request) => result,
    };
    let explicit = matches!(result, Ok(Some(_)));
    let mut disconnect = match &result {
        Ok(Some(message)) => message.clone(),
        _ => json!({
            "seq": last_request.saturating_add(1),
            "type": "request", "command": "disconnect", "arguments": {}
        }),
    };
    target.disconnect(&mut disconnect);
    // Drain LLDB while the detached Host resumes and accepts its stop request.
    // Hold its final response until then, since editors may immediately exit.
    let finish = async {
        protocol::write(&mut input, &disconnect).await?;
        drop(input);
        while let Some(message) = backend.recv().await {
            let message = message?;
            if message["type"] == "response" && message["command"] == "disconnect" {
                return Ok(Some(message));
            }
            if explicit {
                protocol::write(&mut tokio::io::stdout(), &message).await?;
            }
        }
        Ok::<_, anyhow::Error>(None)
    };
    let (reply, ()) = tokio::join!(
        timeout(Duration::from_secs(5), finish),
        target.stop_owned_host()
    );
    drop(backend);
    let status = match timeout(Duration::from_secs(3), child.wait()).await {
        Ok(status) => status?,
        Err(_) => {
            child.kill().await?;
            result?;
            bail!("lldb-dap timed out during shutdown");
        }
    };
    result?;
    if explicit {
        let reply = reply
            .context("lldb-dap disconnect timed out")??
            .context("lldb-dap exited without acknowledging disconnect")?;
        protocol::write(&mut tokio::io::stdout(), &reply).await?;
    }
    Ok(crate::exit_code(status))
}

async fn bridge(
    manifest: Option<&Path>,
    options: &Options,
    target: &mut target::Target,
    input: &mut tokio::process::ChildStdin,
    backend: &mut mpsc::Receiver<Result<Value>>,
    last_request: &mut u64,
) -> Result<Option<Value>> {
    let mut client = messages(tokio::io::stdin());
    let mut output = tokio::io::stdout();
    let mut seq = 0;
    loop {
        let mut message = tokio::select! {
            message = backend.recv() => {
                let Some(message) = message else { return Ok(None) };
                let message = message.context("reading lldb-dap output")?;
                seq = message["seq"].as_u64().unwrap_or(seq);
                protocol::write(&mut output, &message).await?;
                continue;
            }
            message = client.recv() => {
                let Some(message) = message else { return Ok(None) };
                message.context("reading editor request")?
            }
        };
        *last_request = message["seq"].as_u64().unwrap_or(*last_request);
        if message["type"] == "request" {
            match message["command"].as_str() {
                Some("launch" | "attach") => {
                    if let Err(error) = target.prepare(&mut message, manifest, options).await {
                        let detail = format!("{error:#}");
                        let response = json!({
                            "seq": seq.saturating_add(1), "type": "response", "command": message["command"],
                            "request_seq": message["seq"], "success": false, "message": detail,
                            "body":{"error":{"id":1,"format":detail,"showUser":true}}
                        });
                        protocol::write(&mut output, &response).await?;
                        return Err(error);
                    }
                    if client.is_closed() {
                        return Ok(None);
                    }
                }
                Some("disconnect") => return Ok(Some(message)),
                _ => {}
            }
        }
        protocol::write(input, &message).await?;
    }
}

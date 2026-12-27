use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::time::{sleep, timeout};

use crate::{bundle, exit_code, output, project, session, termination, RunOptions};

pub async fn run(manifest: Option<&Path>, options: RunOptions, json: bool) -> Result<i32> {
    let runtime = options.runtime.selected()?;
    let shutdown = termination();
    tokio::pin!(shutdown);
    let host = tokio::select! {
        biased;
        signal = &mut shutdown => {
            let code = signal?;
            if json {
                output::report("run", &output::error("interrupted", "Host build interrupted"));
            }
            return Ok(code);
        },
        host = project::build(manifest, options.bin.as_deref()) => host?,
    };
    let id = uuid::Uuid::new_v4().to_string();
    let mut command = Command::new(&host.executable);
    if options.open {
        command
            .env("TANZANITE_DASHBOARD", "1")
            .env("TANZANITE_DASHBOARD_OPEN", "1");
    } else if options.no_dashboard {
        command
            .env("TANZANITE_DASHBOARD", "0")
            .env("TANZANITE_DASHBOARD_OPEN", "0");
    } else if options.no_open || options.detach || json {
        command.env("TANZANITE_DASHBOARD_OPEN", "0");
    }
    if let Some(runtime) = runtime {
        command.env("TANZANITE_RUNTIME", runtime.to_string());
    }
    bundle::configure_host(&mut command, runtime)?;
    command
        .current_dir(&host.directory)
        .env_remove("TANZANITE_PUBLISH_DIR")
        .env_remove("TANZANITE_PUBLISH_MODE")
        .env("TANZANITE_RUN_ID", &id)
        .env("TANZANITE_HOST_DIR", &host.directory)
        // Keep the original variable for projects written against the 0.1 CLI.
        .env("TANZANITE_APPHOST_DIR", &host.directory)
        .env("TANZANITE_WORKSPACE", &host.workspace)
        .env("TANZANITE_CLI_PARENT", "1")
        .stdin(Stdio::piped());
    if json || options.detach {
        // A detached process must never hold the caller's pipes open. Host
        // diagnostics can include a private dashboard URL, even on stderr.
        command.stdout(Stdio::null()).stderr(Stdio::null());
    }
    // Keep terminal signals on the CLI. Closing the inherited pipe requests
    // graceful shutdown even before the Host has published its local API.
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    command.creation_flags(0x0000_0200); // CREATE_NEW_PROCESS_GROUP
    let mut child = command
        .spawn()
        .with_context(|| format!("could not launch {}", host.executable.display()))?;
    let mut liveness = child.stdin.take().context("missing Host control pipe")?;
    let pid = child.id().context("Host has no process ID")?;
    if options.detach {
        let deadline = Duration::from_secs(options.timeout.unwrap_or(120));
        let startup = tokio::select! {
            biased;
            signal = &mut shutdown => Err(output::error("interrupted",
                format!("Host startup interrupted ({})", signal?))),
            status = child.wait() => Err(output::error("host_exited",format!(
                "Host exited before becoming ready ({}). Run in the foreground to inspect startup.", status?))),
            result = timeout(deadline, wait_for_startup(&host.workspace, &id, pid)) => {
                result.unwrap_or_else(|_| Err(output::error("timeout",
                    format!("Host startup timed out after {}s", deadline.as_secs()))))
            },
        };
        let session = match startup {
            Ok(session) => session,
            Err(error) => {
                drop(liveness);
                // Give the Host time to stop resources on EOF. A non-Host
                // executable may not implement the control pipe at all.
                if timeout(Duration::from_secs(10), child.wait())
                    .await
                    .is_err()
                {
                    // Don't interrupt a registered Host that's still tearing
                    // down resources or running user-defined shutdown hooks.
                    if tanzanite::sessions_dir()?
                        .join(format!("{id}.json"))
                        .try_exists()?
                    {
                        return Err(error.context(format!("Host {id} is still shutting down")));
                    }
                    child.kill().await?;
                }
                return Err(error);
            }
        };
        liveness.write_all(b"detach\n").await?;
        liveness.shutdown().await?;
        if json {
            let mut reply = session.summary();
            reply["ok"] = json!(true);
            reply["command"] = json!("run");
            reply["detached"] = json!(true);
            reply["resources"] = session.snapshot.clone();
            if let Err(error) = output::emit(reply) {
                // A caller that could not receive the run ID cannot own it.
                session.shutdown().await?;
                return Err(error);
            }
        } else {
            session.print_resources();
        }
        return Ok(0);
    }
    if json {
        output::emit(
            json!({"ok":true,"command":"run","event":"started","run_id":id,
            "pid":pid,"workspace":host.workspace}),
        )?;
    } else {
        eprintln!("Tanzanite run {id}");
    }
    let status = tokio::select! {
        result = child.wait() => result?,
        signal = &mut shutdown => {
            signal?;
            drop(liveness);
            child.wait().await?
        },
    };
    let code = exit_code(status);
    if json {
        let mut event = json!({"ok":status.success(),"command":"run","event":"exited","run_id":id,
            "exit_code":code});
        if !status.success() {
            event["error"] =
                json!({"code":"host_exited","message":format!("Host exited with {status}")});
        }
        output::emit(event)?;
    }
    Ok(code)
}

async fn wait_for_startup(workspace: &Path, id: &str, pid: u32) -> Result<session::ActiveSession> {
    let descriptor = tanzanite::sessions_dir()?.join(format!("{id}.json"));
    loop {
        if descriptor.try_exists()? {
            let host = session::select(Some(workspace), Some(id)).await?;
            anyhow::ensure!(
                host.descriptor.pid == pid,
                "unexpected Host PID for run {id}"
            );
            match host.ready {
                Some(true) => return Ok(host),
                Some(false) => {}
                None => {
                    return Err(output::error(
                        "unsupported_host",
                        "Rebuild the Host with a Tanzanite SDK that supports --detach.",
                    ))
                }
            }
        }
        sleep(Duration::from_millis(150)).await;
    }
}

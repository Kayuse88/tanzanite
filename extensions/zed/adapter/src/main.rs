//! One native Tanzanite DAP process per Zed session. Zed reuses the parent's
//! adapter binary and only supplies child configuration in launch/attach.
mod backends;
mod coordinator;
mod project;
mod protocol;
mod session;
mod target;

use std::{
    collections::{HashMap, VecDeque},
    env,
    path::Path,
    time::Duration,
};

use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use tokio::{
    io::{self, AsyncWriteExt},
    sync::mpsc::Receiver,
    time::timeout,
};
use uuid::Uuid;

use backends::Connection;
use protocol::{packets, send};
use session::Backend;
use target::Target;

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

fn auto_launch(initialize: &Value, message: &Value) -> bool {
    initialize["arguments"]["supportsStartDebuggingRequest"] == true
        && message["command"] == "launch"
        && message["arguments"]["__tanzaniteRun"].is_null()
        && message["arguments"]["noDebug"] != true
}

struct Bridge {
    backend: Connection,
    target: Target,
    profile: Value,
    seq: u64,
    last_request: u64,
    // The synthetic initialize and capabilities packets shift adapter sequence numbers.
    reverse: HashMap<u64, Value>,
}

impl Bridge {
    async fn prepare(root: &Path, message: &mut Value) -> Result<Self> {
        let profile = message["arguments"].clone();
        let run = profile
            .get("__tanzaniteRun")
            .map(|id| Uuid::parse_str(id.as_str().unwrap_or("")).context("Invalid debugger run ID"))
            .transpose()?;
        let (backend, target) = match (message["command"].as_str(), run) {
            (Some("attach"), Some(run)) => {
                let project =
                    project::Project::discover(root, profile["manifestPath"].as_str()).await?;
                let id = profile["__tanzaniteTarget"]
                    .as_str()
                    .context("Missing target identifier")?;
                let resource = profile["resource"].as_str().context("Missing resource")?;
                let snapshot = session::owned(&project.workspace, &run.to_string())?
                    .context("The original Host has stopped")?
                    .targets()
                    .await?;
                let mut target = Target::Attached;
                let backend = match snapshot.backend(resource, id)? {
                    Backend::Rust(pid) => {
                        message["arguments"] = json!({"pid":pid,"stopOnEntry":false});
                        // DCP delivers these to managed services during a
                        // stop/restart. Let the process handle them directly.
                        #[cfg(unix)]
                        {
                            message["arguments"]["postRunCommands"] =
                                json!(["process handle -p true -s false -n false SIGTERM SIGINT"]);
                        }
                        Connection::lldb()?
                    }
                    Backend::JavaScript(port) => {
                        Connection::javascript(port, root, message).await?
                    }
                    Backend::Python(port) => Connection::python(port, message).await?,
                    Backend::Go(port) => {
                        target = Target::Delve {
                            workspace: project.workspace,
                            run: run.to_string(),
                            instance: id.to_owned(),
                        };
                        Connection::go(port, message).await?
                    }
                };
                (backend, target)
            }
            _ => (
                Connection::lldb()?,
                target::prepare(root, message, run).await?,
            ),
        };
        Ok(Self {
            backend,
            target,
            profile,
            seq: 1,
            last_request: message["seq"].as_u64().unwrap_or(2),
            reverse: HashMap::new(),
        })
    }

    async fn emit(&mut self, mut packet: Value) -> Result<()> {
        self.seq += 1;
        if packet["type"] == "request" {
            self.reverse.insert(self.seq, packet["seq"].clone());
            if packet["command"] == "startDebugging" {
                let server = self
                    .backend
                    .js_port
                    .context("Unsupported nested debug adapter request")?;
                let config = &mut packet["arguments"]["configuration"];
                for key in [
                    "manifestPath",
                    "__tanzaniteRun",
                    "__tanzaniteTarget",
                    "resource",
                ] {
                    if let Some(value) = self.profile.get(key) {
                        config[key] = value.clone();
                    }
                }
                config["__tanzaniteJs"] = json!(server);
            }
        }
        packet["seq"] = json!(self.seq);
        send(&mut io::stdout(), &packet).await
    }

    async fn start(&mut self, response: Value, launch: &Value) -> Result<()> {
        if response["success"] != true {
            let text = response["message"]
                .as_str()
                .unwrap_or("Debugger initialization failed");
            self.emit(error_packet(launch, text)).await?;
            bail!("{text}");
        }
        let mut caps = response["body"].clone();
        if caps.is_object() {
            caps["supportsRestartRequest"] = json!(false);
            caps["supportsTerminateRequest"] = json!(false);
            caps["supportTerminateDebuggee"] = json!(false);
            self.emit(json!({
                "type":"event", "event":"capabilities", "body":{"capabilities":caps}
            }))
            .await?;
        }
        send(&mut self.backend.input, launch).await
    }

    async fn run(
        &mut self,
        initialize: &Value,
        launch: &Value,
        mut editor: Receiver<Result<Value>>,
        mut queued: VecDeque<Value>,
    ) -> Result<Option<Value>> {
        // The backend only becomes known after launch. Replay initialize and
        // report its precise capabilities over DAP once the adapter responds.
        send(&mut self.backend.input, initialize).await?;
        let mut initialized = false;
        let startup = tokio::time::sleep(Duration::from_secs(15));
        let target = self.target.clone();
        let retired = target.retired();
        tokio::pin!(startup, retired);
        loop {
            let mut message = tokio::select! {
                _ = &mut retired => {
                    self.emit(json!({"type":"event","event":"terminated"})).await?;
                    return Ok(None);
                }
                _ = &mut startup, if !initialized => {
                    self.emit(error_packet(launch, "Debugger initialization timed out")).await?;
                    return Ok(None);
                }
                response = self.backend.output.recv() => {
                    let Some(response) = response.transpose()? else {
                        if !initialized {
                            self.emit(error_packet(launch, "Debugger exited during initialization")).await?;
                        }
                        return Ok(None);
                    };
                    if response["type"] == "response" && response["command"] == "initialize" {
                        self.start(response, launch).await?;
                        initialized = true;
                    } else {
                        self.emit(response).await?;
                    }
                    continue;
                }
                request = async {
                    if initialized {
                        if let Some(next) = queued.pop_front() {
                            return Some(Ok(next));
                        }
                    }
                    editor.recv().await
                } => {
                    let Some(request) = request.transpose()? else { return Ok(None) };
                    request
                }
            };
            if message["type"] == "request" && message["command"] == "disconnect" {
                return Ok(Some(message));
            }
            if !initialized {
                ensure!(
                    queued.len() < 64,
                    "Too many messages before debugger initialization"
                );
                queued.push_back(message);
                continue;
            }
            self.last_request = message["seq"].as_u64().unwrap_or(self.last_request);
            if message["type"] == "response" {
                let seq = message["request_seq"]
                    .as_u64()
                    .context("Missing reverse response ID")?;
                message["request_seq"] = self
                    .reverse
                    .remove(&seq)
                    .context("Unknown reverse response ID")?;
            } else if message["type"] == "request"
                && matches!(
                    message["command"].as_str(),
                    Some("restart" | "terminate" | "launch" | "attach")
                )
            {
                self.emit(error_packet(
                    &message,
                    "Disconnect the session before changing the target.",
                ))
                .await?;
                continue;
            }
            send(&mut self.backend.input, &message).await?;
        }
    }

    async fn disconnect(&mut self, packet: Option<Value>) -> Result<()> {
        let explicit = packet.is_some();
        let mut request = packet.unwrap_or_else(|| {
            json!({
                "type":"request", "command":"disconnect","seq":self.last_request.saturating_add(1),
            })
        });
        let mut owned = self.target.disconnect(&mut request)?;
        if let Some(session) = &owned {
            // Keep LLDB and its console alive while a running Host reaps
            // Delve and DCP. A paused Host needs the detach below first.
            if matches!(
                timeout(Duration::from_millis(500), session.stop()).await,
                Ok(Ok(()))
            ) {
                let _ = timeout(Duration::from_secs(3), session.wait_for_cleanup()).await;
                owned = None;
            }
        }
        let drain = async {
            send(&mut self.backend.input, &request).await?;
            while let Some(message) = self.backend.output.recv().await {
                let message = message?;
                if message["type"] == "response" && message["command"] == "disconnect" {
                    return Ok(message);
                }
                if explicit {
                    self.emit(message).await?;
                }
            }
            bail!("Debugger exited before acknowledging disconnect");
        };
        let shutdown = async {
            if let Some(session) = owned {
                session.stop().await?;
            }
            Ok::<_, anyhow::Error>(())
        };
        let (reply, stopped) = tokio::join!(drain, shutdown);
        stopped?;
        if explicit {
            self.emit(reply?).await?;
        }
        self.backend.input.shutdown().await.ok();
        Ok(())
    }
}

fn error_packet(message: &Value, text: &str) -> Value {
    json!({"type":"response","seq":2,"request_seq":message["seq"],"command":message["command"],
        "success":false,"message":text,"body":{"error":{"id":1,"format":text,"showUser":true}}})
}

async fn serve() -> Result<()> {
    let root = env::current_dir()?;
    let mut editor = packets(io::stdin());
    let Some(init) = editor.recv().await.transpose()? else {
        return Ok(());
    };
    ensure!(
        init["command"] == "initialize",
        "Expected initialize request"
    );
    send(&mut io::stdout(), &json!({
        "type":"response","seq":1,"command":"initialize","request_seq":init["seq"],"success":true,
        "body":{"supportsConfigurationDoneRequest":true,"supportsConditionalBreakpoints":true,
            "supportsHitConditionalBreakpoints":true,"supportsLogPoints":true,
            "supportsEvaluateForHovers":true,"supportsSetVariable":true}
    })).await?;
    let Some(mut message) = editor.recv().await.transpose()? else {
        return Ok(());
    };
    if message["command"] == "disconnect" {
        return acknowledge(&message).await;
    }
    ensure!(
        matches!(message["command"].as_str(), Some("launch" | "attach")),
        "Expected launch or attach"
    );
    if auto_launch(&init, &message) {
        return coordinator::run(&root, message, editor).await;
    }
    let mut queued = VecDeque::new();
    let outcome = {
        let prepare = Bridge::prepare(&root, &mut message);
        tokio::pin!(prepare);
        loop {
            tokio::select! {
                next = editor.recv() => {
                    let Some(next) = next.transpose()? else { return Ok(()) };
                    if next["command"] == "disconnect" {
                        return acknowledge(&next).await;
                    }
                    ensure!(queued.len() < 64, "Too many messages before launch");
                    queued.push_back(next);
                }
                result = &mut prepare => break result,
                _ = interrupted() => return Ok(()),
            }
        }
    };
    let mut bridge = match outcome {
        Ok(bridge) => bridge,
        Err(error) => {
            send(
                &mut io::stdout(),
                &error_packet(&message, &format!("{error:#}")),
            )
            .await?;
            return Ok(());
        }
    };
    let result = tokio::select! {
        result = bridge.run(&init, &message, editor, queued) => result,
        result = interrupted() => result.map(|_| None),
    };
    let reply = timeout(
        Duration::from_secs(6),
        bridge.disconnect(result.as_ref().ok().cloned().flatten()),
    )
    .await;
    let status = bridge.backend.finish().await;
    result?;
    reply.context("Debugger shutdown timed out")??;
    status
}

async fn acknowledge(request: &Value) -> Result<()> {
    send(
        &mut io::stdout(),
        &json!({"type":"response","success":true,
        "seq":2,"command":"disconnect","request_seq":request["seq"]}),
    )
    .await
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_launches_one_coordinator_for_clients_with_child_sessions() {
        let init = json!({"arguments":{"supportsStartDebuggingRequest":true}});
        let launch = json!({"command":"launch","arguments":{}});
        assert!(auto_launch(&init, &launch));
        assert!(!auto_launch(&json!({"arguments":{}}), &launch));
        assert!(!auto_launch(&init, &json!({"command":"attach"})));
        assert!(!auto_launch(
            &init,
            &json!({"command":"launch","arguments":{"noDebug":true}})
        ));
        assert!(!auto_launch(
            &init,
            &json!({"command":"launch","arguments":{"__tanzaniteRun":"child"}})
        ));
    }
}

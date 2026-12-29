//! A parent DAP session represents one Host run. The Host and resources
//! are sibling sessions, so restarting a service leaves the Host attached
//! when Zed closes a parent after its last child exits.
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result};
use serde_json::{json, Value};
use tokio::{
    io,
    sync::mpsc::{self, Receiver},
    time::sleep,
};
use uuid::Uuid;

use crate::{backends, protocol::send, session, target};

struct Coordinator {
    id: String,
    workspace: PathBuf,
    profile: Value,
    seq: u64,
    pending: HashMap<u64, Option<String>>,
    launched: HashSet<String>,
}

impl Coordinator {
    async fn write(&mut self, mut packet: Value) -> Result<()> {
        self.seq += 1;
        packet["seq"] = json!(self.seq);
        send(&mut io::stdout(), &packet).await
    }

    async fn reply(&mut self, request: &Value, body: Value) -> Result<()> {
        self.write(json!({
            "type":"response","command":request["command"],
            "request_seq":request["seq"],"success":true,"body":body
        }))
        .await
    }

    async fn output(&mut self, message: &str) -> Result<()> {
        self.write(json!({"type":"event","event":"output",
            "body":{"category":"stderr","output":format!("{message}\n")}}))
            .await
    }

    fn configuration(&self, resource: Option<(&str, &str)>) -> Value {
        let mut config = if let Some((name, id)) = resource {
            let mut config = json!({
                "resource":name,
                "name":name,
                "__tanzaniteTarget":id,
            });
            if let Some(path) = self.profile.get("manifestPath") {
                config["manifestPath"] = path.clone();
            }
            config
        } else {
            let mut config = self.profile.clone();
            config["name"] = json!("Host");
            config
        };
        config["__tanzaniteRun"] = json!(self.id);
        config
    }

    async fn start_child(&mut self, resource: Option<(&str, &str)>) -> Result<()> {
        let configuration = self.configuration(resource);
        let request = if resource.is_some() {
            "attach"
        } else {
            "launch"
        };
        self.write(json!({
            "type":"request", "command":"startDebugging",
            "arguments":{"request":request,"configuration":configuration}
        }))
        .await?;
        self.pending
            .insert(self.seq, resource.map(|(name, _)| name.to_owned()));
        Ok(())
    }

    async fn accepted(&mut self, response: &Value) -> Result<bool> {
        let Some(resource) = response["request_seq"]
            .as_u64()
            .and_then(|id| self.pending.remove(&id))
        else {
            return Ok(true);
        };
        // Zed acknowledges a session before the debuggee is ready. Only
        // the Host snapshot can tell us when its resources are ready.
        if response["success"] != true {
            let name = resource.as_deref().unwrap_or("Host");
            self.output(&format!("Zed could not start the debugger for {name}"))
                .await?;
            return Ok(resource.is_some());
        }
        Ok(true)
    }

    async fn run(
        &mut self,
        launch: &Value,
        editor: &mut Receiver<Result<Value>>,
    ) -> Result<Option<Value>> {
        self.write(json!({"type":"event","event":"initialized"}))
            .await?;
        self.reply(launch, json!({})).await?;
        let (tx, mut changes) = mpsc::channel(1);
        let mut watcher = Some(tx);
        let mut missing_js = backends::js_debug().is_none();
        loop {
            let packet = tokio::select! {
                packet = editor.recv() => {
                    let Some(packet) = packet.transpose()? else { return Ok(None) };
                    packet
                }
                Some(change) = changes.recv() => {
                    match change {
                        Change::Snapshot(snapshot) => {
                            if missing_js && snapshot.has_javascript() {
                                missing_js = false;
                                self.output("Install vscode-js-debug in Zed or set jsDebugPath to enable JavaScript debugging.").await?;
                            }
                            for (resource, id) in snapshot.resources() {
                                if self.launched.insert(id.to_owned()) {
                                    self.start_child(Some((resource, id))).await?;
                                }
                            }
                        }
                        Change::Ended => return Ok(None),
                        Change::Warning(message) => self.output(&message).await?,
                    }
                    continue;
                }
            };
            if packet["type"] == "response" && packet["command"] == "startDebugging" {
                if !self.accepted(&packet).await? {
                    return Ok(None);
                }
                continue;
            }
            if packet["type"] != "request" {
                continue;
            }
            match packet["command"].as_str() {
                Some("disconnect" | "terminate") => return Ok(Some(packet)),
                Some("configurationDone") => {
                    self.reply(&packet, json!({})).await?;
                    if let Some(tx) = watcher.take() {
                        self.start_child(None).await?;
                        tokio::spawn(watch(self.workspace.clone(), self.id.clone(), tx));
                    }
                }
                Some("threads") => self.reply(&packet, json!({"threads":[]})).await?,
                Some("setBreakpoints" | "setFunctionBreakpoints" | "setExceptionBreakpoints") => {
                    self.reply(&packet, json!({"breakpoints":[]})).await?;
                }
                _ => {
                    self.write(json!({
                        "type":"response","command":packet["command"],
                        "request_seq":packet["seq"],"success":false,
                        "message":"Select a Host or resource session for this debugger command."
                    }))
                    .await?
                }
            }
        }
    }
}

enum Change {
    Snapshot(session::Snapshot),
    Ended,
    Warning(String),
}

// Keep the DAP loop responsive when LLDB stops the Host at a breakpoint.
async fn watch(workspace: PathBuf, id: String, tx: mpsc::Sender<Change>) {
    let mut registered = false;
    let mut failures = 0usize;
    while !tx.is_closed() {
        let snapshot: Result<Option<Change>> = async {
            match session::owned(&workspace, &id)? {
                Some(session) => {
                    registered = true;
                    Ok(Some(Change::Snapshot(session.targets().await?)))
                }
                None if registered => Ok(Some(Change::Ended)),
                None => Ok(None),
            }
        }
        .await;
        let change = match snapshot {
            Ok(change) => {
                failures = 0;
                change
            }
            Err(error) => {
                // A paused Host cannot answer requests. Its listener may
                // also disappear briefly before the descriptor on shutdown.
                if !error
                    .downcast_ref::<reqwest::Error>()
                    .is_some_and(|e| e.is_timeout())
                {
                    failures += 1;
                    if failures == 3 {
                        let message = format!("Cannot query Host debug targets: {error}");
                        if tx.send(Change::Warning(message)).await.is_err() {
                            return;
                        }
                    }
                }
                None
            }
        };
        if let Some(change) = change {
            if tx.send(change).await.is_err() {
                return;
            }
        }
        sleep(Duration::from_millis(300)).await;
    }
}

pub async fn run(root: &Path, launch: Value, mut editor: Receiver<Result<Value>>) -> Result<()> {
    let workspace = match target::workspace(root, &launch["arguments"]).await {
        Ok(workspace) => workspace,
        Err(error) => {
            return send(
                &mut io::stdout(),
                &super::error_packet(&launch, &format!("{error:#}")),
            )
            .await
        }
    };
    let mut parent = Coordinator {
        id: Uuid::new_v4().to_string(),
        workspace,
        profile: launch["arguments"].clone(),
        seq: 1,
        pending: HashMap::new(),
        launched: HashSet::new(),
    };
    let result = tokio::select! {
        result = parent.run(&launch, &mut editor) => result,
        signal = super::interrupted() => signal.map(|_| None),
    };
    if !matches!(&result, Ok(Some(packet)) if packet["arguments"]["terminateDebuggee"] == false) {
        if let Some(session) = session::owned(&parent.workspace, &parent.id)? {
            if let Err(error) = session.stop().await {
                eprintln!("Host shutdown request failed: {error}");
            }
        }
    }
    if let Some(request) = result.context("Debug coordinator failed")? {
        parent.reply(&request, json!({})).await?;
    }
    parent
        .write(json!({"type":"event","event":"terminated"}))
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_sessions_do_not_inherit_launch_environment_or_arguments() {
        let coordinator = Coordinator {
            id: Uuid::new_v4().to_string(),
            workspace: PathBuf::new(),
            profile: json!({"env":{"PASSWORD":"private"},"args":["private"],"manifestPath":"host/Cargo.toml"}),
            seq: 1,
            pending: HashMap::new(),
            launched: HashSet::new(),
        };
        let child = coordinator.configuration(Some(("web-2", "instance")));
        assert_eq!(child["manifestPath"], "host/Cargo.toml");
        assert_eq!(child["__tanzaniteRun"], coordinator.id);
        assert_eq!(child["resource"], "web-2");
        assert_eq!(child["__tanzaniteTarget"], "instance");
        assert!(!child.to_string().contains("private"));
        let host = coordinator.configuration(None);
        assert_eq!(host["name"], "Host");
        assert_eq!(host["env"]["PASSWORD"], "private");
    }
}

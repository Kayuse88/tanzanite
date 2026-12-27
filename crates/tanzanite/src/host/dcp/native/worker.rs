//! One task owns each running workload, including during a cancelled command.
//! Stop preserves its log buffers. Removal drains it before a name can be reused.
use anyhow::{Context, Result};
use serde_json::json;
use std::{net::SocketAddr, sync::Arc};
use tokio::sync::{mpsc, oneshot, Mutex};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::{containers::Container, Kind, Lease, Logs, Observation, Process, Routes};

pub(super) enum Workload {
    Process(Process),
    Container(Container),
}

impl Workload {
    async fn wait(&mut self) -> Result<i32> {
        match self {
            Self::Process(child) => child.wait().await,
            Self::Container(container) => container.wait().await,
        }
    }

    async fn stop(&mut self) -> Result<()> {
        match self {
            Self::Process(child) => child.stop().await,
            Self::Container(container) => container.stop().await,
        }
    }

    async fn remove(&mut self) -> Result<()> {
        match self {
            Self::Process(child) => child.stop().await,
            Self::Container(container) => container.remove().await,
        }
    }
}

pub(super) struct Worker {
    pub(super) logs: Logs,
    stop: mpsc::Sender<oneshot::Sender<Result<()>>>,
    remove: CancellationToken,
    task: Mutex<JoinHandle<Result<()>>>,
}

impl Worker {
    pub(super) fn start(
        name: String,
        mut workload: Workload,
        endpoints: Vec<(String, SocketAddr)>,
        routes: Vec<Routes>,
        leases: Vec<Lease>,
        logs: Logs,
        observed: Arc<Observation>,
    ) -> Self {
        let (kind, pid) = match &workload {
            Workload::Process(child) => (Kind::Executable, Some(child.pid)),
            Workload::Container(_) => (Kind::Container, None),
        };
        for (route, (_, address)) in routes.iter().zip(&endpoints) {
            route.add(&name, *address);
        }
        let mut object = json!({"metadata":{"name":name}, "status":{"state":"Running","pid":pid}});
        observed.update_local(kind, &name, Some(object.clone()), &endpoints);
        let (stop, mut commands) = mpsc::channel::<oneshot::Sender<Result<()>>>(1);
        let remove = CancellationToken::new();
        let cancelled = remove.clone();
        let output = logs.clone();
        let task = tokio::spawn(async move {
            let mut running = true;
            let mut leases = leases;
            loop {
                let reply = tokio::select! {
                    biased;
                    _ = cancelled.cancelled() => break,
                    command = commands.recv() => {
                        let Some(reply) = command else { break };
                        if !running {
                            let _ = reply.send(Ok(()));
                            continue;
                        }
                        if let Err(error) = workload.stop().await {
                            let _ = reply.send(Err(error));
                            continue;
                        }
                        object["spec"] = json!({"stop":true});
                        object["status"] = json!({"state":"Stopped"});
                        Some(reply)
                    }
                    result = workload.wait(), if running => {
                        object["status"] = match result {
                            Ok(code) => json!({"state":"Finished","exitCode":code}),
                            Err(error) => json!({"state":"Failed","message":error.to_string()}),
                        };
                        None
                    }
                };
                for route in &routes {
                    route.remove(&name);
                }
                leases.clear();
                running = false;
                output.close();
                observed.update_local(kind, &name, Some(object.clone()), &[]);
                if let Some(reply) = reply {
                    let _ = reply.send(Ok(()));
                }
            }
            for route in routes {
                route.remove(&name);
            }
            let result = workload.remove().await;
            output.close();
            observed.update_local(kind, &name, None, &[]);
            result
        });
        Self {
            logs,
            stop,
            remove,
            task: Mutex::new(task),
        }
    }

    pub(super) async fn stop(&self) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.stop
            .send(tx)
            .await
            .context("workload already removed")?;
        rx.await.context("workload supervisor stopped")?
    }

    pub(super) fn removing(&self) -> bool {
        self.remove.is_cancelled()
    }

    pub(super) async fn remove(&self) -> Result<()> {
        self.remove.cancel();
        // Borrow the handle so a resource timeout cannot detach the supervisor.
        (&mut *self.task.lock().await)
            .await
            .context("workload supervisor failed")?
    }
}

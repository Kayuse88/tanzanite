//! The in-process control plane. It owns only the workloads, listeners and
//! optional container engine of one Host session. No kubeconfig or API server.
mod containers;
mod logs;
mod process;
mod proxy;
mod worker;

use std::collections::{BTreeMap, BTreeSet};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use uuid::Uuid;

use super::Kind;
use crate::host::{backend::LogStream, observe::Observation, parameters::Parameters};
use crate::session::host_id;
use crate::{AppModel, EndpointTarget};
use containers::Engine;
use logs::Logs;
use process::Process;
use proxy::{Lease, Ports, Routes};
use worker::{Worker, Workload};

#[derive(Clone)]
pub(crate) struct Native(Arc<State>);

struct State {
    parameters: Arc<Parameters>,
    observed: Arc<Observation>,
    engine: Option<Engine>,
    ports: Ports,
    services: Mutex<BTreeMap<String, Routes>>,
    listeners: Mutex<Vec<JoinHandle<()>>>,
    workers: Mutex<BTreeMap<String, Arc<Worker>>>,
    errors: watch::Sender<Option<String>>,
}

impl Drop for State {
    fn drop(&mut self) {
        for task in self.listeners.get_mut().unwrap().drain(..) {
            task.abort();
        }
    }
}

impl Native {
    pub(crate) async fn start(
        model: &AppModel,
        containers: bool,
        parameters: Arc<Parameters>,
        observed: Arc<Observation>,
    ) -> Result<Self> {
        let engine = if containers {
            Some(Engine::detect(parameters.clone()).await?)
        } else {
            None
        };
        Ok(Self(Arc::new(State {
            parameters,
            observed,
            engine,
            ports: Ports::new(model),
            services: Mutex::default(),
            listeners: Mutex::default(),
            workers: Mutex::default(),
            errors: watch::Sender::new(None),
        })))
    }

    pub(crate) async fn monitor(&self) -> Result<()> {
        let mut receiver = self.0.errors.subscribe();
        let error = receiver.wait_for(Option::is_some).await?.clone();
        anyhow::bail!("{}", error.unwrap())
    }

    fn engine(&self) -> Result<&Engine> {
        self.0
            .engine
            .as_ref()
            .context("container engine unavailable")
    }

    fn routes(&self, service: &str) -> Result<Routes> {
        self.0
            .services
            .lock()
            .unwrap()
            .get(service)
            .cloned()
            .with_context(|| format!("missing service '{service}'"))
    }

    async fn listen(&self, ip: Ipv4Addr, routes: &Routes) -> Result<SocketAddr> {
        let (listener, lease) = self.0.ports.reserve(ip).await?;
        let address = listener.local_addr()?;
        let task = routes.listen(listener, lease, self.0.errors.clone());
        self.0.listeners.lock().unwrap().push(task);
        Ok(address)
    }

    pub(crate) async fn create_service(
        &self,
        name: &str,
        collector: Option<SocketAddr>,
    ) -> Result<()> {
        let routes = Routes::default();
        if let Some(address) = collector {
            routes.add(name, address);
        }
        let address = self.listen(Ipv4Addr::LOCALHOST, &routes).await?;
        self.0
            .services
            .lock()
            .unwrap()
            .insert(name.to_owned(), routes);
        self.0.observed.update_local(
            Kind::Service,
            name,
            Some(json!({
                "metadata":{"name": name},
                "status":{"effectiveAddress":address.ip(), "effectivePort":address.port()}
            })),
            &[],
        );
        Ok(())
    }

    pub(crate) async fn create_network(
        &self,
        id: Uuid,
        persistent_host: Option<&Path>,
    ) -> Result<()> {
        let suffix = persistent_host.map_or_else(|| id.to_string(), host_id);
        self.engine()?
            .network(&format!("tanzanite-{suffix}"), persistent_host.is_some())
            .await
    }

    pub(crate) async fn create_tunnels(
        &self,
        servers: &BTreeSet<String>,
    ) -> Result<BTreeMap<String, u16>> {
        let ip = self.engine()?.host_ip();
        let mut ports = BTreeMap::new();
        for server in servers {
            // Desktop engines forward the host gateway to loopback. A local
            // bridge needs an additional listener on its own gateway address.
            let address = if ip.is_loopback() {
                self.0
                    .observed
                    .front(server)?
                    .context("missing published service")?
            } else {
                self.listen(ip, &self.routes(server)?).await?
            };
            ports.insert(server.clone(), address.port());
        }
        Ok(ports)
    }

    pub(crate) async fn create_executable(
        &self,
        name: &str,
        program: &Path,
        args: &[String],
        cwd: &Path,
        env: &[(String, String)],
        ports: &[(String, EndpointTarget)],
    ) -> Result<()> {
        self.finish_previous_removal(name).await?;
        let mut env = env.to_owned();
        let mut reservations = Vec::new();
        let mut leases = Vec::new();
        let mut endpoints = Vec::new();
        for (service, target) in ports {
            let port = match target {
                EndpointTarget::Fixed(port) => *port,
                EndpointTarget::Dynamic { port_env } => {
                    let (socket, lease) = self.0.ports.reserve(Ipv4Addr::LOCALHOST).await?;
                    let port = lease.port;
                    reservations.push(socket);
                    leases.push(lease);
                    env.push((port_env.clone(), port.to_string()));
                    port
                }
            };
            endpoints.push((
                service.clone(),
                SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
            ));
        }
        let logs = Logs::new(self.0.parameters.redactor.clone());
        // Child applications bind their own sockets. Release the reservations
        // immediately before spawning, with no suspension in between.
        drop(reservations);
        let process = Process::spawn(program, args, cwd, &env, &self.0.parameters, logs.clone())?;
        self.register(name, Workload::Process(process), endpoints, leases, logs)
    }

    pub(crate) async fn create_container(
        &self,
        name: &str,
        producers: &[Value],
        spec: &Value,
    ) -> Result<()> {
        self.finish_previous_removal(name).await?;
        let logs = Logs::new(self.0.parameters.redactor.clone());
        let container = self.engine()?.launch(name, spec, logs.clone()).await?;
        let mut endpoints = Vec::new();
        for producer in producers {
            let service = producer["serviceName"]
                .as_str()
                .context("missing container service")?;
            let port = u16::try_from(
                producer["port"]
                    .as_u64()
                    .context("missing container port")?,
            )?;
            let address = container
                .ports
                .get(&port)
                .context("missing container port binding")?;
            endpoints.push((service.to_owned(), *address));
        }
        self.register(
            name,
            Workload::Container(container),
            endpoints,
            Vec::new(),
            logs,
        )
    }

    // A restart deadline can expire while the supervisor drains the previous
    // workload. Its observation may already be gone when the user retries.
    async fn finish_previous_removal(&self, name: &str) -> Result<()> {
        if self.worker(name).is_ok_and(|worker| worker.removing()) {
            self.delete_workload(name).await?;
        }
        Ok(())
    }

    fn register(
        &self,
        name: &str,
        workload: Workload,
        endpoints: Vec<(String, SocketAddr)>,
        leases: Vec<Lease>,
        logs: Logs,
    ) -> Result<()> {
        let routes = endpoints
            .iter()
            .map(|(service, _)| self.routes(service))
            .collect::<Result<Vec<_>>>()?;
        let mut workers = self.0.workers.lock().unwrap();
        ensure!(
            !workers.contains_key(name),
            "workload '{name}' is already running"
        );
        let worker = Worker::start(
            name.to_owned(),
            workload,
            endpoints,
            routes,
            leases,
            logs,
            self.0.observed.clone(),
        );
        workers.insert(name.to_owned(), Arc::new(worker));
        Ok(())
    }

    fn worker(&self, name: &str) -> Result<Arc<Worker>> {
        self.0
            .workers
            .lock()
            .unwrap()
            .get(name)
            .cloned()
            .with_context(|| format!("workload '{name}' is not registered"))
    }

    pub(crate) fn log(&self, name: &str, source: &str, follow: bool) -> Result<LogStream> {
        Ok(self.worker(name)?.logs.stream(source, follow))
    }

    pub(crate) async fn stop_workload(&self, name: &str) -> Result<()> {
        self.worker(name)?.stop().await
    }

    pub(crate) async fn delete_workload(&self, name: &str) -> Result<()> {
        // A failed replica start may leave only part of the group registered.
        let Ok(worker) = self.worker(name) else {
            return Ok(());
        };
        let result = worker.remove().await;
        self.0.workers.lock().unwrap().remove(name);
        result
    }

    pub(crate) async fn shutdown(&self) -> Result<()> {
        let listeners = std::mem::take(&mut *self.0.listeners.lock().unwrap());
        for listener in listeners {
            listener.abort();
            let _ = listener.await;
        }
        let workers = std::mem::take(&mut *self.0.workers.lock().unwrap());
        let results =
            futures_util::future::join_all(workers.into_iter().map(|(name, worker)| async move {
                worker
                    .remove()
                    .await
                    .with_context(|| format!("remove workload '{name}'"))
            }))
            .await;
        if let Some(engine) = &self.0.engine {
            engine.shutdown().await?;
        }
        results.into_iter().collect()
    }
}

//! Session lifetime and the operations shared by both local control planes.
//! Orchestration, readiness, discovery and the dashboard stay in the Host.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Result};
use axum::body::Bytes;
use futures_util::{stream::BoxStream, StreamExt, TryStreamExt};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::dcp::{native::Native, DcpClient, DcpSession, DcpStartCancelled, Kind};
use super::observe::Observation;
use super::parameters::Parameters;
use crate::{AppModel, EndpointTarget, ResourceKindSpec, Runtime};

pub(super) enum Session {
    Microsoft(Box<DcpSession>),
    Rust(Native),
}

#[derive(Clone)]
pub(crate) enum Client {
    Microsoft(DcpClient),
    Rust(Native),
}

impl Session {
    pub(super) async fn start(
        runtime: Runtime,
        directory: &Path,
        model: &AppModel,
        parameters: &Arc<Parameters>,
        observed: &Arc<Observation>,
        stop: &CancellationToken,
    ) -> Result<Self> {
        let containers = model
            .resources
            .iter()
            .any(|r| matches!(r.kind, ResourceKindSpec::Container { .. }));
        match runtime {
            Runtime::Microsoft => {
                let dcp = DcpSession::start_cancelable(
                    directory,
                    containers,
                    parameters,
                    stop.cancelled(),
                )
                .await?;
                Ok(Self::Microsoft(Box::new(dcp)))
            }
            Runtime::Rust => tokio::select! {
                biased;
                _ = stop.cancelled() => Err(DcpStartCancelled.into()),
                result = Native::start(model, containers, parameters.clone(), observed.clone()) => result.map(Self::Rust),
            },
        }
    }

    pub(super) fn client(&self) -> Client {
        match self {
            Self::Microsoft(dcp) => Client::Microsoft(dcp.client()),
            Self::Rust(native) => Client::Rust(native.clone()),
        }
    }

    pub(super) async fn monitor(&mut self) -> Result<()> {
        match self {
            Self::Microsoft(dcp) => loop {
                if let Some(status) = dcp.try_exit()? {
                    bail!("DCP exited unexpectedly ({status})");
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            },
            Self::Rust(native) => native.monitor().await,
        }
    }

    pub(super) async fn shutdown(&mut self) -> Result<()> {
        match self {
            Self::Microsoft(dcp) => dcp.shutdown().await,
            Self::Rust(native) => native.shutdown().await,
        }
    }
}

pub(super) type LogStream = BoxStream<'static, std::io::Result<Bytes>>;

impl Client {
    pub(super) fn watch(&self, observed: &Arc<Observation>, model: &AppModel) -> JoinSet<()> {
        match self {
            Self::Microsoft(dcp) => observed.start(dcp, model),
            // The in-process supervisor publishes directly into the same snapshot.
            Self::Rust(_) => JoinSet::new(),
        }
    }

    pub(super) async fn create_service(&self, name: &str) -> Result<()> {
        match self {
            Self::Microsoft(dcp) => dcp.create_service(name).await,
            Self::Rust(native) => native.create_service(name, None).await,
        }
    }

    pub(super) async fn collector_service(&self, name: &str, address: SocketAddr) -> Result<()> {
        match self {
            Self::Microsoft(dcp) => dcp.collector_service(name, address).await,
            Self::Rust(native) => native.create_service(name, Some(address)).await,
        }
    }

    pub(super) async fn create_network(
        &self,
        id: Uuid,
        persistent_host: Option<&Path>,
    ) -> Result<()> {
        match self {
            Self::Microsoft(dcp) => dcp.create_network(id, persistent_host).await,
            Self::Rust(native) => native.create_network(id, persistent_host).await,
        }
    }

    pub(super) async fn create_tunnels(
        &self,
        servers: &BTreeSet<String>,
    ) -> Result<BTreeMap<String, u16>> {
        match self {
            Self::Microsoft(dcp) => dcp.create_tunnels(servers).await,
            Self::Rust(native) => native.create_tunnels(servers).await,
        }
    }

    pub(super) async fn create_executable(
        &self,
        name: &str,
        program: &Path,
        args: &[String],
        cwd: &Path,
        env: &[(String, String)],
        ports: &[(String, EndpointTarget)],
    ) -> Result<()> {
        match self {
            Self::Microsoft(dcp) => {
                dcp.create_executable(name, program, args, cwd, env, ports)
                    .await
            }
            Self::Rust(native) => {
                native
                    .create_executable(name, program, args, cwd, env, ports)
                    .await
            }
        }
    }

    pub(super) async fn stop_workload(&self, kind: Kind, name: &str) -> Result<()> {
        match self {
            Self::Microsoft(dcp) => dcp.stop_workload(kind, name).await,
            Self::Rust(native) => native.stop_workload(name).await,
        }
    }

    pub(super) async fn delete_workload(&self, kind: Kind, name: &str) -> Result<()> {
        match self {
            Self::Microsoft(dcp) => dcp.delete_workload(kind, name).await,
            Self::Rust(native) => native.delete_workload(name).await,
        }
    }

    pub(super) async fn log(
        &self,
        kind: Kind,
        name: &str,
        source: &str,
        follow: bool,
    ) -> Result<LogStream> {
        match self {
            Self::Microsoft(dcp) => {
                let response = dcp.log(kind, name, source, follow).await?;
                Ok(dcp
                    .redactor()
                    .stream(response)
                    .map_err(std::io::Error::other)
                    .boxed())
            }
            Self::Rust(native) => native.log(name, source, follow),
        }
    }
}

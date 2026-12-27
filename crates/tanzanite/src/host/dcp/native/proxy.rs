//! A service owns its published listener for the session, even while its
//! producers are stopped. New connections rotate across the current replicas.
use std::collections::{BTreeMap, BTreeSet};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};

use crate::{AppModel, EndpointTarget, ResourceKindSpec};

/// The OS selects free ports. Remember dynamic assignments until the owning
/// workload exits, including the gap between spawning and binding in a child.
#[derive(Clone)]
pub(super) struct Ports(Arc<Mutex<BTreeSet<u16>>>);

impl Ports {
    pub(super) fn new(model: &AppModel) -> Self {
        let fixed = model
            .resources
            .iter()
            .filter(|r| matches!(r.kind, ResourceKindSpec::Process { .. }))
            .flat_map(|r| &r.endpoints)
            .filter_map(|ep| match ep.target {
                EndpointTarget::Fixed(port) => Some(port),
                EndpointTarget::Dynamic { .. } => None,
            })
            .collect();
        Self(Arc::new(Mutex::new(fixed)))
    }

    pub(super) async fn reserve(&self, ip: Ipv4Addr) -> Result<(TcpListener, Lease)> {
        for _ in 0..128 {
            let listener = TcpListener::bind((ip, 0))
                .await
                .with_context(|| format!("bind runtime listener on {ip}"))?;
            let port = listener.local_addr()?.port();
            if self.0.lock().unwrap().insert(port) {
                return Ok((
                    listener,
                    Lease {
                        ports: self.clone(),
                        port,
                    },
                ));
            }
        }
        bail!("could not allocate a free runtime port on {ip}")
    }
}

pub(super) struct Lease {
    ports: Ports,
    pub(super) port: u16,
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.ports.0.lock().unwrap().remove(&self.port);
    }
}

#[derive(Clone, Default)]
pub(super) struct Routes(Arc<Mutex<BTreeMap<String, SocketAddr>>>);

impl Routes {
    pub(super) fn add(&self, instance: &str, address: SocketAddr) {
        self.0.lock().unwrap().insert(instance.to_owned(), address);
    }

    pub(super) fn remove(&self, instance: &str) {
        self.0.lock().unwrap().remove(instance);
    }

    pub(super) fn listen(
        &self,
        listener: TcpListener,
        lease: Lease,
        errors: watch::Sender<Option<String>>,
    ) -> JoinHandle<()> {
        let routes = self.clone();
        tokio::spawn(async move {
            let _lease = lease;
            let mut connections = JoinSet::new();
            let mut next = 0usize;
            loop {
                let incoming = tokio::select! {
                    incoming = listener.accept() => incoming,
                    _ = connections.join_next(), if !connections.is_empty() => continue,
                };
                let (mut inbound, _) = match incoming {
                    Ok(pair) => pair,
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::ConnectionAborted
                                | std::io::ErrorKind::ConnectionReset
                        ) =>
                    {
                        continue
                    }
                    Err(error) => {
                        errors.send_replace(Some(format!("service listener failed: {error}")));
                        return;
                    }
                };
                let mut targets: Vec<_> = routes.0.lock().unwrap().values().copied().collect();
                if targets.is_empty() {
                    continue;
                }
                next %= targets.len();
                targets.rotate_left(next);
                next += 1;
                connections.spawn(async move {
                    for target in targets {
                        if let Ok(Ok(mut outbound)) =
                            tokio::time::timeout(Duration::from_secs(2), TcpStream::connect(target))
                                .await
                        {
                            // Only try another replica before forwarding any bytes.
                            let _ =
                                tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                            break;
                        }
                    }
                });
            }
        })
    }
}

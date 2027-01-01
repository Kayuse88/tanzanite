//! Keep the last resource view for a run. Never persist the session descriptor,
//! request headers, process environment or operations for a live control socket.
use super::{kind, Api};
use crate::history::Store;
use anyhow::{anyhow, Result};
use futures_util::{stream, StreamExt, TryStreamExt};
use serde_json::Value;
use std::{collections::VecDeque, time::Duration};
use tokio::time::timeout;

impl Api {
    fn read_only_snapshot(&self) -> Result<Value> {
        let mut views = self.snapshot().map_err(|(_, message)| anyhow!(message))?;
        for view in &mut views {
            view.actions = &[];
            view.commands.clear();
            view.interactive = false;
            view.replica_pids.clear();
            view.status.pid = None;
            view.command = self.parameters.redactor.redact(&view.command);
        }
        Ok(serde_json::to_value(views)?)
    }

    pub(in crate::host) async fn record_snapshots(&self, store: &Store) -> Result<()> {
        let mut last = Value::Null;
        loop {
            if let Ok(snapshot) = self.read_only_snapshot() {
                if snapshot != last {
                    let db = store.clone();
                    last = tokio::task::spawn_blocking(move || {
                        db.save_resources(&snapshot, false)?;
                        Ok::<_, anyhow::Error>(snapshot)
                    })
                    .await??;
                }
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    pub(in crate::host) async fn archive(&self, store: &Store) -> Result<()> {
        let snapshot = self.read_only_snapshot()?;
        let db = store.clone();
        tokio::task::spawn_blocking(move || db.save_resources(&snapshot, true)).await??;

        // Both backends mask secrets before yielding bytes. Limit each tail
        // independently and never delay runtime cleanup on a broken log source.
        let streams = self
            .model
            .resources
            .iter()
            .filter(|spec| self.observed.registered(spec))
            .flat_map(|spec| {
                spec.instances().flat_map(move |name| {
                    [
                        (kind(spec), name.clone(), "stdout"),
                        (kind(spec), name, "stderr"),
                    ]
                })
            })
            .collect::<Vec<_>>();
        let capture =
            stream::iter(streams).for_each_concurrent(8, |(kind, name, source)| async move {
                let Ok(mut log) = self.client.log(kind, &name, source, false).await else {
                    return;
                };
                let mut tail = VecDeque::new();
                const LIMIT: usize = 1024 * 1024;
                while let Ok(Some(chunk)) = log.try_next().await {
                    let chunk = &chunk[chunk.len().saturating_sub(LIMIT)..];
                    tail.drain(..(tail.len() + chunk.len()).saturating_sub(LIMIT));
                    tail.extend(chunk.iter().copied());
                }
                if !tail.is_empty() {
                    let db = store.clone();
                    let saved = tokio::task::spawn_blocking(move || {
                        db.save_console(
                            &name,
                            source,
                            &String::from_utf8_lossy(tail.make_contiguous()),
                        )
                    })
                    .await;
                    if !matches!(saved, Ok(Ok(()))) {
                        eprintln!("Unable to save a console stream to run history");
                    }
                }
            });
        if timeout(Duration::from_secs(5), capture).await.is_err() {
            eprintln!("Console recording timed out, some streams may be incomplete");
        }
        Ok(())
    }
}

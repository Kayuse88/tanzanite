//! Read-only access is deliberately separate from commands that control a live Host.
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::json;
use tanzanite::history::{self, Recording};
use time::OffsetDateTime;

use crate::{current_session, output, project, session};

async fn host_directory(manifest: Option<&Path>) -> Result<PathBuf> {
    let (package, _) = project::host_manifests(manifest).await?;
    Ok(package
        .parent()
        .context("missing Host directory")?
        .canonicalize()?)
}

fn timestamp(ms: u64) -> Result<String> {
    let at = OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)?;
    Ok(format!(
        "{} {:02}:{:02}:{:02}",
        at.date(),
        at.hour(),
        at.minute(),
        at.second()
    ))
}

pub async fn list(manifest: Option<&Path>, json: bool) -> Result<i32> {
    let runs = history::list(&host_directory(manifest).await?)?;
    if json {
        let runs: Vec<_> = runs
            .iter()
            .map(|run| {
                json!({
                    "run_id": run.id, "runtime": run.runtime, "state": run.state,
                    "started_at": run.started_at, "ended_at": run.ended_at
                })
            })
            .collect();
        output::emit(json!({"ok":true, "command":"history", "runs":runs}))?;
    } else if runs.is_empty() {
        println!("No recorded runs for this Host.");
    } else {
        println!(
            "{:<36}  {:<19}  {:<19}  {:<11}  RUNTIME",
            "RUN", "STARTED (UTC)", "ENDED (UTC)", "STATE"
        );
        for run in runs {
            println!(
                "{:<36}  {:<19}  {:<19}  {:<11}  {}",
                run.id,
                timestamp(run.started_at)?,
                run.ended_at
                    .map(timestamp)
                    .transpose()?
                    .as_deref()
                    .unwrap_or("-"),
                run.state,
                run.runtime,
            );
        }
    }
    Ok(0)
}

pub enum Reader {
    Live(session::ActiveSession),
    Saved(Recording),
}

impl Reader {
    pub async fn select(manifest: Option<&Path>, run: Option<&str>) -> Result<Self> {
        // Keep workspace selection and --run outside the project working for
        // live sessions. Only explicit IDs can fall back to local history.
        let live_error = match current_session(manifest, run).await {
            Ok(host) => return Ok(Self::Live(host)),
            Err(error) => error,
        };
        let Some(id) = run else {
            return Err(live_error);
        };
        let host = host_directory(manifest).await?;
        match history::open(&host, id) {
            Ok(recording) => Ok(Self::Saved(recording)),
            Err(error) => {
                Err(live_error.context(format!("Cannot read recorded run {id}: {error:#}")))
            }
        }
    }

    pub fn id(&self) -> &str {
        match self {
            Self::Live(host) => &host.descriptor.run_id,
            Self::Saved(run) => &run.info.id,
        }
    }

    pub fn ps(&self, json: bool) -> Result<()> {
        match self {
            Self::Live(host) if json => host.print_json()?,
            Self::Live(host) => host.print_resources(),
            Self::Saved(run) => {
                let snapshot = run.resources()?;
                if json {
                    output::emit(snapshot)?;
                } else {
                    let resources: Vec<_> = serde_json::from_value(snapshot)?;
                    println!("RUN {} ({} snapshot, read-only)", self.id(), run.info.state);
                    println!("{}", session::resource_table(&resources));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_are_utc_and_accept_epoch_milliseconds() {
        assert_eq!(timestamp(0).unwrap(), "1970-01-01 00:00:00");
        assert_eq!(
            timestamp(86_400_000 + 3_723_456).unwrap(),
            "1970-01-02 01:02:03"
        );
    }
}

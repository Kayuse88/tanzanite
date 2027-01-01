use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use rusqlite::params;
use serde_json::Value;
use uuid::Uuid;

use super::{
    catalog::{entries, is_pinned, DB, LOCK},
    Store,
};
use crate::session::{data_dir, host_id, private_dir};

const RETAIN: usize = 10;

fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64)
}

pub(crate) struct Writer {
    pub store: Store,
    pub id: Uuid,
    pub host: PathBuf,
    pub runtime: crate::Runtime,
    pub started_at: u64,
    archive: Option<(PathBuf, File)>,
}

impl Writer {
    pub fn begin(
        host: PathBuf,
        workspace: &Path,
        id: Uuid,
        runtime: crate::Runtime,
    ) -> Result<Self> {
        let dir = match std::env::var("TANZANITE_HISTORY") {
            Ok(value) if value == "0" || value.eq_ignore_ascii_case("false") => None,
            Ok(value) if value == "1" || value.eq_ignore_ascii_case("true") => Some(data_dir()?),
            Err(std::env::VarError::NotPresent) => Some(data_dir()?),
            _ => anyhow::bail!("TANZANITE_HISTORY must be 1, 0, true, or false"),
        };
        Self::create(dir, host, workspace, id, runtime, now()?)
    }

    fn create(
        data: Option<PathBuf>,
        host: PathBuf,
        workspace: &Path,
        id: Uuid,
        runtime: crate::Runtime,
        started_at: u64,
    ) -> Result<Self> {
        let archive = if let Some(data) = data {
            let parent = private_dir(data.join("runs"))?;
            let dir = private_dir(parent.join(host_id(&host)))?;
            let run = private_dir(dir.join(id.to_string()))?;
            // Never attach to or overwrite a previous run, even with a reused ID.
            let lease = File::create_new(run.join(LOCK)).context("reserve unique run ID")?;
            lease.try_lock()?;
            Some((run, lease))
        } else {
            None
        };
        let db = archive.as_ref().map(|(dir, _)| dir.join(DB));
        let store = Store::new(db.as_deref())?;
        {
            let conn = store.0.lock().unwrap();
            conn.execute_batch(
                "CREATE TABLE run (
                    id TEXT PRIMARY KEY, started_at INTEGER NOT NULL, ended_at INTEGER,
                    runtime TEXT NOT NULL, state TEXT NOT NULL, workspace TEXT NOT NULL,
                    pid INTEGER NOT NULL, resources TEXT NOT NULL DEFAULT '[]',
                    snapshot_complete INTEGER NOT NULL DEFAULT 0
                 );
                 CREATE TABLE console (
                    instance TEXT NOT NULL, source TEXT NOT NULL, output TEXT NOT NULL,
                    PRIMARY KEY(instance,source)
                 );",
            )?;
            conn.execute(
                "INSERT INTO run(id,started_at,runtime,state,workspace,pid)
                 VALUES (?1,?2,?3,'running',?4,?5)",
                params![
                    id.to_string(),
                    started_at,
                    runtime.to_string(),
                    workspace.to_string_lossy(),
                    std::process::id()
                ],
            )?;
        }
        Ok(Self {
            store,
            id,
            host,
            runtime,
            started_at,
            archive,
        })
    }

    pub fn persistent(&self) -> bool {
        self.archive.is_some()
    }

    pub fn finish(self, success: bool) -> Result<()> {
        let Some((run, lease)) = self.archive else {
            return Ok(());
        };
        let state = if success { "completed" } else { "failed" };
        let conn = self.store.0.lock().unwrap();
        conn.execute(
            "UPDATE run SET state=?1, ended_at=?2",
            params![state, now()?.max(self.started_at)],
        )?;
        conn.execute_batch("PRAGMA query_only = ON;")?;
        drop(conn);
        drop(self.store);
        drop(lease);
        // An open viewer or another active Host owns a lock. Leave such a run
        // alone and retry at the next shutdown.
        prune(run.parent().expect("run directory has a parent"))?;
        Ok(())
    }
}

fn prune(dir: &Path) -> Result<()> {
    for info in entries(dir)?
        .into_iter()
        .filter(|r| r.state != "running" && !r.pinned)
        .skip(RETAIN)
    {
        let run = dir.join(info.id);
        let Ok(lease) = File::options().read(true).write(true).open(run.join(LOCK)) else {
            continue;
        };
        // A reader may have pinned this run since the directory scan.
        // Recheck under the exclusive lock and keep the run on any error.
        if lease.try_lock().is_err() || is_pinned(&run).unwrap_or(true) {
            continue;
        }
        // Delete only known files. Never recursively remove unrelated user files.
        if fs::remove_file(run.join(DB)).is_ok() {
            drop(lease);
            let _ = fs::remove_file(run.join(LOCK));
            let _ = fs::remove_dir(&run);
        }
    }
    Ok(())
}

impl Store {
    pub(crate) fn save_resources(&self, views: &Value, final_snapshot: bool) -> Result<()> {
        let json = serde_json::to_string(views)?;
        // A periodic blocking write can outlive its cancelled async caller.
        // An older snapshot must never replace the final one.
        self.0.lock().unwrap().execute(
            "UPDATE run SET resources=?1, snapshot_complete=?2
             WHERE state='running' AND snapshot_complete=0",
            params![json, final_snapshot],
        )?;
        Ok(())
    }

    pub(crate) fn save_console(&self, name: &str, source: &str, output: &str) -> Result<()> {
        self.0.lock().unwrap().execute(
            "INSERT OR REPLACE INTO console(instance,source,output) VALUES (?1,?2,?3)",
            params![name, source, output],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::{catalog::open_in, Record, Signal};
    use serde_json::json;

    fn start(dir: &Path, started: u64) -> Result<Writer> {
        Writer::create(
            Some(dir.into()),
            dir.into(),
            dir,
            Uuid::new_v4(),
            crate::Runtime::Rust,
            started,
        )
    }

    #[test]
    fn completed_failed_and_interrupted_sessions_are_read_only() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let dir = root.join("runs").join(host_id(root));
        let writer = start(root, 11)?;
        let id = writer.id.to_string();
        assert_eq!(entries(&dir)?[0].state, "running");
        assert!(open_in(&dir, &id).is_err());
        assert!(open_in(&dir, "../unrelated").is_err());
        writer.store.save_resources(
            &json!([{"name":"web", "replicas":{"web-1":"Running","web-2":"Running"}}]),
            true,
        )?;
        writer.store.save_resources(&json!([]), false)?;
        writer.store.save_console("web-2", "stdout", "hello\n")?;
        writer.store.commit(
            Signal::Logs,
            vec![Record {
                time: 20.,
                value: json!({"service":"web","message":"test","time":20}),
            }],
        )?;
        writer.finish(true)?;
        let previous = open_in(&dir, &id)?;
        assert_eq!(previous.session()?["resources"][0]["name"], "web");
        assert_eq!(previous.logs("web", "stdout")?, "[web-2] hello\n");
        assert_eq!(previous.logs("web-2", "stdout")?, "hello\n");
        assert!(previous.logs("missing", "stdout").is_err());
        assert!(previous
            .store
            .save_console("web-2", "stdout", "oops")
            .is_err());
        assert_eq!(
            previous.query("logs", &[("service", "web".into())])?["logs"][0]["message"],
            "test"
        );
        assert_eq!(previous.snapshot(21.)?["logs"], json!([]));
        assert!(previous.query("logs", &[("limit", "0".into())]).is_err());
        start(root, 12)?.finish(false)?;
        drop(start(root, 13)?);
        let runs = entries(&dir)?;
        assert_eq!(
            runs.iter().map(|r| r.state.as_str()).collect::<Vec<_>>(),
            ["interrupted", "failed", "completed"]
        );
        assert!(runs.iter().all(|r| r.ended_at.is_some()));
        Ok(())
    }

    #[test]
    fn pruning_protects_active_hosts_and_readers() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let dir = root.join("runs").join(host_id(root));
        let active = start(root, 1)?;
        let old = start(root, 2)?;
        let id = old.id.to_string();
        old.finish(true)?;
        let reader = open_in(&dir, &id)?;
        for i in 0..RETAIN + 1 {
            start(root, 10 + i as u64)?.finish(true)?;
        }
        assert_eq!(entries(&dir)?.len(), RETAIN + 2);
        assert_eq!(reader.info.id, id);
        drop(reader);
        prune(&dir)?;
        assert!(open_in(&dir, &id).is_err());
        assert_eq!(entries(&dir)?.len(), RETAIN + 1);
        active.finish(true)?;
        assert_eq!(entries(&dir)?.len(), RETAIN);
        Ok(())
    }

    #[test]
    fn pinned_runs_do_not_count_toward_retention() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let dir = root.join("runs").join(host_id(root));
        let old = start(root, 1)?;
        let id = old.id.to_string();
        drop(old); // An interrupted run's end time depends on its database mtime.
        let mut run = open_in(&dir, &id)?;
        let end = run.info.ended_at;
        assert!(!run.info.pinned);
        run.set_pinned(true)?;
        run.set_pinned(true)?;
        assert_eq!(run.session()?["pinned"], true);
        drop(run);

        for i in 0..RETAIN + 1 {
            start(root, 10 + i as u64)?.finish(true)?;
        }
        let runs = entries(&dir)?;
        assert_eq!(runs.len(), RETAIN + 1);
        assert_eq!(runs[RETAIN].id, id);
        assert!(runs[RETAIN].pinned);
        assert_eq!(runs[RETAIN].ended_at, end);
        let mut run = open_in(&dir, &id)?;
        run.set_pinned(false)?;
        run.set_pinned(false)?;
        drop(run);
        assert!(!open_in(&dir, &id)?.info.pinned);
        prune(&dir)?;
        assert!(open_in(&dir, &id).is_err());
        assert_eq!(entries(&dir)?.len(), RETAIN);
        Ok(())
    }

    #[test]
    fn ephemeral_runs_do_not_create_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let run = Writer::create(
            None,
            dir.path().into(),
            dir.path(),
            Uuid::new_v4(),
            crate::Runtime::Rust,
            1,
        )?;
        assert!(!run.persistent());
        run.finish(true)?;
        assert_eq!(fs::read_dir(dir.path())?.count(), 0);
        Ok(())
    }
}

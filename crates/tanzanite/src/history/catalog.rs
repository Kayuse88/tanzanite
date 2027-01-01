//! Discover only databases belonging to the selected canonical Host directory.
//! An OS file lock follows the writer's lifetime even after an abrupt exit.
use super::{Filters, Store};
use anyhow::{ensure, Context, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::Serialize;
use serde_json::Value;
use std::{
    fs::{self, File, TryLockError},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, UNIX_EPOCH},
};
use uuid::Uuid;

pub(super) const DB: &str = "run.sqlite3";
pub(super) const LOCK: &str = "run.lock";
const PIN: &str = "run.pin";

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunInfo {
    pub id: String,
    pub started_at: u64,
    pub ended_at: Option<u64>,
    pub runtime: String,
    pub state: String,
    pub pinned: bool,
}

/// A shared lease protects a read-only recording from concurrent pruning.
pub struct Recording {
    pub info: RunInfo,
    pub(super) store: Store,
    directory: PathBuf,
    _lease: File,
}

pub(super) fn directory(host: &Path) -> Result<PathBuf> {
    use crate::session::{data_dir, host_id};
    let parent = data_dir()?.join("runs");
    check_dir(&parent)?;
    let path = parent.join(host_id(&host.canonicalize()?));
    check_dir(&path)?;
    Ok(path)
}

fn check_dir(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => ensure!(
            meta.is_dir() && !crate::cache::is_link(&meta),
            "invalid run directory"
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

// Keep the recording database read-only, including for runs from earlier
// releases. Its mtime is the estimated end of an interrupted run.
pub(super) fn is_pinned(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path.join(PIN)) {
        Ok(meta) => {
            ensure!(
                meta.is_file() && !crate::cache::is_link(&meta),
                "invalid run pin"
            );
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn read(dir: &Path, id: &str) -> Result<(RunInfo, Connection, Option<File>)> {
    ensure!(
        Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id),
        "invalid run ID"
    );
    let path = dir.join(id);
    check_dir(&path)?;
    for file in [LOCK, DB] {
        let meta = fs::symlink_metadata(path.join(file))?;
        ensure!(
            meta.is_file() && !crate::cache::is_link(&meta),
            "invalid run file"
        );
    }
    let lease = File::open(path.join(LOCK))?;
    let lease = match lease.try_lock_shared() {
        Ok(()) => Some(lease),
        Err(TryLockError::WouldBlock) => None,
        Err(TryLockError::Error(e)) => return Err(e.into()),
    };
    let db = path.canonicalize()?.join(DB);
    let conn = Connection::open_with_flags(
        &db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    conn.busy_timeout(Duration::from_millis(300))?;
    conn.execute_batch("PRAGMA trusted_schema = OFF; PRAGMA query_only = ON;")?;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    ensure!(version == 1, "incompatible history schema");
    let pinned = is_pinned(&path)?;
    let mut info = conn.query_row(
        "SELECT started_at, ended_at, runtime, state FROM run WHERE id = ?1",
        [id],
        |row| {
            Ok(RunInfo {
                id: id.to_owned(),
                started_at: row.get(0)?,
                ended_at: row.get(1)?,
                runtime: row.get(2)?,
                state: row.get(3)?,
                pinned,
            })
        },
    )?;
    if lease.is_some() && info.state == "running" {
        info.state = "interrupted".into();
        info.ended_at = db
            .metadata()?
            .modified()?
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|t| (t.as_millis() as u64).max(info.started_at));
    }
    Ok((info, conn, lease))
}

/// List the selected Host's runs, most recent first. Skip incomplete or
/// incompatible files so that one corrupt run cannot hide other recordings.
pub fn list(host: &Path) -> Result<Vec<RunInfo>> {
    entries(&directory(host)?)
}

pub(super) fn entries(dir: &Path) -> Result<Vec<RunInfo>> {
    let files = match fs::read_dir(dir) {
        Ok(files) => files,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut runs = Vec::new();
    for entry in files {
        let name = entry?.file_name();
        if let Some(id) = name.to_str() {
            if let Ok((info, _, _)) = read(dir, id) {
                runs.push(info);
            }
        }
    }
    runs.sort_unstable_by(|a, b| {
        b.started_at
            .cmp(&a.started_at)
            .then_with(|| b.id.cmp(&a.id))
    });
    Ok(runs)
}

pub fn open(host: &Path, id: &str) -> Result<Recording> {
    open_in(&directory(host)?, id)
}

pub(super) fn open_in(dir: &Path, id: &str) -> Result<Recording> {
    let (info, conn, lease) = read(dir, id).context("recorded run unavailable for this Host")?;
    let lease = lease.context("run is still active")?;
    Ok(Recording {
        info,
        store: Store(Arc::new(Mutex::new(conn))),
        directory: dir.join(id),
        _lease: lease,
    })
}

impl Recording {
    /// Keep a finished run outside the normal retention limit. The shared
    /// lease prevents pruning while updating the marker.
    pub fn set_pinned(&mut self, pinned: bool) -> Result<()> {
        let marker = self.directory.join(PIN);
        if is_pinned(&self.directory)? != pinned {
            let update = if pinned {
                File::create_new(marker).map(drop)
            } else {
                fs::remove_file(marker)
            };
            // Concurrent readers may have already made the same change.
            if let Err(error) = update {
                if is_pinned(&self.directory)? != pinned {
                    return Err(error.into());
                }
            }
        }
        self.info.pinned = pinned;
        Ok(())
    }

    pub fn resources(&self) -> Result<Value> {
        let json: String =
            self.store
                .0
                .lock()
                .unwrap()
                .query_row("SELECT resources FROM run", [], |row| row.get(0))?;
        Ok(serde_json::from_str(&json)?)
    }

    pub fn logs(&self, name: &str, source: &str) -> Result<String> {
        ensure!(matches!(source, "stdout" | "stderr"), "invalid log source");
        let resources = self.resources()?;
        let mut names = Vec::new();
        for r in resources.as_array().context("invalid snapshot")? {
            let replicas = r["replicas"].as_object();
            if r["name"] == name {
                if let Some(instances) = replicas.filter(|m| !m.is_empty()) {
                    names.extend(instances.keys().map(String::as_str));
                } else {
                    names.push(name);
                }
                break;
            }
            if replicas.is_some_and(|m| m.contains_key(name)) {
                names.push(name);
                break;
            }
        }
        ensure!(!names.is_empty(), "unknown resource '{name}'");
        let grouped = names.len() > 1;
        let conn = self.store.0.lock().unwrap();
        let mut stmt =
            conn.prepare("SELECT output FROM console WHERE instance=?1 AND source=?2")?;
        let mut out = String::new();
        for instance in names {
            let text: Option<String> = stmt
                .query_row([instance, source], |r| r.get(0))
                .optional()?;
            if let Some(text) = text {
                if grouped {
                    for line in text.lines() {
                        out.push_str(&format!("[{instance}] {line}\n"));
                    }
                } else {
                    out.push_str(&text);
                }
            }
        }
        Ok(out)
    }

    pub fn query(&self, signal: &str, params: &[(&str, String)]) -> Result<Value> {
        let mut filters: Filters =
            serde_urlencoded::from_str(&serde_urlencoded::to_string(params)?)?;
        filters.validate(signal).map_err(anyhow::Error::msg)?;
        self.store.query(signal, filters)
    }

    pub fn snapshot(&self, since: f64) -> Result<Value> {
        ensure!(since.is_finite() && since >= 0., "invalid timestamp");
        self.store.snapshot(since)
    }

    pub fn session(&self) -> Result<Value> {
        let (workspace, pid): (String, u32) =
            self.store
                .0
                .lock()
                .unwrap()
                .query_row("SELECT workspace, pid FROM run", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?;
        let mut view = serde_json::to_value(&self.info)?;
        view["resources"] = self.resources()?;
        view["workspace"] = workspace.into();
        view["pid"] = pid.into();
        Ok(view)
    }
}

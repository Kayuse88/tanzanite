//! SQLite storage for the records projected and redacted by the Host.
//! Synchronous operations run on blocking workers in the Host.
mod query;
pub(crate) use query::Filters;

use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};

pub(crate) const CAPACITY: usize = 2_000;
pub(crate) const BUCKET_CAPACITY: usize = 32_768;

#[derive(Clone, Copy)]
pub(crate) enum Signal {
    Logs,
    Traces,
    Metrics,
}

impl Signal {
    fn key(self) -> &'static str {
        match self {
            Self::Logs => "logs",
            Self::Traces => "spans",
            Self::Metrics => "metrics",
        }
    }
}

pub(crate) struct Record {
    pub time: f64,
    pub value: Value,
}

#[derive(Clone)]
pub(crate) struct Store(Arc<Mutex<Connection>>);

impl Store {
    pub(crate) fn start(host: &Path, id: uuid::Uuid) -> Result<Self> {
        use crate::session::{data_dir, host_id, private_dir};
        match std::env::var("TANZANITE_HISTORY") {
            Ok(value) if value == "0" || value.eq_ignore_ascii_case("false") => {
                return Self::new(None)
            }
            Ok(value) if value == "1" || value.eq_ignore_ascii_case("true") => (),
            Err(std::env::VarError::NotPresent) => (),
            _ => anyhow::bail!("TANZANITE_HISTORY must be 1, 0, true, or false"),
        }
        let parent = private_dir(data_dir()?.join("runs"))?;
        let dir = private_dir(parent.join(host_id(host)))?;
        let run = private_dir(dir.join(id.to_string()))?;
        Self::new(Some(&run.join("run.sqlite3")))
    }

    pub(crate) fn new(path: Option<&Path>) -> Result<Self> {
        let conn = match path {
            None => Connection::open_in_memory()?,
            Some(path) => {
                let mut options = std::fs::OpenOptions::new();
                options.create_new(true).write(true);
                #[cfg(unix)]
                std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
                options.open(path).context("create telemetry database")?;
                Connection::open(path)?
            }
        };
        conn.execute_batch(
            "PRAGMA user_version = 1;
             PRAGMA temp_store = MEMORY;
             PRAGMA trusted_schema = OFF;
             CREATE TABLE telemetry (
                 seq INTEGER PRIMARY KEY,
                 signal TEXT NOT NULL,
                 time REAL NOT NULL,
                 buckets INTEGER NOT NULL,
                 payload TEXT NOT NULL
             );
             CREATE INDEX arrivals ON telemetry(signal, seq);
             CREATE INDEX timestamps ON telemetry(signal, time);",
        )?;
        Ok(Self(Arc::new(Mutex::new(conn))))
    }

    pub(crate) fn commit(&self, signal: Signal, records: Vec<Record>) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        // Acknowledge a complete export only after its eviction and writes commit.
        let mut conn = self.0.lock().unwrap();
        let tx = conn.transaction()?;
        let key = signal.key();
        let mut distributions = false;
        {
            let mut insert = tx.prepare_cached(
                "INSERT INTO telemetry(signal, time, buckets, payload) VALUES (?1, ?2, ?3, ?4)",
            )?;
            for row in records {
                let buckets = row
                    .value
                    .pointer("/distribution/buckets")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                distributions |= buckets > 0;
                insert.execute(params![
                    key,
                    row.time,
                    buckets,
                    serde_json::to_string(&row.value)?
                ])?;
            }
        }
        // Arrival order controls eviction even when service clocks disagree.
        tx.execute(
            "DELETE FROM telemetry WHERE signal=?1 AND seq <=
             (SELECT seq FROM telemetry WHERE signal=?1 ORDER BY seq DESC LIMIT 1 OFFSET ?2)",
            params![key, CAPACITY],
        )?;
        if distributions {
            tx.execute(
                "DELETE FROM telemetry WHERE signal=?1 AND seq <= (
                    SELECT max(seq) FROM (
                        SELECT seq, sum(buckets) OVER (ORDER BY seq DESC) AS total
                        FROM telemetry WHERE signal=?1
                    ) WHERE total > ?2
                 )",
                params![key, BUCKET_CAPACITY],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn snapshot(&self, since: f64) -> Result<Value> {
        let conn = self.0.lock().unwrap();
        let mut out = json!({});
        for signal in [Signal::Logs, Signal::Traces, Signal::Metrics] {
            let rows = records(&conn, signal, since)?;
            out[signal.key()] = Value::Array(rows.into_iter().map(|r| r.value).collect());
        }
        Ok(out)
    }

    pub(crate) fn query(&self, name: &str, filters: Filters) -> Result<Value> {
        let signal = match name {
            "logs" => Signal::Logs,
            "traces" | "spans" => Signal::Traces,
            "metrics" => Signal::Metrics,
            _ => anyhow::bail!("unknown telemetry signal"),
        };
        let rows = records(&self.0.lock().unwrap(), signal, filters.since)?;
        Ok(filters.apply(name, rows))
    }
}

fn records(conn: &Connection, signal: Signal, since: f64) -> Result<Vec<Record>> {
    let mut statement = conn.prepare_cached(
        "SELECT time, payload FROM telemetry WHERE signal=?1 AND time>=?2 ORDER BY time, seq",
    )?;
    let mut rows = statement.query(params![signal.key(), since])?;
    let mut result = Vec::new();
    while let Some(row) = rows.next()? {
        result.push(Record {
            time: row.get(0)?,
            value: serde_json::from_slice(row.get_ref(1)?.as_bytes()?)?,
        });
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persisted_batches_evict_by_arrival_and_read_by_timestamp() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("run.sqlite3");
        let db = Store::new(Some(&path))?;
        let records = (0..=CAPACITY)
            .map(|i| Record {
                time: (CAPACITY - i) as f64,
                value: json!({"index": i}),
            })
            .collect();
        db.commit(Signal::Logs, records)?;
        drop(db);
        let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let rows = super::records(&conn, Signal::Logs, 0.0)?;
        assert_eq!(rows.len(), CAPACITY);
        assert_eq!(rows[0].value["index"], CAPACITY);
        assert_eq!(rows.last().unwrap().value["index"], 1);
        Ok(())
    }
}

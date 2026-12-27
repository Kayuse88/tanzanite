use std::fmt;
use std::io::{self, Write};

use anyhow::Result;
use serde_json::{json, Value};

/// Keep each event on a single line, even when connected to a long-lived pipe.
pub fn emit(value: Value) -> Result<()> {
    let mut stdout = io::stdout().lock();
    let mut line = serde_json::to_vec(&value)?;
    line.push(b'\n');
    stdout.write_all(&line)?;
    stdout.flush()?;
    Ok(())
}

#[derive(Debug)]
struct Failure {
    code: &'static str,
    message: String,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Failure {}

pub fn error(code: &'static str, message: impl Into<String>) -> anyhow::Error {
    Failure {
        code,
        message: message.into(),
    }
    .into()
}

pub fn report(command: &str, err: &anyhow::Error) {
    let code = match err.downcast_ref::<Failure>() {
        Some(e) => e.code,
        None if err.is::<reqwest::Error>() => "host_unavailable",
        None if err.is::<io::Error>() => "io_error",
        None => "command_failed",
    };
    let _ = emit(json!({
        "ok": false, "command": command,
        "error": {"code": code, "message": format!("{err:#}")}
    }));
}

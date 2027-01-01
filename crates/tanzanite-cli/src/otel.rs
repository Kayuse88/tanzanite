//! Read a bounded snapshot from the authenticated Host or a saved run. The command never
//! needs a dashboard URL, browser token or direct access to the OTLP listener.
use std::{
    io::{self, Write},
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{bail, Result};
use clap::{Args, Subcommand};
use serde_json::{json, Value};

use crate::{history::Reader, output};

#[derive(Args)]
pub struct Options {
    #[command(subcommand)]
    signal: Signal,
    /// Select an active session or a recorded run from 'tanzanite history'
    #[arg(long, global = true)]
    run: Option<String>,
    /// Return the last 30s, 10m, 1h, etc. relative to now or the recorded run's end
    #[arg(long, global = true, value_parser = duration, value_name = "DURATION")]
    since: Option<Duration>,
    /// Latest 1–2000 results, oldest first. Defaults to 100 (2000 for spans by trace ID).
    #[arg(long, global = true, value_parser = clap::value_parser!(u16).range(1..=2000))]
    limit: Option<u16>,
}

#[derive(Subcommand)]
enum Signal {
    /// Structured OpenTelemetry log records
    Logs {
        #[command(flatten)]
        filter: Selection,
        /// Exact severity, such as WARN or ERROR (case insensitive)
        #[arg(long, value_parser = nonempty)]
        severity: Option<String>,
    },
    /// Trace summaries across all services participating in matching traces
    Traces(TraceOptions),
    /// Individual spans, optionally restricted to one trace
    Spans(TraceOptions),
    /// Metric points, including histogram counts and means
    Metrics {
        /// Exact OpenTelemetry service.name. Omit to include all services.
        #[arg(value_parser = nonempty)]
        service: Option<String>,
        /// Exact series name, including .count or .mean for histograms
        #[arg(long, value_parser = nonempty)]
        name: Option<String>,
    },
}

#[derive(Args)]
struct Selection {
    /// Exact OpenTelemetry service.name. Omit to include all services.
    #[arg(value_parser = nonempty)]
    service: Option<String>,
    /// Restrict to one 32-digit hexadecimal trace ID
    #[arg(long, value_parser = trace_id)]
    trace_id: Option<String>,
}

#[derive(Args)]
struct TraceOptions {
    #[command(flatten)]
    filter: Selection,
    /// Only return failed traces or spans
    #[arg(long)]
    errors_only: bool,
}

fn nonempty(s: &str) -> Result<String, &'static str> {
    if s.trim().is_empty() {
        return Err("expected a nonempty value");
    }
    Ok(s.to_owned())
}

fn trace_id(s: &str) -> Result<String, &'static str> {
    if s.len() != 32 || !s.bytes().all(|b| b.is_ascii_hexdigit()) || s.bytes().all(|b| b == b'0') {
        return Err("expected a nonzero 32-digit hexadecimal trace ID");
    }
    Ok(s.to_ascii_lowercase())
}

fn duration(s: &str) -> Result<Duration, &'static str> {
    const EXPECTED: &str = "expected a positive duration such as 30s, 10m or 1h";
    let (amount, scale) = [("s", 1), ("m", 60), ("h", 3600)]
        .into_iter()
        .find_map(|(unit, scale)| s.strip_suffix(unit).map(|number| (number, scale)))
        .ok_or(EXPECTED)?;
    amount
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(scale))
        .filter(|&n| n > 0)
        .map(Duration::from_secs)
        .ok_or(EXPECTED)
}

impl Options {
    fn query(self, now: Duration) -> (&'static str, Vec<(&'static str, String)>) {
        let mut params = Vec::new();
        let (signal, filter, errors_only) = match self.signal {
            Signal::Logs { filter, severity } => {
                if let Some(level) = severity {
                    params.push(("severity", level.to_ascii_uppercase()));
                }
                ("logs", filter, false)
            }
            Signal::Metrics { service, name } => {
                if let Some(name) = name {
                    params.push(("name", name));
                }
                (
                    "metrics",
                    Selection {
                        service,
                        trace_id: None,
                    },
                    false,
                )
            }
            Signal::Spans(opts) => ("spans", opts.filter, opts.errors_only),
            Signal::Traces(opts) => ("traces", opts.filter, opts.errors_only),
        };
        if let Some(limit) = self.limit {
            params.push(("limit", limit.to_string()));
        }
        if errors_only {
            params.push(("errors_only", "true".into()));
        }
        if let Some(service) = filter.service {
            params.push(("service", service));
        }
        if let Some(id) = filter.trace_id {
            params.push(("trace_id", id));
        }
        if let Some(duration) = self.since {
            params.push((
                "since",
                now.saturating_sub(duration).as_millis().to_string(),
            ));
        }
        (signal, params)
    }
}

pub async fn execute(manifest: Option<&Path>, options: Options, json: bool) -> Result<i32> {
    let reader = Reader::select(manifest, options.run.as_deref()).await?;
    let end = match &reader {
        Reader::Live(_) => SystemTime::now().duration_since(UNIX_EPOCH)?,
        Reader::Saved(run) => {
            Duration::from_millis(run.info.ended_at.unwrap_or(run.info.started_at))
        }
    };
    let (signal, params) = options.query(end);
    let mut snapshot = match &reader {
        Reader::Live(host) => host.telemetry(signal, &params).await?,
        Reader::Saved(run) => run.query(signal, &params)?,
    };
    let Some(Value::Array(rows)) = snapshot.as_object_mut().and_then(|s| s.remove(signal)) else {
        bail!("expected an array of {signal} in the telemetry response");
    };
    if json {
        let mut result = json!({
            "ok": true, "command": format!("otel {signal}"), "run_id": reader.id()
        });
        result[signal] = Value::Array(rows);
        output::emit(result)?;
    } else {
        let mut stdout = io::stdout().lock();
        if rows.is_empty() {
            writeln!(stdout, "No matching {signal} in this session.")?;
        }
        for row in &rows {
            writeln!(stdout, "{}", line(signal, row))?;
        }
    }
    Ok(0)
}

fn line(signal: &str, row: &Value) -> String {
    let text = |key: &str| row[key].as_str().unwrap_or("-");
    let service = text("service");
    let trace = text("traceId");
    let name = text("name");
    let ms = row["time"]
        .as_f64()
        .or_else(|| row["start"].as_f64())
        .unwrap_or_default() as u64;
    let clock = format!(
        "{:02}:{:02}:{:02}.{:03}Z",
        ms / 3_600_000 % 24,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    );
    let mut detail = match signal {
        "logs" => {
            let mut log = format!("{} {}", text("severity"), text("message"));
            if row["traceId"].is_string() {
                log.push_str(&format!("  trace={trace}"));
            }
            log
        }
        "metrics" => {
            let unit = row["unit"].as_str().unwrap_or_default();
            format!("{name}  {} {unit}", row["value"])
        }
        _ => {
            let status = if row["error"] == true { "ERROR" } else { "OK" };
            let duration = row["duration"].as_f64().unwrap_or_default();
            let detail = if signal == "traces" {
                let mut detail = format!("spans={}", row["spanCount"]);
                if let Some(services) = row["services"].as_array().filter(|s| s.len() > 1) {
                    let names: Vec<_> = services.iter().filter_map(Value::as_str).collect();
                    detail.push_str(&format!("  services={}", names.join(",")));
                }
                detail
            } else if let Some(parent) = row["parentSpanId"].as_str() {
                format!("span={}  parent={parent}", text("spanId"))
            } else {
                format!("span={}", text("spanId"))
            };
            format!("{status}  {duration:.3}ms  {name}  trace={trace}  {detail}")
        }
    };
    for field in ["events", "links", "exemplars"] {
        if let Some(items) = row[field].as_array() {
            detail.push_str(&format!("  {field}={}", items.len()));
        }
    }
    // Exporters can include terminal control sequences and embedded line breaks.
    format!("{clock}  {service}  {}", detail.trim_end()).replace(char::is_control, " ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Action, Cli};
    use clap::Parser;

    fn options(args: &[&str]) -> Options {
        let cli = Cli::try_parse_from(["tanzanite", "otel"].iter().chain(args)).unwrap();
        let Action::Otel(options) = cli.command else {
            panic!()
        };
        options
    }

    #[test]
    fn queries_are_scoped_and_have_bounded_defaults() {
        let opts = options(&[
            "logs",
            "web api",
            "--run",
            "demo",
            "--severity",
            "warn",
            "--since",
            "5m",
            "--limit",
            "25",
            "--json",
        ]);
        assert_eq!(opts.run.as_deref(), Some("demo"));
        let (name, params) = opts.query(Duration::from_secs(350));
        assert_eq!(name, "logs");
        assert!(params.contains(&("service", "web api".into())));
        assert!(params.contains(&("severity", "WARN".into())));
        assert!(params.contains(&("since", "50000".into())));
        assert!(params.contains(&("limit", "25".into())));
        let (_, params) = options(&["spans", "--trace-id", &"A".repeat(32), "--errors-only"])
            .query(Duration::ZERO);
        assert!(params.contains(&("trace_id", "a".repeat(32))));
        assert!(params.contains(&("errors_only", "true".into())));
        assert!(!params.iter().any(|(key, _)| *key == "limit"));
    }

    #[test]
    fn invalid_or_irrelevant_filters_are_rejected() {
        for args in [
            ["metrics", "--since", "0s"],
            ["logs", "--since", "1.2h"],
            ["metrics", "--since", "18446744073709551615h"],
            ["metrics", "--name", "  "],
            ["traces", "--limit", "0"],
            ["logs", "--limit", "2001"],
            ["spans", "--trace-id", "123"],
            ["logs", "--trace-id", "00000000000000000000000000000000"],
            ["spans", "--severity", "ERROR"],
            ["metrics", "--trace-id", "0123456789abcdef0123456789abcdef"],
        ] {
            assert!(Cli::try_parse_from(["tanzanite", "otel"].into_iter().chain(args)).is_err());
        }
    }

    #[test]
    fn terminal_output_is_single_line_and_does_not_execute_control_sequences() {
        let log = json!({"time": 3723004, "service":"api", "message":"hello\nworld\u{1b}[31m", "severity":"INFO"});
        assert_eq!(
            line("logs", &log),
            "01:02:03.004Z  api  INFO hello world [31m"
        );
        let trace = json!({"start":0,"traceId":"abc","service":"db","name":"SELECT","error":true,"duration":12.3,"spanCount":2,"services":["db","web"]});
        assert_eq!(
            line("traces", &trace),
            "00:00:00.000Z  db  ERROR  12.300ms  SELECT  trace=abc  spans=2  services=db,web"
        );
        let metric = json!({"time":1000,"service":"api","name":"rate","value":1.5,"unit":""});
        assert_eq!(line("metrics", &metric), "00:00:01.000Z  api  rate  1.5");
    }
}

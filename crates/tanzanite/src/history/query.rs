//! Apply identical filtering and trace grouping to live and archived runs.
use super::{Record, CAPACITY};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Filters {
    service: Option<String>,
    #[serde(default)]
    pub(super) since: f64,
    limit: Option<usize>,
    trace_id: Option<String>,
    severity: Option<String>,
    name: Option<String>,
    errors_only: Option<bool>,
}

impl Filters {
    pub(crate) fn validate(&mut self, signal: &str) -> Result<(), &'static str> {
        if !self.since.is_finite() || self.since < 0.0 {
            return Err("since must be a nonnegative Unix timestamp in milliseconds");
        }
        if self.limit.is_some_and(|n| !(1..=CAPACITY).contains(&n)) {
            return Err("limit must be between 1 and 2000");
        }
        if [&self.service, &self.severity, &self.name]
            .into_iter()
            .flatten()
            .any(|s| s.trim().is_empty())
        {
            return Err("service, severity and name cannot be empty");
        }
        if let Some(id) = &mut self.trace_id {
            if signal == "metrics" {
                return Err("metrics do not support trace_id");
            }
            if id.len() != 32
                || !id.bytes().all(|b| b.is_ascii_hexdigit())
                || id.bytes().all(|b| b == b'0')
            {
                return Err("trace_id must be a nonzero 32-digit hexadecimal ID");
            }
            id.make_ascii_lowercase();
        }
        if (self.severity.is_some() && signal != "logs")
            || (self.name.is_some() && signal != "metrics")
            || (self.errors_only.is_some() && !matches!(signal, "spans" | "traces"))
        {
            return Err("unsupported filter for this signal");
        }
        Ok(())
    }

    fn matches(&self, value: &Value) -> bool {
        self.service.as_ref().is_none_or(|s| value["service"] == *s)
            && self.name.as_ref().is_none_or(|name| value["name"] == *name)
            && self.severity.as_ref().is_none_or(|level| {
                value["severity"]
                    .as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case(level))
            })
            && (self.errors_only != Some(true) || value["error"] == true)
    }

    // Group before filtering by service or failure. A downstream failure
    // contributes to its root's trace even if the root itself succeeded.
    fn traces(&self, rows: Vec<Record>) -> Vec<Value> {
        let mut grouped = BTreeMap::<&str, Vec<&Record>>::new();
        for row in &rows {
            if let Some(id) = row.value["traceId"].as_str() {
                grouped.entry(id).or_default().push(row);
            }
        }
        let mut groups: Vec<_> = grouped.into_iter().collect();
        groups.sort_by(|(_, a), (_, b)| a[0].time.total_cmp(&b[0].time));
        groups
            .into_iter()
            .filter_map(|(id, spans)| {
                let error = spans.iter().any(|s| s.value["error"] == true);
                let services: BTreeSet<_> = spans
                    .iter()
                    .filter_map(|s| s.value["service"].as_str())
                    .collect();
                if self.errors_only == Some(true) && !error
                    || self
                        .service
                        .as_deref()
                        .is_some_and(|s| !services.contains(s))
                {
                    return None;
                }
                let root = spans
                    .iter()
                    .copied()
                    .find(|s| s.value["parentSpanId"].is_null())
                    .unwrap_or(spans[0]);
                let start = spans[0].time;
                let duration = spans
                    .iter()
                    .map(|s| (s.time - start) + s.value["duration"].as_f64().unwrap_or_default())
                    .fold(0.0, f64::max);
                Some(json!({
                    "traceId": id, "name": root.value["name"], "service": root.value["service"],
                    "start": start, "duration": duration, "spanCount": spans.len(),
                    "services": services, "error": error,
                }))
            })
            .collect()
    }

    pub(super) fn apply(self, signal: &str, rows: Vec<Record>) -> Value {
        let default = if signal == "spans" && self.trace_id.is_some() {
            CAPACITY
        } else {
            100
        };
        let limit = self.limit.unwrap_or(default);
        let matching = rows.into_iter().filter(|r| {
            self.trace_id
                .as_ref()
                .is_none_or(|id| r.value["traceId"] == *id)
        });
        let mut values = if signal == "traces" {
            self.traces(matching.collect())
        } else {
            matching
                .map(|r| r.value)
                .filter(|v| self.matches(v))
                .collect()
        };
        values.drain(..values.len().saturating_sub(limit));
        let mut result = json!({});
        result[signal] = Value::Array(values);
        result
    }
}

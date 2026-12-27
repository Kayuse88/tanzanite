//! Read-only queries for the authenticated control listener. Both the dashboard
//! and CLI use the same redacted records, regardless of the export transport.
use std::collections::{BTreeMap, BTreeSet};

use axum::{
    extract::{Path, Query, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{Collector, Record, Shared, CAPACITY};

impl Collector {
    pub(in crate::host) fn control(&self) -> Router {
        Router::new()
            .route("/v1/otel/{signal}", get(query))
            .with_state(self.store.clone())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Filters {
    service: Option<String>,
    #[serde(default)]
    since: f64,
    limit: Option<usize>,
    trace_id: Option<String>,
    severity: Option<String>,
    name: Option<String>,
    errors_only: Option<bool>,
}

impl Filters {
    fn validate(&mut self, signal: &str) -> Result<(), &'static str> {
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
    fn traces(&self, rows: Vec<&Record>) -> Vec<Value> {
        let mut grouped = BTreeMap::<&str, Vec<&Record>>::new();
        for row in rows {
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
}

fn latest<T: Serialize>(signal: &str, rows: &[T], limit: usize) -> Response {
    let window = &rows[rows.len().saturating_sub(limit)..];
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(BTreeMap::from([(signal, window)])),
    )
        .into_response()
}

async fn query(
    State(store): State<Shared>,
    Path(signal): Path<String>,
    Query(mut filters): Query<Filters>,
) -> Result<Response, (StatusCode, &'static str)> {
    filters
        .validate(&signal)
        .map_err(|detail| (StatusCode::BAD_REQUEST, detail))?;
    // Only copy the requested history's Arc pointers under the ingestion lock.
    let history = {
        let store = store.lock().unwrap();
        match signal.as_str() {
            "logs" => &store.logs,
            "traces" | "spans" => &store.spans,
            "metrics" => &store.metrics,
            _ => return Err((StatusCode::NOT_FOUND, "unknown telemetry signal")),
        }
        .clone()
    };
    tokio::task::spawn_blocking(move || {
        let default = if signal == "spans" && filters.trace_id.is_some() {
            CAPACITY
        } else {
            100
        };
        let limit = filters.limit.unwrap_or(default);
        let mut records = history.recent(filters.since);
        if let Some(id) = filters.trace_id.as_ref() {
            records.retain(|row| row.value["traceId"] == *id);
        }
        if signal == "traces" {
            latest(&signal, &filters.traces(records), limit)
        } else {
            let values: Vec<_> = records
                .into_iter()
                .map(|r| &r.value)
                .filter(|v| filters.matches(v))
                .collect();
            latest(&signal, &values, limit)
        }
    })
    .await
    .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "telemetry query failed"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::telemetry::{commit, Redactor, Signal, MAX_BYTES};
    use axum::body::{to_bytes, Body};
    use axum::http::Request;
    use tower::ServiceExt;

    const TRACE: &str = "1234567890abcdef1234567890abcdef";

    fn add(collector: &Collector, signal: Signal, value: Value) {
        let time = value["time"]
            .as_f64()
            .or_else(|| value["start"].as_f64())
            .unwrap();
        commit(&collector.store, signal, vec![Record { time, value }]);
    }

    async fn get_response(app: &Router, path: &str) -> Response {
        let request = Request::get(format!("/v1/otel/{path}"))
            .body(Body::empty())
            .unwrap();
        app.clone().oneshot(request).await.unwrap()
    }

    async fn read(app: &Router, path: &str) -> Value {
        let response = get_response(app, path).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        serde_json::from_slice(&to_bytes(response.into_body(), MAX_BYTES).await.unwrap()).unwrap()
    }

    #[tokio::test]
    async fn queries_only_recent_matching_logs_in_time_order_and_preserves_metrics() {
        let collector = Collector::new(Redactor::default());
        let app = collector.control();
        for (time, service, severity) in [
            (30, "api", "WARN"),
            (10, "api", "WARN"),
            (20, "api", "WARN"),
            (40, "app", "WARN"),
            (50, "api", "INFO"),
        ] {
            let value =
                json!({"time": time, "service": service, "severity": severity, "traceId": TRACE});
            add(&collector, Signal::Logs, value);
        }
        let data = read(
            &app,
            &format!(
                "logs?service=api&severity=warn&limit=2&trace_id={}",
                TRACE.to_uppercase()
            ),
        )
        .await;
        let times: Vec<_> = data["logs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["time"].as_u64().unwrap())
            .collect();
        assert_eq!(times, [20, 30]);
        assert_eq!(
            read(&app, "logs?since=30").await["logs"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        let metric = json!({"time":2, "service":"api", "name":"latency", "distribution":{"buckets":[{"count":17}]}});
        add(&collector, Signal::Metrics, metric.clone());
        assert_eq!(
            read(&app, "metrics?name=latency").await,
            json!({"metrics":[metric]})
        );
        assert_eq!(
            read(&app, "metrics?name=other").await,
            json!({"metrics":[]})
        );
    }

    #[tokio::test]
    async fn traces_filter_and_limit_whole_groups_but_spans_filter_individual_records() {
        let collector = Collector::new(Redactor::default());
        let root = json!({"traceId":TRACE, "name":"GET /", "start":12, "duration":2, "service":"api", "error":false});
        let child = json!({"traceId":TRACE, "name":"query", "start":10, "duration":8, "service":"db", "parentSpanId":"abc", "error":true});
        let other = json!({"traceId":"00000000000000000000000000000001", "service":"jobs", "name":"task", "start":14, "duration":4});
        for value in [root, child.clone(), other] {
            add(&collector, Signal::Traces, value);
        }
        let app = collector.control();
        let summary = json!({"traces":[{"traceId":TRACE, "service":"api", "name":"GET /", "start":10.0, "duration":8.0, "error":true, "spanCount":2, "services":["api","db"]}]});
        assert_eq!(read(&app, "traces?service=db&limit=1").await, summary);
        assert_eq!(
            read(&app, "traces?service=api&errors_only=true").await,
            summary
        );
        assert_eq!(
            read(&app, "traces?service=api&since=11&errors_only=true").await,
            json!({"traces":[]})
        );
        assert_eq!(
            read(&app, &format!("spans?trace_id={TRACE}&errors_only=true")).await,
            json!({"spans":[child]})
        );
        assert_eq!(
            read(&app, "spans?service=api&errors_only=true").await,
            json!({"spans":[]})
        );
    }

    #[tokio::test]
    async fn trace_drilldown_includes_more_than_the_default_page_of_spans() {
        let collector = Collector::new(Redactor::default());
        for start in 0..105 {
            add(
                &collector,
                Signal::Traces,
                json!({"start": start, "traceId": TRACE}),
            );
        }
        let app = collector.control();
        let recent = read(&app, "spans").await;
        assert_eq!(recent["spans"].as_array().unwrap().len(), 100);
        assert_eq!(recent["spans"][0]["start"], 5);
        let all = read(&app, &format!("spans?trace_id={TRACE}")).await;
        assert_eq!(all["spans"].as_array().unwrap().len(), 105);
        let limited = read(&app, &format!("spans?trace_id={TRACE}&limit=1")).await;
        assert_eq!(limited["spans"].as_array().unwrap().len(), 1);
        assert_eq!(limited["spans"][0]["start"], 104);
    }

    #[tokio::test]
    async fn rejects_unknown_signals_and_invalid_or_irrelevant_filters() {
        let app = Collector::new(Redactor::default()).control();
        assert_eq!(
            get_response(&app, "other").await.status(),
            StatusCode::NOT_FOUND
        );
        for path in [
            "logs?limit=0",
            "logs?limit=2001",
            "logs?since=-1",
            "spans?since=NaN",
            "traces?trace_id=abcd",
            "traces?trace_id=00000000000000000000000000000000",
            "metrics?trace_id=1234567890abcdef1234567890abcdef",
            "spans?name=query",
            "logs?errors_only=true",
            "traces?severity=WARN",
            "logs?unknown=true",
            "logs?service=",
        ] {
            assert_eq!(
                get_response(&app, path).await.status(),
                StatusCode::BAD_REQUEST,
                "{path}"
            );
        }
    }
}

//! Read-only queries for the authenticated control listener. Both the dashboard
//! and CLI use the same redacted records, regardless of the export transport.

use axum::{
    extract::{Path, Query, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};

use super::{Collector, Store};
use crate::history::Filters;

impl Collector {
    pub(in crate::host) fn control(&self) -> Router {
        Router::new()
            .route("/v1/otel/{signal}", get(query))
            .with_state(self.store.clone())
    }
}

async fn query(
    State(store): State<Store>,
    Path(signal): Path<String>,
    Query(mut filters): Query<Filters>,
) -> Result<Response, (StatusCode, &'static str)> {
    filters
        .validate(&signal)
        .map_err(|detail| (StatusCode::BAD_REQUEST, detail))?;

    if !matches!(signal.as_str(), "logs" | "traces" | "spans" | "metrics") {
        return Err((StatusCode::NOT_FOUND, "unknown telemetry signal"));
    }
    tokio::task::spawn_blocking(move || {
        let data = store.query(&signal, filters)?;
        Ok::<_, anyhow::Error>(([(header::CACHE_CONTROL, "no-store")], Json(data)).into_response())
    })
    .await
    .ok()
    .and_then(Result::ok)
    .ok_or((StatusCode::INTERNAL_SERVER_ERROR, "telemetry query failed"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::telemetry::{Record, Redactor, Signal, MAX_BYTES};
    use axum::body::{to_bytes, Body};
    use axum::http::Request;
    use serde_json::{json, Value};
    use tower::ServiceExt;

    const TRACE: &str = "1234567890abcdef1234567890abcdef";

    fn add(collector: &Collector, signal: Signal, value: Value) {
        let time = value["time"]
            .as_f64()
            .or_else(|| value["start"].as_f64())
            .unwrap();
        collector
            .store
            .commit(signal, vec![Record { time, value }])
            .unwrap();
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

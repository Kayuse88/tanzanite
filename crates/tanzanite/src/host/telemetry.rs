//! Per-Host OTLP/HTTP and OTLP/gRPC ingestion, with a shared bounded history
//! for the authenticated CLI and dashboard readers.
mod convert;
mod grpc;
mod query;
#[cfg(test)]
mod tests;

use crate::history::{Record, Signal, Store, BUCKET_CAPACITY};
use std::io::Read;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use flate2::read::MultiGzDecoder;
use prost::Message;
use serde::{Deserialize, Serialize};

use crate::host::redaction::Redactor;

const MAX_BYTES: usize = 4 * 1024 * 1024;
const JSON: &str = "application/json";
const PROTOBUF: &str = "application/x-protobuf";

/// Both transports write to the same bounded histories. The listener forwarded
/// to containers has no access to snapshots or to dashboard/control routes.
#[derive(Clone)]
pub(super) struct Collector {
    store: Store,
    redactor: Redactor,
}

impl Collector {
    #[cfg(test)]
    pub fn new(redactor: Redactor) -> Self {
        Self::with_store(redactor, Store::new(None).unwrap())
    }

    pub fn with_store(redactor: Redactor, store: Store) -> Self {
        Self { store, redactor }
    }

    pub fn dashboard(&self) -> Router {
        // Keep accepting manual HTTP exports to the dashboard URL. Automatic
        // exporters always use the independent ingestion-only listener.
        Router::new()
            .route("/api/telemetry", get(snapshot))
            .with_state(self.store.clone())
            .merge(self.http())
    }

    fn http(&self) -> Router {
        Router::new()
            .route("/v1/{signal}", post(receive))
            .layer(Extension(self.redactor.clone()))
            .layer(DefaultBodyLimit::max(MAX_BYTES))
            .with_state(self.store.clone())
    }

    pub fn ingestion(&self) -> Router {
        self.http().merge(grpc::routes(self.clone()))
    }
}

#[cfg(test)]
fn router(redactor: Redactor) -> Router {
    Collector::new(redactor).dashboard()
}

#[derive(Deserialize)]
struct Filter {
    #[serde(default)]
    since: f64,
}

async fn snapshot(
    State(store): State<Store>,
    Query(Filter { since }): Query<Filter>,
) -> Result<Response, StatusCode> {
    if !since.is_finite() || since < 0.0 {
        return Err(StatusCode::BAD_REQUEST);
    }

    tokio::task::spawn_blocking(move || {
        store.snapshot(since).map(|data| Json(data).into_response())
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

// OTLP/HTTP failures use the google.rpc.Status wire format.
#[derive(Message, Serialize)]
struct Failure {
    #[prost(int32, tag = "1")]
    code: i32,
    #[prost(string, tag = "2")]
    message: String,
}

async fn receive(
    State(store): State<Store>,
    Extension(redactor): Extension<Redactor>,
    Path(signal): Path<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, StatusCode> {
    let signal = match signal.as_str() {
        "logs" => Signal::Logs,
        "traces" => Signal::Traces,
        "metrics" => Signal::Metrics,
        _ => return Err(StatusCode::NOT_FOUND),
    };
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let binary = match content_type.as_str() {
        PROTOBUF => true,
        JSON => false,
        _ => return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE),
    };
    let compressed = match headers.get(header::CONTENT_ENCODING) {
        None => false,
        Some(v) if v.as_bytes().eq_ignore_ascii_case(b"identity") => false,
        Some(v) if v.as_bytes().eq_ignore_ascii_case(b"gzip") => true,
        _ => return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE),
    };

    let batch = tokio::task::spawn_blocking(move || {
        let mut expanded = Vec::new();
        let body = if compressed {
            MultiGzDecoder::new(&bytes[..])
                .take(MAX_BYTES as u64 + 1)
                .read_to_end(&mut expanded)
                .map_err(|_| StatusCode::BAD_REQUEST)?;
            if expanded.len() > MAX_BYTES {
                return Err(StatusCode::PAYLOAD_TOO_LARGE);
            }
            &expanded[..]
        } else {
            &bytes[..]
        };
        let rows = convert::decode(signal, binary, body, &redactor)?;
        store
            .commit(signal, rows)
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    if let Err(status) = batch {
        let (code, message) = if status == StatusCode::PAYLOAD_TOO_LARGE {
            (8, "Batch too large")
        } else if status == StatusCode::INTERNAL_SERVER_ERROR {
            (13, "Telemetry storage failed")
        } else {
            (3, "Invalid OTLP payload")
        };
        let failure = Failure {
            code,
            message: message.into(),
        };
        return Ok(if binary {
            (
                status,
                [(header::CONTENT_TYPE, PROTOBUF)],
                failure.encode_to_vec(),
            )
                .into_response()
        } else {
            (status, Json(failure)).into_response()
        });
    }
    Ok(if binary {
        ([(header::CONTENT_TYPE, PROTOBUF)], ()).into_response()
    } else {
        ([(header::CONTENT_TYPE, JSON)], "{}").into_response()
    })
}

//! Read-only recordings and retention controls on the authenticated dashboard listener.
//! No historical identifier can be used as a live control target.
use super::Console;
use crate::history::{self, Recording, RunInfo, Writer};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use std::{path::PathBuf, sync::Arc};

#[derive(Clone)]
struct Catalog {
    host: Option<Arc<PathBuf>>,
    current: String,
}

pub(super) fn routes(writer: &Writer) -> Router {
    Router::new()
        .route("/api/runs", get(list))
        .route("/api/runs/{id}", get(session))
        .route("/api/runs/{id}/pin", post(set_pin))
        .route("/api/runs/{id}/telemetry", get(telemetry))
        .route("/api/runs/{id}/logs", get(logs))
        .with_state(Catalog {
            host: writer.persistent().then(|| Arc::new(writer.host.clone())),
            current: writer.id.to_string(),
        })
}

async fn list(State(catalog): State<Catalog>) -> Result<Json<Vec<RunInfo>>, StatusCode> {
    let Some(host) = catalog.host else {
        return Ok(Json(Vec::new()));
    };
    tokio::task::spawn_blocking(move || {
        let mut runs = history::list(&host).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        runs.retain(|r| r.id != catalog.current && r.state != "running");
        Ok(Json(runs))
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
}

// Open on a blocking worker. This also keeps SQLite or filesystem diagnostics
// (including local paths) out of browser responses.
async fn with_recording(
    catalog: Catalog,
    id: String,
    load: impl FnOnce(Recording) -> Result<Response, StatusCode> + Send + 'static,
) -> Result<Response, StatusCode> {
    let host = catalog.host.ok_or(StatusCode::NOT_FOUND)?;
    if id == catalog.current {
        return Err(StatusCode::NOT_FOUND);
    }
    tokio::task::spawn_blocking(move || {
        let run = history::open(&host, &id).map_err(|_| StatusCode::NOT_FOUND)?;
        load(run)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
}

async fn session(
    State(catalog): State<Catalog>,
    Path(id): Path<String>,
) -> Result<Response, StatusCode> {
    with_recording(catalog, id, |run| {
        let view = run
            .session()
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        Ok(Json(view).into_response())
    })
    .await
}

#[derive(Deserialize)]
struct Pin {
    pinned: bool,
}

async fn set_pin(
    State(catalog): State<Catalog>,
    Path(id): Path<String>,
    Json(Pin { pinned }): Json<Pin>,
) -> Result<Response, StatusCode> {
    with_recording(catalog, id, move |mut run| {
        run.set_pinned(pinned)
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        Ok(StatusCode::NO_CONTENT.into_response())
    })
    .await
}

#[derive(Deserialize)]
struct Window {
    #[serde(default)]
    since: f64,
}

async fn telemetry(
    State(catalog): State<Catalog>,
    Path(id): Path<String>,
    Query(Window { since }): Query<Window>,
) -> Result<Response, StatusCode> {
    if !since.is_finite() || since < 0. {
        return Err(StatusCode::BAD_REQUEST);
    }
    with_recording(catalog, id, move |run| {
        let data = run
            .snapshot(since)
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        Ok(Json(data).into_response())
    })
    .await
}

async fn logs(
    State(catalog): State<Catalog>,
    Path(id): Path<String>,
    Query(q): Query<Console>,
) -> Result<Response, StatusCode> {
    if q.follow || !matches!(q.source.as_deref(), None | Some("stdout" | "stderr")) {
        return Err(StatusCode::BAD_REQUEST);
    }
    with_recording(catalog, id, move |run| {
        let text = run
            .logs(&q.name, q.source.as_deref().unwrap_or("stdout"))
            .map_err(|_| StatusCode::NOT_FOUND)?;
        Ok(text.into_response())
    })
    .await
}

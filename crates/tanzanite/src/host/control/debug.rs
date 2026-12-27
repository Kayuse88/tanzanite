//! Local attach targets for editor extensions. This route lives on the
//! authenticated control listener and is never mounted on the dashboard.
use axum::{extract::State, http::header, http::StatusCode, response::IntoResponse, Json};
use serde::Serialize;

use super::Api;

#[derive(Serialize)]
struct DebugTargets {
    version: u8,
    run_id: String,
    targets: Vec<DebugTarget>,
}

#[derive(Serialize)]
struct DebugTarget {
    kind: &'static str,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    resource: Option<String>,
    pid: u32,
    language: &'static str,
    // Display only. Editors attach by PID and never execute a server-supplied path.
    program: String,
}

pub(super) async fn targets(State(api): State<Api>) -> Result<impl IntoResponse, StatusCode> {
    if api.stop.is_cancelled() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let host = std::env::current_exe().unwrap_or_default();
    let redactor = &api.parameters.redactor;
    let mut targets = vec![DebugTarget {
        kind: "host",
        name: "host".into(),
        resource: None,
        pid: std::process::id(),
        language: "rust",
        program: redactor.redact(&host.file_name().unwrap_or_default().to_string_lossy()),
    }];

    // The control snapshot excludes stale PIDs during stops and restarts. A
    // replica can be running while a sibling is still starting or has failed.
    for view in api.snapshot().map_err(|(status, _)| status)? {
        if !matches!(view.status.kind.as_str(), "process" | "task") {
            continue;
        }
        let resource = view.status.name;
        let language = api
            .debug_languages
            .get(&resource)
            .copied()
            .unwrap_or("native");
        let program = redactor.redact(&view.command);
        let single = view.status.pid.map(|pid| (resource.clone(), pid));
        for (name, pid) in single.into_iter().chain(view.replica_pids) {
            targets.push(DebugTarget {
                kind: "process",
                name,
                resource: Some(resource.clone()),
                pid,
                language,
                program: program.clone(),
            });
        }
    }
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(DebugTargets {
            version: 1,
            run_id: api.run_id.to_string(),
            targets,
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{
        backend::Client,
        control::{router, Action},
        dcp::native::Native,
        observe::{kind, Observation},
        parameters::Parameters,
        redaction::Redactor,
    };
    use crate::Host;
    use axum::{
        body::{to_bytes, Body},
        http::Request,
    };
    use serde_json::{json, Value};
    use std::sync::Arc;
    use tower::ServiceExt;
    use uuid::Uuid;

    #[tokio::test]
    async fn only_authenticated_clients_see_current_local_attach_targets() {
        let host = Host::new();
        host.add_process("web", "private/secret-server")
            .replicas(3)
            .arg("private-argument")
            .env("TOKEN", "private-token");
        host.add_process("host", "migrate").run_to_completion();
        host.add_container("db", "postgres");
        let model = Arc::new(host.build().unwrap().model);
        let mut parameters = Parameters::default();
        parameters.redactor = Redactor::new(["secret".into()]);
        let parameters = Arc::new(parameters);
        let observed = Arc::new(Observation::default());
        // Simulate runtime events without launching processes or a container engine.
        let native = Native::start(&model, false, parameters.clone(), observed.clone())
            .await
            .unwrap();
        let api = Api {
            run_id: Uuid::new_v4(),
            runtime: crate::Runtime::Rust,
            startup_complete: Default::default(),
            debug_languages: Default::default(),
            ca: None,
            telemetry: crate::host::telemetry::Collector::new(parameters.redactor.clone()),
            parameters,
            client: Client::Rust(native),
            model: model.clone(),
            observed: observed.clone(),
            controls: Default::default(),
            inputs: Default::default(),
            stop: Default::default(),
        };
        let update = |i: usize, name: &str, state: &str, pid: u32| {
            observed.update_local(kind(&model.resources[i]), name, Some(json!({
                "metadata":{"name":name}, "status":{"state":state, "pid":pid, "message":"private-log"}
            })), &[]);
        };
        update(0, "web-1", "Running", 123);
        update(0, "web-2", "Exited", 124);
        update(0, "web-3", "Running", 0);
        update(1, "host", "Running", 125);
        update(2, "db", "Running", 126);
        let app = router(api.clone(), "control-token");
        let request = |token| {
            app.clone().oneshot(
                Request::get("/v1/debug/targets")
                    .header(header::AUTHORIZATION, token)
                    .body(Body::empty())
                    .unwrap(),
            )
        };
        assert_eq!(
            request("Bearer wrong").await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        let get = || async {
            let response = request("Bearer control-token").await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
            serde_json::from_slice::<Value>(&bytes).unwrap()
        };
        let snapshot = get().await;
        assert_eq!(snapshot["version"], 1);
        assert_eq!(snapshot["run_id"], api.run_id.to_string());
        assert_eq!(
            snapshot["targets"],
            json!([
                {"kind":"host","name":"host","pid":std::process::id(),"language":"rust",
                    "program":std::env::current_exe().unwrap().file_name().unwrap().to_string_lossy()},
                {"kind":"process","resource":"web","name":"web-1","pid":123,"language":"native","program":"***-server"},
                {"kind":"process","resource":"host","name":"host","pid":125,"language":"native","program":"migrate"},
            ])
        );
        for sensitive in ["private", "secret", "control-token"] {
            assert!(!snapshot.to_string().contains(sensitive));
        }

        update(1, "host", "Finished", 125);
        update(0, "web-2", "Running", 127);
        let mut commands = api.controls.register("web");
        let mut restart = std::pin::pin!(api.act("web", Action::Restart));
        let command = tokio::select! {
            command = commands.recv() => command.unwrap(),
            result = &mut restart => panic!("restart failed to reach control queue: {result:?}"),
        };
        assert_eq!(get().await["targets"].as_array().unwrap().len(), 1);
        update(0, "web-1", "Running", 222);
        api.controls.finish("web");
        command.reply.send(Ok(())).unwrap();
        restart.await.unwrap();
        assert_eq!(get().await["targets"][1]["pid"], 222);
        api.stop.cancel();
        assert_eq!(
            request("Bearer control-token").await.unwrap().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[cfg(all(feature = "rust", feature = "javascript", feature = "python"))]
    #[test]
    fn language_hints_come_from_integrations_and_survive_build() -> anyhow::Result<()> {
        let app = Host::new();
        let directory = tempfile::tempdir()?;
        std::fs::write(directory.path().join("server.js"), "")?;
        app.add_rust_app("api", "Cargo.toml");
        app.add_node_app("web", directory.path(), "server.js")?;
        app.add_python_module("job", directory.path(), "jobs")?;
        let languages = app.build()?.debug_languages;
        assert_eq!(languages["api"], "rust");
        assert_eq!(languages["web"], "javascript");
        assert_eq!(languages["job"], "python");
        Ok(())
    }
}

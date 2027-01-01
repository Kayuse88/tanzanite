use std::env;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::host::backend::Session;
use crate::host::dcp::{ContainerRequest, DcpStartCancelled};
use crate::{
    AppModel, HealthStatus, ResourceContext, ResourceEvent, ResourceKindSpec, ResourceLifecycle,
    ResourceSpec, ResourceStatus, SessionDescriptor,
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use futures_util::{future, stream, FutureExt, TryStreamExt};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::host::control::{router, Action, Api, Controls, Registration};
use crate::host::dashboard::Dashboard;
use crate::host::discovery::Discovery;
use crate::host::observe::{kind, terminal, Observation};
use crate::host::telemetry::Collector;
use crate::host::Parameters;
use crate::service_name;
use crate::Application;

pub(crate) async fn run(app: Application) -> Result<()> {
    // Fail before polling preparations or starting the runtime when inputs are missing.
    let parameters = Arc::new(Parameters::for_model(&app.model)?);
    run_session(app, parameters.clone(), CancellationToken::new(), None)
        .await
        .map_err(|error| parameters.sanitize_error(error))
}

pub(crate) async fn start(
    app: Application,
    stop: CancellationToken,
    ready: tokio::sync::oneshot::Sender<Api>,
) -> Result<()> {
    let parameters = Arc::new(Parameters::for_model(&app.model)?);
    run_session(app, parameters.clone(), stop, Some(ready))
        .await
        .map_err(|error| parameters.sanitize_error(error))
}

async fn run_session(
    app: Application,
    parameters: Arc<Parameters>,
    stop: CancellationToken,
    ready: Option<tokio::sync::oneshot::Sender<Api>>,
) -> Result<()> {
    let runtime = app.runtime()?;
    let background = ready.is_some();
    let run_id = if background {
        Uuid::new_v4()
    } else {
        match env::var("TANZANITE_RUN_ID") {
            Ok(id) => Uuid::parse_str(&id).context("invalid TANZANITE_RUN_ID")?,
            Err(_) => Uuid::new_v4(),
        }
    };
    let current = crate::host_path(".")?
        .canonicalize()
        .context("resolve Host directory")?;
    let workspace = crate::host::environment::workspace(&current).await?;
    let workspace_dir = workspace.clone();
    let recording = tokio::task::spawn_blocking(move || {
        crate::history::Writer::begin(current, &workspace_dir, run_id, runtime)
    })
    .await?
    .context("initialize run history")?;
    // Unpublish only after history is readable. The CLI uses registration
    // removal as the acknowledgement of a completed shutdown.
    let mut registration = None;
    let result = execute_session(
        app,
        parameters,
        stop,
        ready,
        workspace,
        &recording,
        &mut registration,
    )
    .await;
    let success = result.is_ok();
    let saved = tokio::task::spawn_blocking(move || recording.finish(success)).await?;
    drop(registration);
    result.and(saved.context("finalize run history"))
}

async fn execute_session(
    mut app: Application,
    parameters: Arc<Parameters>,
    stop: CancellationToken,
    ready: Option<tokio::sync::oneshot::Sender<Api>>,
    workspace: PathBuf,
    recording: &crate::history::Writer,
    registration: &mut Option<Registration>,
) -> Result<()> {
    let background = ready.is_some();
    let run_id = recording.id;
    let runtime = recording.runtime;
    let current = recording.host.clone();
    let deadline = env::var("TANZANITE_RESOURCE_TIMEOUT_SECS")
        .ok()
        .map(|s| s.parse::<u64>())
        .transpose()
        .context("invalid resource startup timeout")?
        .unwrap_or(120);
    ensure!(deadline > 0, "resource startup timeout must be positive");
    let deadline = Duration::from_secs(deadline);

    let mut signals = if background {
        tokio::task::JoinSet::new()
    } else {
        signals(stop.clone())?
    };
    let mut directory_builder = tempfile::Builder::new();
    directory_builder.prefix("tanzanite-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        directory_builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let directory = directory_builder.tempdir()?;
    let debug = Arc::new(crate::host::debug::DebugSession::for_run(
        run_id,
        background,
        &parameters,
    ));
    // Keep the compiled Go commands in the private session directory through
    // restarts and shutdown. Neither model inspection nor Compose builds them.
    #[cfg(feature = "go")]
    for spec in &app.model.resources {
        let Some(go) = app.go_apps.remove(&spec.name) else {
            continue;
        };
        let output = directory.path().join("go").join(&spec.name);
        let parameters = parameters.clone();
        let debugging = spec.lifecycle == ResourceLifecycle::Service && debug.delve.is_some();
        app.preparations.insert(
            spec.name.clone(),
            Box::pin(async move { go.build(output, debugging, &parameters).await }),
        );
    }
    let debug_languages = Arc::new(std::mem::take(&mut app.debug_languages));
    let mut model = tokio::select! {
        biased;
        _ = stop.cancelled() => return Ok(()),
        result = prepare(app, &current, &parameters) => result?,
    };

    let certificates = crate::host::certificates::provision(&mut model)?;
    let dashboard = if background {
        None
    } else {
        Dashboard::bind(&model).await?
    };
    // Workloads (including container tunnels) can only reach ingestion on
    // this port. Neither the control API nor the optional UI is served here.
    let receiver = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .context("bind Host OTLP receiver")?;
    let otlp = receiver.local_addr()?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let descriptor = SessionDescriptor {
        run_id: run_id.to_string(),
        workspace,
        address: listener.local_addr()?,
        token: Uuid::new_v4().to_string(),
        pid: std::process::id(),
    };
    crate::host::environment::configure_processes(
        &mut model,
        &descriptor.run_id,
        &current,
        &descriptor.workspace,
        dashboard.as_ref().map(Dashboard::origin),
        otlp,
        |key| env::var_os(key).is_some(),
    );
    crate::host::dcp::prepare_initialization(&mut model, &current, directory.path())?;
    let observed = Arc::new(Observation::default());
    let mut session = match Session::start(
        runtime,
        &directory.path().join("dcp"),
        &model,
        &parameters,
        &observed,
        &stop,
    )
    .await
    {
        Ok(session) => session,
        Err(error) if error.is::<DcpStartCancelled>() => return Ok(()),
        Err(error) => {
            if directory.path().join("dcp.log").is_file() {
                let path = directory.keep().join("dcp.log");
                return Err(error.context(format!("DCP diagnostics at {}", path.display())));
            }
            return Err(error);
        }
    };
    let client = session.client();
    let model = Arc::new(model);

    let api = Api {
        run_id,
        runtime,
        startup_complete: Default::default(),
        debug_languages,
        debug,
        telemetry: Collector::with_store(parameters.redactor.clone(), recording.store.clone()),
        ca: certificates.as_ref().map(|tls| tls.ca.clone()),
        parameters: parameters.clone(),
        client: client.clone(),
        model: model.clone(),
        observed: observed.clone(),
        controls: Arc::new(Controls::default()),
        inputs: Arc::new(crate::host::input::Inputs::default()),
        stop: stop.clone(),
    };
    let execution = async {
        let _watches = client.watch(&observed, &model);
        let router = router(api.clone(), &descriptor.token);
        if !background {
            *registration = Some(Registration::publish(&descriptor)?);
        }
        eprintln!("Tanzanite session {run_id}");
        eprintln!("Runtime: {runtime}");
        let dashboard_server = async {
            match dashboard {
                Some(server) => server.serve(api.clone(), &descriptor, recording).await,
                None => future::pending().await,
            }
        };
        let server = async {
            axum::serve(listener, router)
                .await
                .context("Host control server stopped")
        };
        tokio::select! {
            biased;
            _ = stop.cancelled() => Ok(()),
            result = dashboard_server => result,
            result = axum::serve(receiver, api.telemetry.ingestion())
                .with_graceful_shutdown(stop.clone().cancelled_owned()) => result.context("OTLP receiver stopped"),
            result = run_resources(&api, &current, deadline, otlp, ready) => result,
            result = server => result,
            result = api.record_snapshots(&recording.store), if recording.persistent() => result,
            result = session.monitor() => result,
            signal = signals.join_next(), if !background => match signal {
                Some(Ok(Ok(()))) => Ok(()),
                Some(Ok(Err(error))) => Err(error),
                Some(Err(error)) => Err(error.into()),
                None => Err(anyhow!("shutdown signal handlers stopped")),
            }
        }
    }
    .await;

    stop.cancel();
    // Capture the last observed status and redacted output while the runtime
    // still owns the log streams, even if launch failed.
    let snapshot = if recording.persistent() {
        api.archive(&recording.store).await
    } else {
        Ok(())
    };
    // Hook failures must never prevent runtime teardown.
    let live = model
        .resources
        .iter()
        .rev()
        .filter(|r| {
            !r.hooks.is_empty()
                && !r.is_persistent_container()
                && observed
                    .status(r)
                    .is_ok_and(|s| s.state.eq_ignore_ascii_case("running"))
        })
        .collect::<Vec<_>>();
    let stopping = shutdown_hooks(&live, &observed, ResourceEvent::Stopping, deadline).await;
    let cleanup = session.shutdown().await;
    let stopped = if cleanup.is_ok() {
        shutdown_hooks(&live, &observed, ResourceEvent::Stopped, deadline).await
    } else {
        Ok(())
    };
    if let Err(error) = cleanup {
        let path = directory.keep();
        let message = format!(
            "{runtime} runtime cleanup could not be confirmed: {error:#}; session directory {}",
            path.display()
        );
        return match execution {
            Ok(()) => Err(anyhow!(message)),
            Err(original) => Err(anyhow!("{original:#}\n{message}")),
        };
    }
    if execution.is_err() && directory.path().join("dcp.log").is_file() {
        let path = directory.keep().join("dcp.log");
        return execution.context(format!(
            "session failed; DCP diagnostics at {}",
            path.display()
        ));
    }
    execution.and(stopping).and(stopped).and(snapshot)
}

async fn shutdown_hooks(
    live: &[&ResourceSpec],
    observed: &Observation,
    event: ResourceEvent,
    deadline: Duration,
) -> Result<()> {
    timeout(deadline, async {
        let mut result = Ok(());
        for spec in live {
            result = result.and(emit(spec, observed, event).await);
        }
        result
    })
    .await
    .context("shutdown hook deadline exceeded")?
}

async fn prepare(app: Application, current: &Path, _parameters: &Parameters) -> Result<AppModel> {
    let Application {
        mut model,
        mut preparations,
        ..
    } = app;
    // Expand before adding Host defaults. Keep endpoint values symbolic until
    // The runtime allocates addresses for the consumer's network.
    for index in 0..model.resources.len() {
        let imported = model.reference_env(&model.resources[index])?;
        let resource = &mut model.resources[index];
        resource.env.extend(imported);
        // External connection strings are inputs, not nodes in the workload graph.
        resource.references.retain(|reference| {
            !model
                .parameters
                .iter()
                .any(|p| p.name == reference.resource)
        });
    }
    #[cfg(any(
        feature = "turbo",
        feature = "pnpm",
        feature = "javascript",
        feature = "bun",
        feature = "yarn"
    ))]
    app.workspaces.prepare(&mut model, _parameters).await?;
    let jobs = model.resources.iter_mut().filter_map(|resource| {
        let ResourceKindSpec::Process { program, cwd, .. } = &mut resource.kind else {
            return None;
        };
        let preparation = preparations.remove(&resource.name)?;
        let name = &resource.name;
        Some(async move {
            let artifact = preparation
                .await
                .with_context(|| format!("preparing process '{name}'"))?;
            let directory = cwd
                .as_ref()
                .map_or_else(|| current.to_owned(), |path| current.join(path));
            *program = resolve_program(&directory.join(artifact), &directory)
                .with_context(|| format!("resolving prepared executable for process '{name}'"))?;
            Ok::<(), anyhow::Error>(())
        })
    });
    future::try_join_all(jobs).await?;
    Ok(model)
}

fn signals(stop: CancellationToken) -> Result<tokio::task::JoinSet<Result<()>>> {
    let mut tasks = tokio::task::JoinSet::new();
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        for kind in [SignalKind::interrupt(), SignalKind::terminate()] {
            let mut signal = signal(kind)?;
            let stop = stop.clone();
            tasks.spawn(async move {
                signal.recv().await.context("signal stream closed")?;
                stop.cancel();
                Ok(())
            });
        }
    }
    #[cfg(not(unix))]
    {
        let stop = stop.clone();
        tasks.spawn(async move {
            tokio::signal::ctrl_c().await?;
            stop.cancel();
            Ok(())
        });
    }
    if env::var("TANZANITE_CLI_PARENT").as_deref() == Ok("1") {
        // A blocking stdin read on the Tokio blocking pool prevents runtime shutdown
        // when Host exits before the parent closes the pipe.
        std::thread::Builder::new()
            .name("tanzanite-parent".into())
            .spawn(move || {
                use std::io::Read;
                // The parent owns shutdown until it explicitly hands off a
                // ready Host. EOF, including CLI failure during startup, stops it.
                let mut message = [0; 7];
                let mut pipe = io::stdin().lock();
                if pipe.read_exact(&mut message).is_ok() && &message == b"detach\n" {
                    return;
                }
                stop.cancel();
            })?;
    }
    Ok(tasks)
}

async fn run_resources(
    api: &Api,
    current: &Path,
    deadline: Duration,
    otlp: SocketAddr,
    ready: Option<tokio::sync::oneshot::Sender<Api>>,
) -> Result<()> {
    let mut discovery = Discovery::default();
    let (model, client, observed) = (&api.model, &api.client, &api.observed);
    let (pre_start, scheduled): (Vec<_>, Vec<_>) = model
        .resources
        .iter()
        .partition(|r| model.is_pre_start_task(r));
    let services = model
        .resources
        .iter()
        .flat_map(|r| r.endpoints.iter().map(|e| service_name(&r.name, &e.name)))
        .collect::<Vec<_>>();
    timeout(
        deadline,
        future::try_join_all(services.iter().map(|name| client.create_service(name))),
    )
    .await
    .context("timed out creating services")??;
    timeout(
        deadline,
        discovery.provision(model, client, observed, api.run_id, current, otlp),
    )
    .await
    .context("timed out preparing the container network and tunnels")??;
    let discovery = &discovery;
    // Standalone container tasks may need the OTLP tunnel too. Only addresses
    // and network routes are provisioned above, no service workload has started.
    for task in pre_start {
        launch_one(task, api, current, None, discovery)
            .await
            .with_context(|| format!("running startup task '{}'", task.name))?;
    }
    // A task with dependencies participates in the same graph as services.
    // Keep the probes alive during startup, normal operation and restarts.
    let _checks = crate::host::health::start(model, observed, api.ca.as_deref(), &api.parameters)?;
    // Report failures in completion order, even in large graphs where a
    // dependent waiting on a failed migration is declared ahead of the task.
    let deferred = model.deferred_resources();
    stream::iter(
        scheduled
            .iter()
            .copied()
            .filter(|s| !deferred.contains(s.name.as_str()))
            .map(Ok),
    )
    .try_for_each_concurrent(None, |r| async move {
        timeout(deadline, launch_one(r, api, current, None, discovery))
            .await
            .map_err(|_| startup_timeout(r, &api.model, observed, deadline))?
            .with_context(|| format!("starting resource '{}'", r.name))
    })
    .await?;

    // The Host owns in-flight commands. Disconnecting an HTTP client cannot
    // interrupt a restart, and shutdown drops all workers before runtime cleanup.
    let workers = scheduled
        .into_iter()
        .map(|spec| {
            let deferred_start = deferred.contains(spec.name.as_str()) && !spec.explicit_start;
            let mut commands = if !deferred_start && spec.lifecycle == ResourceLifecycle::Service {
                Some(api.controls.register(&spec.name))
            } else {
                None
            };
            async move {
                if deferred_start {
                    // Time spent waiting for a human to press Start does not consume
                    // the workload's startup deadline.
                    wait_for_dependencies(spec, model, observed, false).await?;
                    timeout(deadline, launch_one(spec, api, current, None, discovery))
                        .await
                        .map_err(|_| startup_timeout(spec, model, observed, deadline))??;
                    if spec.lifecycle == ResourceLifecycle::Service {
                        commands = Some(api.controls.register(&spec.name));
                    }
                }
                if let Some(mut commands) = commands {
                    while let Some(command) = commands.recv().await {
                        let operation = apply_action(command.action, spec, api, current, discovery);
                        let result = timeout(deadline, operation).await.unwrap_or_else(|_| {
                            match command.action {
                                Action::Stop | Action::Custom(_) => Err(anyhow!(
                                    "operation on '{}' timed out after {}s",
                                    spec.name,
                                    deadline.as_secs()
                                )),
                                _ => Err(startup_timeout(spec, model, observed, deadline)),
                            }
                        });
                        api.controls.finish(&spec.name);
                        let _ = command.reply.send(result);
                    }
                }
                Ok::<(), anyhow::Error>(())
            }
        })
        .collect::<Vec<_>>();
    if model
        .resources
        .iter()
        .any(|r| r.lifecycle == ResourceLifecycle::Service)
    {
        api.startup_complete
            .store(true, std::sync::atomic::Ordering::Release);
        eprintln!("Application ready");
    }
    if let Some(ready) = ready {
        if ready.send(api.clone()).is_err() {
            return Ok(());
        }
        future::try_join_all(workers).await?;
        // A background task-only application remains inspectable until shutdown.
        api.stop.cancelled().await;
    } else {
        future::try_join_all(workers).await?;
    }
    Ok(())
}

async fn callback(
    command: &crate::ResourceCommand,
    spec: &ResourceSpec,
    observed: &Observation,
    event: Option<ResourceEvent>,
) -> Result<()> {
    let mut status = observed.status(spec)?;
    // The old registration can already be gone during a restart. At shutdown
    // the watch has stopped, so its last state can still be Running.
    if event == Some(ResourceEvent::Stopped) {
        status.state = "Stopped".into();
        status.pid = None;
        status.health = None;
        status.health_message = None;
        status.message = None;
    }
    let ctx = ResourceContext {
        status,
        replicas: spec.replicas,
    };
    std::panic::AssertUnwindSafe(command.invoke(ctx))
        .catch_unwind()
        .await
        .map_err(|_| anyhow!("callback '{}' panicked on '{}'", command.name, spec.name))?
        .with_context(|| format!("callback '{}' failed on '{}'", command.name, spec.name))
}

async fn emit(spec: &ResourceSpec, observed: &Observation, event: ResourceEvent) -> Result<()> {
    for (_, hook) in spec.hooks.iter().filter(|(kind, _)| *kind == event) {
        callback(hook, spec, observed, Some(event)).await?;
    }
    Ok(())
}

async fn apply_action(
    action: Action,
    spec: &ResourceSpec,
    api: &Api,
    current: &Path,
    discovery: &Discovery,
) -> Result<()> {
    if let Action::Custom(index) = action {
        return callback(&spec.commands[index], spec, &api.observed, None).await;
    }
    if action == Action::Stop {
        emit(spec, &api.observed, ResourceEvent::Stopping).await?;
        for instance in spec.instances() {
            api.debug.retire(&instance);
        }
        stop_workload(spec, api).await?;
        api.inputs.close(&spec.name);
        api.observed.reset_health(&spec.name);
        return emit(spec, &api.observed, ResourceEvent::Stopped).await;
    }
    launch_one(spec, api, current, Some(action), discovery).await
}

async fn stop_workload(spec: &ResourceSpec, api: &Api) -> Result<()> {
    for instance in api.observed.instances(spec)? {
        if !terminal(&instance.state) && instance.state != "Pending" {
            api.client.stop_workload(kind(spec), &instance.name).await?;
        }
    }
    while api
        .observed
        .instances(spec)?
        .iter()
        .any(|s| s.state != "Pending" && !terminal(&s.state))
    {
        api.observed.change_or_tick().await;
    }
    Ok(())
}

fn ready(spec: &ResourceSpec, status: &ResourceStatus) -> bool {
    status.state.eq_ignore_ascii_case("running")
        && status.endpoints.len() == spec.endpoints.len()
        && (spec.health_checks.is_empty() || status.health == Some(HealthStatus::Healthy))
}

fn dependency<'a>(model: &'a AppModel, name: &str) -> &'a ResourceSpec {
    model
        .resources
        .iter()
        .find(|r| r.name == name)
        .expect("validated dependency")
}

fn startup_timeout<'a>(
    spec: &'a ResourceSpec,
    model: &'a AppModel,
    observed: &Observation,
    deadline: Duration,
) -> anyhow::Error {
    let mut message = format!(
        "timed out after {}s starting resource '{}'",
        deadline.as_secs(),
        spec.name
    );
    let mut pending = vec![spec];
    let mut seen = std::collections::BTreeSet::new();
    while let Some(resource) = pending.pop() {
        if !seen.insert(&resource.name) || observed.completed(&resource.name) {
            continue;
        }
        if let Ok(status) = observed.status(resource) {
            if let Some(health) = status.health.filter(|h| *h != HealthStatus::Healthy) {
                message.push_str(&format!(", '{}' is {health:?}", resource.name));
                if let Some(reason) = status.health_message {
                    message.push_str(&format!(" ({reason})"));
                }
            } else if resource.lifecycle == ResourceLifecycle::StartupTask
                && resource.name != spec.name
            {
                message.push_str(&format!(", task '{}' is {}", resource.name, status.state));
            }
            if status.state == "Pending" {
                pending.extend(
                    resource
                        .wait_dependencies()
                        .map(|name| dependency(model, name)),
                );
            }
        }
    }
    anyhow!(message)
}

async fn wait_for_dependencies(
    spec: &ResourceSpec,
    model: &AppModel,
    observed: &Observation,
    command: bool,
) -> Result<()> {
    // Failed tasks abort the startup future. Only a successful exit unblocks a waiter.
    while !spec
        .wait_for_completion
        .iter()
        .all(|r| observed.completed(&r.name))
    {
        observed.change_or_tick().await;
    }
    loop {
        let mut satisfied = true;
        for reference in &spec.wait_for_start {
            let target = dependency(model, &reference.name);
            let status = observed.status(target)?;
            if !status.state.eq_ignore_ascii_case("running") {
                if command || terminal(&status.state) {
                    bail!(
                        "dependency '{}' is not running ({})",
                        target.name,
                        status.state
                    );
                }
                satisfied = false;
            }
        }
        for reference in &spec.wait_for_ready {
            let target = dependency(model, &reference.name);
            let status = observed.status(target)?;
            if !ready(target, &status) {
                if command || terminal(&status.state) {
                    bail!(
                        "dependency '{}' is not ready ({})",
                        target.name,
                        status.health_message.as_deref().unwrap_or(&status.state)
                    );
                }
                satisfied = false;
            }
        }
        for reference in &spec.wait_for {
            if command
                && !observed
                    .status(dependency(model, &reference.resource))?
                    .state
                    .eq_ignore_ascii_case("running")
            {
                bail!("start '{}' first", reference.resource);
            }
            let target = dependency(model, &reference.resource);
            let addresses = observed.backends(target, &reference.endpoint)?;
            let expected = usize::from(target.replicas);
            if addresses.len() != expected
                || !future::join_all(addresses.into_iter().map(|addr| async move {
                    matches!(
                        timeout(Duration::from_secs(1), TcpStream::connect(addr)).await,
                        Ok(Ok(_))
                    )
                }))
                .await
                .into_iter()
                .all(|ok| ok)
            {
                satisfied = false;
            }
        }
        if satisfied {
            return Ok(());
        }
        observed.change_or_tick().await;
    }
}

async fn launch_one(
    spec: &ResourceSpec,
    api: &Api,
    current: &Path,
    action: Option<Action>,
    discovery: &Discovery,
) -> Result<()> {
    let (client, observed) = (&api.client, &api.observed);
    wait_for_dependencies(spec, &api.model, observed, action.is_some()).await?;
    if spec.lifecycle == ResourceLifecycle::StartupTask {
        eprintln!("Running startup task '{}'", spec.name);
    }
    let env_vars = discovery
        .environment(spec, &api.model, observed, &api.parameters)
        .await?;
    // Preserve the services and their public addresses. Only remove the
    // previous workload after its replacement's inputs have been validated.
    let remove_previous = async {
        if action.is_some() && observed.registered(spec) {
            if action == Some(Action::Start) {
                ensure!(
                    terminal(&observed.status(spec)?.state),
                    "resource is no longer stopped"
                );
            } else {
                emit(spec, observed, ResourceEvent::Stopping).await?;
            }
            if action == Some(Action::Restart) && spec.is_persistent_container() {
                // Deleting a persistent registration only detaches it. Stop
                // the running container first so Restart actually runs it again.
                stop_workload(spec, api).await?;
            }
            for instance in spec.instances() {
                api.debug.retire(&instance);
                client.delete_workload(kind(spec), &instance).await?;
            }
            // Drain the old status before waiting for this name to run again.
            while observed.registered(spec) {
                observed.change_or_tick().await;
            }
            if action == Some(Action::Restart) {
                emit(spec, observed, ResourceEvent::Stopped).await?;
            }
        }
        if action.is_some() && !spec.health_checks.is_empty() {
            observed.reset_health(&spec.name);
        }
        emit(spec, observed, ResourceEvent::Starting).await
    };
    let instances = spec.instances().enumerate().map(|(i, name)| {
        let mut env = env_vars.clone();
        if spec.replicas > 1 {
            env.push(("TANZANITE_REPLICA_INDEX".into(), i.to_string()));
            env.push(("TANZANITE_INSTANCE_NAME".into(), name.clone()));
        }
        (name, env)
    });
    match &spec.kind {
        ResourceKindSpec::Container { .. } => {
            let requests = instances
                .map(|(instance, env)| {
                    Ok::<_, anyhow::Error>((
                        instance,
                        ContainerRequest::prepare(
                            spec,
                            current,
                            &env,
                            discovery.network(&spec.name),
                        )?,
                    ))
                })
                .collect::<Result<Vec<_>>>()?;
            remove_previous.await?;
            future::try_join_all(
                requests
                    .into_iter()
                    .map(|(name, request)| async move { request.register(client, &name).await }),
            )
            .await?;
        }
        ResourceKindSpec::Process { program, args, cwd } => {
            let ports = spec
                .endpoints
                .iter()
                .map(|e| (service_name(&spec.name, &e.name), e.target.clone()))
                .collect::<Vec<_>>();
            let cwd = cwd
                .as_ref()
                .map_or_else(|| current.to_owned(), |path| current.join(path));
            ensure!(
                cwd.is_dir(),
                "working directory for '{}' is unavailable",
                spec.name
            );
            let program = resolve_program(program, &cwd)
                .with_context(|| format!("executable for '{}' is unavailable", spec.name))?;
            remove_previous.await?;
            let language = api
                .debug_languages
                .get(&spec.name)
                .copied()
                // Headless Delve returns its own exit code. Startup tasks
                // must propagate the Go program's exit status to wait_completion.
                .filter(|&lang| lang != "go" || spec.lifecycle == ResourceLifecycle::Service)
                .unwrap_or("native");
            future::try_join_all(instances.map(|(name, mut env)| {
                let (program, cwd, ports) = (&program, &cwd, &ports);
                async move {
                    let mut args = args.clone();
                    let program =
                        api.debug
                            .prepare(language, &name, program.clone(), &mut args, &mut env)?;
                    let (program, args) = if spec.interactive {
                        api.inputs.wrap(&spec.name, program, &args).await?
                    } else {
                        (program, args)
                    };
                    client
                        .create_executable(&name, &program, &args, cwd, &env, ports)
                        .await
                }
            }))
            .await?;
        }
    }
    if action.is_some() {
        api.controls.recreated(&spec.name);
    }
    if spec.lifecycle == ResourceLifecycle::StartupTask {
        let result = loop {
            match observed.task_finished(spec) {
                Ok(false) => observed.change_or_tick().await,
                result => break result,
            }
        };
        // The runtime removes console logs during cleanup, including on a build-only run.
        for source in ["stdout", "stderr"] {
            if let Err(error) = print_task_output(api, spec, source).await {
                eprintln!(
                    "Reading {} {source}: {:#}",
                    spec.name,
                    api.parameters.sanitize_error(error)
                );
            }
        }
        result?;
        emit(spec, observed, ResourceEvent::Completed).await?;
        observed.mark_completed(&spec.name);
        return Ok(());
    }
    let mut started = false;
    loop {
        let status = observed.status(spec)?;
        if !started && status.state.eq_ignore_ascii_case("running") {
            emit(spec, observed, ResourceEvent::Started).await?;
            started = true;
        }
        if ready(spec, &status) {
            return emit(spec, observed, ResourceEvent::Ready).await;
        }
        if terminal(&status.state) {
            bail!(
                "{}: {}",
                status.state,
                status
                    .message
                    .as_deref()
                    .unwrap_or("resource exited before becoming ready")
            );
        }
        observed.change_or_tick().await;
    }
}

async fn print_task_output(api: &Api, spec: &ResourceSpec, source: &str) -> Result<()> {
    let mut output = api
        .client
        .log(kind(spec), &spec.name, source, false)
        .await?;
    let mut stderr = tokio::io::stderr();
    while let Some(chunk) = output.try_next().await? {
        stderr.write_all(&chunk).await?;
    }
    Ok(())
}

pub(crate) fn resolve_program(program: &Path, cwd: &Path) -> Result<PathBuf> {
    let explicit = program.components().count() != 1 || program.is_absolute();
    let dirs = if explicit {
        vec![cwd.to_owned()]
    } else {
        env::split_paths(&env::var_os("PATH").unwrap_or_default())
            .map(|dir| cwd.join(dir))
            .collect()
    };
    for dir in dirs {
        let candidate = dir.join(program);
        if executable_file(&candidate) {
            // Keep the invocation path. Symlinks can select the program's behavior
            // (e.g. a virtualenv Python or one command of a multicall binary).
            return Ok(candidate);
        }
        #[cfg(windows)]
        if candidate.extension().is_none() {
            for ext in env::var("PATHEXT")
                .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into())
                .split(';')
            {
                let candidate = candidate.with_extension(ext.trim_start_matches('.'));
                if executable_file(&candidate) {
                    return Ok(candidate);
                }
            }
        }
    }
    bail!(
        "executable '{}' not found or not executable (working directory {})",
        program.display(),
        cwd.display()
    )
}

fn executable_file(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Host;

    #[test]
    fn readiness_requires_running_published_endpoints_and_configured_checks() {
        let app = Host::new();
        app.add_process("db", "database").endpoint("sql", 5432);
        let mut spec = app.model().resources.remove(0);
        let mut status = Observation::default().status(&spec).unwrap();
        status.state = "Running".into();
        assert!(!ready(&spec, &status));
        status
            .endpoints
            .insert("sql".into(), "127.0.0.1:5432".into());
        assert!(ready(&spec, &status));
        spec.health_checks.push(crate::HealthCheck::Tcp {
            endpoint: "sql".into(),
        });
        for health in [
            None,
            Some(HealthStatus::Checking),
            Some(HealthStatus::Unhealthy),
            Some(HealthStatus::Degraded),
        ] {
            status.health = health;
            assert!(!ready(&spec, &status));
        }
        status.health = Some(HealthStatus::Healthy);
        assert!(ready(&spec, &status));
        status.state = "Stopped".into();
        assert!(!ready(&spec, &status));
    }

    #[tokio::test]
    async fn completion_requires_success_of_every_task_and_is_reusable() {
        let app = Host::new();
        app.add_process("api", "run")
            .wait_completion("a")
            .wait_completion("b");
        app.add_container("a", "migrate").run_to_completion();
        app.add_process("b", "build").run_to_completion();
        let app = app.build().unwrap();
        let observed = Observation::default();
        let api = &app.model().resources[0];
        let wait = |command| wait_for_dependencies(api, app.model(), &observed, command);
        observed.mark_completed("b");
        assert!(futures_util::poll!(Box::pin(wait(false))).is_pending());
        let diagnostic =
            startup_timeout(api, app.model(), &observed, Duration::from_secs(3)).to_string();
        assert!(diagnostic.contains("task 'a'") && !diagnostic.contains("task 'b'"));
        observed.mark_completed("a");
        wait(false).await.unwrap();
        wait(true).await.unwrap();
    }

    #[tokio::test]
    async fn relative_artifact_uses_working_directory_and_keeps_process_configuration() {
        let executable = std::env::current_exe().unwrap();
        let file = PathBuf::from(executable.file_name().unwrap());
        let app = Host::new();
        app.add_process_with("web", "input.manifest", async move { Ok(file) })
            .cwd(executable.parent().unwrap())
            .arg("--serve")
            .http_endpoint("PORT");
        let model = prepare(
            app.build().unwrap(),
            &std::env::current_dir().unwrap(),
            &Parameters::default(),
        )
        .await
        .unwrap();
        let spec = &model.resources[0];
        let ResourceKindSpec::Process { program, args, .. } = &spec.kind else {
            panic!("expected process")
        };
        assert_eq!(program, &executable);
        assert_eq!(args, &["--serve"]);
        assert_eq!(spec.endpoints[0].name, "http");
    }

    #[cfg(unix)]
    #[test]
    fn keeps_invocation_path_of_symlinked_executable() {
        let dir = tempfile::tempdir().unwrap();
        let alias = dir.path().join("custom-shell");
        std::os::unix::fs::symlink("/bin/sh", &alias).unwrap();
        let resolved = resolve_program(Path::new("./custom-shell"), dir.path()).unwrap();
        assert_eq!(resolved, alias);
    }
}

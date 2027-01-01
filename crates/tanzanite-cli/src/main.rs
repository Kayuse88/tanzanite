mod bundle;
mod dap;
mod history;
mod logs;
mod otel;
mod output;
mod project;
mod run;
mod scaffold;
mod secret;
mod session;
mod skill;
mod tools;

use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;

use anyhow::Result;
use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use serde_json::json;
use tanzanite::Runtime;

#[derive(Parser)]
#[command(
    name = "tanzanite",
    version,
    about = "Run a local Tanzanite Host and manage its resources"
)]
struct Cli {
    /// Cargo manifest of the Host package or workspace
    #[arg(long, global = true, value_name = "PATH")]
    manifest_path: Option<PathBuf>,
    /// Emit JSON on stdout. Foreground run and logs --follow use newline-delimited JSON.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Create a project with a runnable Host
    New {
        path: PathBuf,
        #[command(flatten)]
        options: scaffold::Options,
    },
    /// Add a Host to an existing directory or Cargo package
    Init {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[command(flatten)]
        options: scaffold::Options,
    },
    /// Enable a feature on the Host's tanzanite dependency
    Add {
        /// Feature to enable. Use testing to enable test helpers in [dev-dependencies] only.
        integration: String,
        /// Use a local Tanzanite checkout when adding a new dependency
        #[arg(long)]
        sdk_path: Option<PathBuf>,
    },
    /// Check toolchains, the selected runtime and local container engines
    Doctor(RuntimeOptions),
    /// Inspect or install the bundled Tanzanite agent skill
    #[command(visible_alias = "skills")]
    Skill(skill::Options),
    /// Manage local development secrets for one Host
    ///
    /// Values are stored in a per-user plaintext file outside the project by
    /// default. Changes take effect on the next Host launch.
    #[command(visible_alias = "secrets")]
    Secret(secret::Options),
    /// Materialize the packaged CLI's DCP on request from a Microsoft runtime Host
    #[command(hide = true)]
    ResolveBundledDcp,
    /// Export a Compose project without starting resources
    Publish(tools::PublishOptions),
    /// Export and start the Compose project
    Deploy {
        #[command(flatten)]
        options: tools::PublishOptions,
        /// Validate Compose configuration without creating workloads
        #[arg(long)]
        dry_run: bool,
    },
    /// Remove a deployed Compose project while keeping data volumes
    Down {
        /// Directory containing the generated Compose project
        #[arg(short, long, default_value = "artifacts/compose")]
        output: PathBuf,
    },
    /// Invoke a named Host command
    Command {
        #[command(flatten)]
        target: ResourceTarget,
        command: String,
    },
    /// Send one line to an interactive process
    Send {
        #[command(flatten)]
        target: ResourceTarget,
        line: String,
    },
    /// Build the Host package and start a local session
    Run(RunOptions),
    /// Debug a Host or a running native resource over DAP on stdin/stdout
    Dap(dap::Options),
    /// Show resource state, process IDs and allocated endpoints
    Ps {
        /// Select an active session or a recorded snapshot from 'tanzanite history'
        #[arg(long)]
        run: Option<String>,
    },
    /// List active Hosts for this workspace
    Sessions {
        /// Include Hosts in other workspaces
        #[arg(long, conflicts_with = "manifest_path")]
        all: bool,
    },
    /// List this Host's recorded runs, newest first, or manage retention
    ///
    /// Use --run <ID> with ps, logs or otel to inspect a past run. Select the
    /// same Host manifest used at launch. JSON timestamps are Unix milliseconds.
    History {
        #[command(subcommand)]
        action: Option<history::Action>,
    },
    /// Wait for a local service to reach a state
    Wait {
        #[command(flatten)]
        target: ResourceTarget,
        /// Ready requires Running and, when configured, Healthy
        #[arg(long, value_enum, default_value = "ready")]
        until: session::Condition,
        /// Maximum seconds to wait
        #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..))]
        timeout: u64,
    },
    /// Gracefully shut down the specified Host and its resources
    Shutdown {
        /// Exact run ID from sessions or run --detach
        #[arg(long)]
        run: String,
    },
    /// Read a resource's console output from a live or recorded run
    Logs {
        #[command(flatten)]
        target: ResourceTarget,
        /// Continue streaming new output (live sessions only)
        #[arg(short, long)]
        follow: bool,
        /// Return only the last N lines of a log snapshot
        #[arg(long, conflicts_with = "follow")]
        tail: Option<usize>,
        /// Console output stream
        #[arg(long, value_enum, default_value = "stdout")]
        source: Source,
    },
    /// Query structured logs, traces, spans and metrics from a live or recorded run
    Otel(otel::Options),
    /// Start a stopped service in a running Host
    ///
    /// Containers may be recreated. Use volumes or bind mounts to keep data.
    Start(ResourceTarget),
    /// Stop one service and leave the Host running
    Stop(ResourceTarget),
    /// Restart one service in a running Host
    ///
    /// Containers may be recreated. Use volumes or bind mounts to keep data.
    Restart(ResourceTarget),
}

#[derive(Args)]
struct ResourceTarget {
    /// Resource name as declared in the Host
    resource: String,
    /// Select a specific run ID
    #[arg(long)]
    run: Option<String>,
}

#[derive(Args)]
struct RuntimeOptions {
    /// Select the built-in Rust runtime or Microsoft DCP. Overrides TANZANITE_RUNTIME.
    #[arg(long, value_name = "rust|microsoft")]
    runtime: Option<Runtime>,
}

impl RuntimeOptions {
    fn selected(&self) -> Result<Option<Runtime>> {
        match self.runtime {
            Some(runtime) => Ok(Some(runtime)),
            None => Runtime::from_env(),
        }
    }
}

#[derive(Args)]
struct RunOptions {
    #[command(flatten)]
    runtime: RuntimeOptions,
    /// Host binary target (defaults to the package's default-run)
    #[arg(long)]
    bin: Option<String>,
    /// Force the local dashboard to open in the default browser
    #[arg(long, conflicts_with_all = ["no_dashboard", "no_open"])]
    open: bool,
    /// Skip opening the browser without changing dashboard availability
    #[arg(long)]
    no_open: bool,
    /// Run without the local dashboard. OpenTelemetry collection stays enabled.
    #[arg(long)]
    no_dashboard: bool,
    /// Return after the Host is ready and keep it running without this CLI
    #[arg(long, short = 'd')]
    detach: bool,
    /// Maximum seconds to wait for a detached Host to start, after building it
    #[arg(long, requires = "detach", value_parser = clap::value_parser!(u64).range(1..))]
    timeout: Option<u64>,
}

#[derive(Clone, Copy, ValueEnum)]
enum Source {
    Stdout,
    Stderr,
}

#[tokio::main]
async fn main() {
    let mut matches = Cli::command().try_get_matches().unwrap_or_else(|error| {
        if error.use_stderr()
            && std::env::args_os()
                .take_while(|a| a != "--")
                .any(|a| a == "--json")
        {
            // Clap diagnostics can quote arbitrary input, including a line passed to send.
            output::report(
                "cli",
                &output::error("invalid_arguments", error.kind().to_string()),
            );
            std::process::exit(error.exit_code());
        }
        if error.use_stderr()
            && error.kind() != clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
            && secret::invoked()
        {
            // A mistakenly supplied positional value must not be echoed by clap.
            eprintln!("Invalid secret arguments. Use 'tanzanite secret --help'. Supply values via a hidden prompt, --stdin or --from-env NAME.");
            std::process::exit(error.exit_code());
        }
        error.exit()
    });
    let name = match matches.subcommand() {
        Some((command @ ("skill" | "otel" | "secret" | "history"), sub)) => {
            sub.subcommand_name().map_or_else(
                || command.to_owned(),
                |action| format!("{command} {action}"),
            )
        }
        Some((command, _)) => command.to_owned(),
        None => "cli".to_owned(),
    };
    let cli = Cli::from_arg_matches_mut(&mut matches).unwrap_or_else(|err| err.exit());
    let json = cli.json;
    match execute(cli).await {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            if json {
                output::report(&name, &error);
            } else {
                eprintln!("tanzanite: {error:#}");
            }
            std::process::exit(1);
        }
    }
}

async fn execute(cli: Cli) -> Result<i32> {
    let manifest = cli.manifest_path.as_deref();
    let json = cli.json;
    match cli.command {
        Action::Run(options) => run::run(manifest, options, json).await,
        Action::Dap(_) if json => Err(output::error(
            "invalid_arguments",
            "DAP owns stdout. Omit --json.",
        )),
        Action::Dap(options) => dap::run(manifest, options).await,
        Action::Skill(options) => skill::execute(options, json),
        Action::Secret(options) => secret::execute(manifest, options, json).await,
        Action::Otel(options) => otel::execute(manifest, options, json).await,
        Action::History { action } => history::execute(manifest, action, json).await,
        Action::Sessions { all } => {
            let workspace = if all {
                None
            } else {
                Some(project::workspace_root(&project::locate_manifest(manifest)?).await?)
            };
            session::list(workspace.as_deref(), json).await?;
            Ok(0)
        }
        Action::Shutdown { run } => {
            let host = current_session(manifest, Some(&run)).await?;
            host.shutdown().await?;
            if json {
                output::emit(json!({"ok":true,"command":"shutdown","run_id":run}))?;
            } else {
                println!("Stopped Host {run}");
            }
            Ok(0)
        }
        Action::Wait {
            target,
            until,
            timeout,
        } => {
            let host = current_session(manifest, target.run.as_deref()).await?;
            host.wait(&target.resource, until, timeout, json).await?;
            Ok(0)
        }
        Action::Ps { run } => {
            history::Reader::select(manifest, run.as_deref())
                .await?
                .ps(json)?;
            Ok(0)
        }
        Action::New { path, options } => {
            scaffold::create(&path, true, options, json)?;
            Ok(0)
        }
        Action::Init { path, options } => {
            scaffold::create(&path, false, options, json)?;
            Ok(0)
        }
        Action::Add {
            integration,
            sdk_path,
        } => {
            scaffold::add(manifest, &integration, sdk_path.as_deref(), json).await?;
            Ok(0)
        }
        Action::Doctor(options) => {
            tools::doctor(options.selected()?.unwrap_or_default(), json).await
        }
        Action::ResolveBundledDcp => {
            serde_json::to_writer(io::stdout(), &bundle::install_embedded()?)?;
            Ok(0)
        }
        Action::Publish(options) => tools::publish(manifest, options, "publish", json).await,
        Action::Deploy { options, dry_run } => {
            tools::publish(
                manifest,
                options,
                if dry_run { "validate" } else { "deploy" },
                json,
            )
            .await
        }
        Action::Down { output } => tools::down(&output, json).await,
        Action::Command { target, command } => {
            let host = current_session(manifest, target.run.as_deref()).await?;
            host.post(&["resources", &target.resource, "commands", &command], None)
                .await?;
            if json {
                output::emit(
                    json!({"ok":true, "command":"command", "run_id":host.descriptor.run_id,
                    "resource":target.resource, "name":command}),
                )?;
            }
            Ok(0)
        }
        Action::Send { target, line } => {
            let host = current_session(manifest, target.run.as_deref()).await?;
            host.post(&["resources", &target.resource, "input"], Some(line))
                .await?;
            if json {
                output::emit(
                    json!({"ok":true, "command":"send", "run_id":host.descriptor.run_id,
                    "resource":target.resource}),
                )?;
            }
            Ok(0)
        }
        Action::Logs {
            target,
            follow,
            tail,
            source,
        } => {
            let reader = history::Reader::select(manifest, target.run.as_deref()).await?;
            let source = match source {
                Source::Stdout => "stdout",
                Source::Stderr => "stderr",
            };
            logs::print(&reader, &target.resource, source, follow, tail, json).await?;
            Ok(0)
        }
        Action::Start(target) => control(manifest, target, "start", json).await,
        Action::Stop(target) => control(manifest, target, "stop", json).await,
        Action::Restart(target) => control(manifest, target, "restart", json).await,
    }
}

async fn control(
    manifest: Option<&Path>,
    target: ResourceTarget,
    action: &str,
    json: bool,
) -> Result<i32> {
    let session = current_session(manifest, target.run.as_deref()).await?;
    session.control(&target.resource, action).await?;
    if json {
        output::emit(
            json!({"ok":true, "command":action, "run_id":session.descriptor.run_id,
            "resource":target.resource}),
        )?;
    } else {
        println!("{}", target.resource);
    }
    Ok(0)
}

async fn current_session(
    manifest: Option<&Path>,
    run: Option<&str>,
) -> Result<session::ActiveSession> {
    let workspace = if run.is_some() && manifest.is_none() {
        None
    } else {
        let path = project::locate_manifest(manifest)?;
        Some(project::workspace_root(&path).await?)
    };
    session::select(workspace.as_deref(), run).await
}

fn exit_code(status: ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status.signal().map_or(1, |signal| 128 + signal)
    }
    #[cfg(not(unix))]
    {
        1
    }
}

#[cfg(unix)]
async fn termination() -> io::Result<i32> {
    use tokio::signal::unix::{signal, SignalKind};
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    tokio::select! {
        _ = interrupt.recv() => Ok(130),
        _ = terminate.recv() => Ok(143),
    }
}

#[cfg(windows)]
async fn termination() -> io::Result<i32> {
    let mut interrupt = tokio::signal::windows::ctrl_c()?;
    let mut ctrl_break = tokio::signal::windows::ctrl_break()?;
    tokio::select! {
        _ = interrupt.recv() => Ok(130),
        _ = ctrl_break.recv() => Ok(130),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_commands_require_one_resource_and_accept_session_selectors() {
        for action in ["start", "stop", "restart"] {
            assert!(Cli::try_parse_from(["tanzanite", action]).is_err());
            assert!(Cli::try_parse_from(["tanzanite", action, "api", "cache"]).is_err());
            let cli = Cli::try_parse_from([
                "tanzanite",
                action,
                "api",
                "--run",
                "my-run",
                "--manifest-path",
                "host/Cargo.toml",
            ])
            .unwrap();
            assert_eq!(
                cli.manifest_path.as_deref(),
                Some(Path::new("host/Cargo.toml"))
            );
            let target = match cli.command {
                Action::Start(target) | Action::Stop(target) | Action::Restart(target) => target,
                _ => panic!("expected a service command"),
            };
            assert_eq!(target.resource, "api");
            assert_eq!(target.run.as_deref(), Some("my-run"));
        }
    }
}

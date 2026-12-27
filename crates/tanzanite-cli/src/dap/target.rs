use std::{path::Path, time::Duration};

use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Map, Value};
use tokio::time::timeout;
use uuid::Uuid;

use super::{Options, HOST, RESOURCE};
use crate::{bundle, current_session, project, session};
use tanzanite::Runtime;

#[derive(Default)]
pub(super) enum Target {
    #[default]
    Unselected,
    Passthrough,
    Attached,
    Launched(String),
}

impl Target {
    pub async fn prepare(
        &mut self,
        request: &mut Value,
        manifest: Option<&Path>,
        options: &Options,
    ) -> Result<()> {
        ensure!(
            matches!(self, Self::Unselected),
            "start a new DAP session to change the target"
        );
        let launch = request["command"] == "launch";
        let args = &mut request["arguments"];
        let program = args["program"].as_str().unwrap_or_default();
        // Zed applies a CodeLLDB override to the entire worktree. Leave ordinary
        // LLDB requests alone, including programs with their own cwd and env.
        if !program.starts_with("tanzanite:") {
            *self = Self::Passthrough;
            return Ok(());
        }
        let resource = match program {
            HOST => None,
            name => Some(
                name.strip_prefix(RESOURCE)
                    .filter(|s| !s.is_empty())
                    .context("expected tanzanite:host or tanzanite:resource:NAME")?,
            ),
        };
        for field in [
            "pid",
            "processId",
            "attachCommands",
            "launchCommands",
            "coreFile",
            "targetId",
            "gdb-remote-port",
        ] {
            ensure!(
                args[field].is_null(),
                "cannot combine {field} with a Tanzanite target"
            );
        }
        if launch {
            ensure!(
                resource.is_none(),
                "use attach for a running resource, or launch tanzanite:host"
            );
            ensure!(
                options.run.is_none(),
                "--run selects an existing session for attach only"
            );
            let id = Uuid::new_v4().to_string();
            launch_host(args, manifest, options, &id).await?;
            *self = Self::Launched(id);
        } else {
            let session = current_session(manifest, options.run.as_deref()).await?;
            let pid = session.debug_pid(resource)?;
            ensure!(pid > 0, "missing target PID");
            args.as_object_mut().unwrap().remove("program");
            args["pid"] = json!(pid);
            *self = Self::Attached;
        }
        Ok(())
    }

    pub fn disconnect(&mut self, request: &mut Value) {
        match self {
            Self::Attached => {}
            Self::Launched(id) => {
                if request["arguments"]["terminateDebuggee"] == false {
                    *self = Self::Passthrough;
                    return;
                }
                // Before the Host registers it has no live workloads. LLDB can
                // terminate it directly, even at a breakpoint in main().
                if !registered(id) {
                    return;
                }
            }
            _ => return,
        }
        let args = &mut request["arguments"];
        if !args.is_object() {
            *args = json!({});
        }
        args["terminateDebuggee"] = json!(false);
        args["suspendDebuggee"] = json!(false);
    }

    pub async fn stop_owned_host(&mut self) {
        let Self::Launched(id) = self else { return };
        if !registered(id) {
            return;
        }
        let stop = async {
            let host = session::select(None, Some(id)).await?;
            host.post(&["stop"], None).await
        };
        if !matches!(timeout(Duration::from_secs(5), stop).await, Ok(Ok(()))) && registered(id) {
            eprintln!("tanzanite: could not confirm shutdown of debug session {id}");
        }
        *self = Self::Unselected;
    }
}

fn registered(id: &str) -> bool {
    tanzanite::sessions_dir().is_ok_and(|dir| dir.join(format!("{id}.json")).is_file())
}

fn environment(value: Value) -> Result<Map<String, Value>> {
    let mut env = Map::new();
    match value {
        Value::Null => {}
        Value::Object(values) => env = values,
        Value::Array(values) => {
            for value in values {
                let pair = value
                    .as_str()
                    .context("expected env entries as NAME=value")?;
                if let Some((key, val)) = pair.split_once('=') {
                    env.insert(key.into(), json!(val));
                } else if let Ok(val) = std::env::var(pair) {
                    env.insert(pair.into(), json!(val));
                }
            }
        }
        _ => bail!("expected env to be an object or array"),
    }
    Ok(env)
}

async fn launch_host(
    args: &mut Value,
    manifest: Option<&Path>,
    options: &Options,
    id: &str,
) -> Result<()> {
    let mut env = environment(args["env"].take())?;
    let runtime = match (options.runtime, env.get("TANZANITE_RUNTIME")) {
        (Some(runtime), _) => Some(runtime),
        (_, Some(value)) => Some(
            value
                .as_str()
                .context("invalid TANZANITE_RUNTIME")?
                .parse()?,
        ),
        _ => Runtime::from_env()?,
    };
    let host = project::build(manifest, options.bin.as_deref()).await?;
    args["program"] = json!(host.executable);
    args["cwd"] = json!(host.directory);
    for key in [
        "TANZANITE_CLI_PARENT",
        "TANZANITE_PUBLISH_DIR",
        "TANZANITE_PUBLISH_MODE",
    ] {
        env.remove(key);
    }
    if let Some(runtime) = runtime {
        env.insert("TANZANITE_RUNTIME".into(), json!(runtime.to_string()));
    }
    if runtime == Some(Runtime::Microsoft) && !env.contains_key("TANZANITE_DCP_PATH") {
        if let Some(path) = bundle::dcp_path()? {
            env.insert("TANZANITE_DCP_PATH".into(), json!(path));
        }
    }
    env.insert("TANZANITE_RUN_ID".into(), json!(id));
    env.insert(
        "TANZANITE_RUNTIME_DIR".into(),
        json!(tanzanite::runtime_dir()?),
    );
    env.insert("TANZANITE_HOST_DIR".into(), json!(host.directory));
    env.insert("TANZANITE_APPHOST_DIR".into(), json!(host.directory));
    env.insert("TANZANITE_WORKSPACE".into(), json!(host.workspace));
    env.entry("TANZANITE_DASHBOARD_OPEN").or_insert(json!("0"));
    args["env"] = Value::Object(env);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ordinary_editor_profiles_are_forwarded_unchanged() {
        for mut request in [
            json!({"command":"launch","arguments":{"program":"target/debug/app","cwd":"/app"}}),
            json!({"command":"attach","arguments":{"pid":42}}),
        ] {
            let original = request.clone();
            let mut target = Target::default();
            target
                .prepare(&mut request, None, &Options::default())
                .await
                .unwrap();
            assert_eq!(request, original);
            let mut disconnect = json!({"command":"disconnect"});
            target.disconnect(&mut disconnect);
            assert_eq!(disconnect, json!({"command":"disconnect"}));
        }
    }

    #[tokio::test]
    async fn rejects_mixed_targets_before_build_or_session_lookup() {
        for mut request in [
            json!({"command":"attach","arguments":{"pid":42,"program":HOST}}),
            json!({"command":"attach","arguments":{"program":RESOURCE}}),
            json!({"command":"attach","arguments":{"program":HOST,"attachCommands":["run"]}}),
            json!({"command":"launch","arguments":{"program":"tanzanite:resource:web"}}),
        ] {
            let mut target = Target::default();
            assert!(target
                .prepare(&mut request, None, &Options::default())
                .await
                .is_err());
            assert!(matches!(target, Target::Unselected));
        }
    }

    #[test]
    fn detach_resumes_services_even_if_the_editor_asks_to_terminate() {
        let mut message = json!({"command":"disconnect","arguments":{"terminateDebuggee":true,"suspendDebuggee":true}});
        Target::Attached.disconnect(&mut message);
        assert_eq!(
            message["arguments"],
            json!({"terminateDebuggee":false,"suspendDebuggee":false})
        );
    }

    #[test]
    fn accepts_both_lldb_environment_forms() {
        let obj = json!({"PATH":"/custom/bin","MY_VALUE":"a=b"});
        assert_eq!(
            environment(json!(["PATH=/custom/bin", "MY_VALUE=a=b"])).unwrap(),
            environment(obj).unwrap()
        );
        assert!(environment(json!([42])).is_err());
    }
}

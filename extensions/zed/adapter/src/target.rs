//! Translate the Tanzanite profile into a minimal LLDB launch or attach request.
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use anyhow::{ensure, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::{backends, project::Project, session};

pub const RESERVED: [&str; 5] = [
    "TANZANITE_DEBUG_SESSION",
    "TANZANITE_DEBUG_LANGUAGES",
    "TANZANITE_CLI_PARENT",
    "TANZANITE_PUBLISH_DIR",
    "TANZANITE_PUBLISH_MODE",
];

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Profile {
    manifest_path: Option<String>,
    bin: Option<String>,
    runtime: Option<String>,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    stop_on_entry: bool,
    resource: Option<String>,
    run_id: Option<String>,
}

impl Profile {
    fn parse(args: &Value, launch: bool) -> Result<Self> {
        for key in [
            "program",
            "pid",
            "processId",
            "attachCommands",
            "launchCommands",
        ] {
            ensure!(
                args[key].is_null(),
                "Tanzanite resolves the executable and PID. Remove {key}."
            );
        }
        let profile: Self = serde_json::from_value(args.clone())?;
        if launch {
            ensure!(
                profile.resource.is_none() && profile.run_id.is_none(),
                "Use attach for a resource or an existing runId"
            );
            ensure!(
                matches!(
                    profile.runtime.as_deref(),
                    None | Some("rust" | "microsoft")
                ),
                "Set runtime to rust or microsoft"
            );
        }
        Ok(profile)
    }
}

#[derive(Clone)]
pub enum Target {
    Attached,
    Delve {
        workspace: PathBuf,
        run: String,
        instance: String,
    },
    Launched {
        workspace: PathBuf,
        id: String,
    },
}

pub async fn workspace(root: &Path, args: &Value) -> Result<PathBuf> {
    let config = Profile::parse(args, true)?;
    Ok(Project::discover(root, config.manifest_path.as_deref())
        .await?
        .workspace)
}

pub async fn prepare(
    root: &Path,
    request: &mut Value,
    coordinator: Option<Uuid>,
) -> Result<Target> {
    let launch = request["command"] == "launch";
    let config = Profile::parse(&request["arguments"], launch)?;
    let project = Project::discover(root, config.manifest_path.as_deref()).await?;
    if !launch {
        let pid = session::attach(
            &project.workspace,
            config.run_id.as_deref(),
            config.resource.as_deref(),
        )
        .await?;
        request["arguments"] = json!({"pid": pid, "stopOnEntry": config.stop_on_entry});
        return Ok(Target::Attached);
    }

    let (program, cwd) = project.build(config.bin.as_deref()).await?;
    let id = coordinator.unwrap_or_else(Uuid::new_v4).to_string();
    let mut env = json!(config.env);
    let vars = env.as_object_mut().unwrap();
    for key in RESERVED {
        vars.remove(key);
    }
    vars.entry("TANZANITE_DASHBOARD_OPEN").or_insert(json!("0"));
    if coordinator.is_some() {
        env["TANZANITE_DEBUG_SESSION"] = json!(id);
        env["TANZANITE_DEBUG_LANGUAGES"] = if backends::js_debug().is_some() {
            json!("rust,javascript,python,go")
        } else {
            json!("rust,python,go")
        };
        if env["TANZANITE_DEBUGPY_PATH"].is_null()
            && std::env::var_os("TANZANITE_DEBUGPY_PATH").is_none()
        {
            if let Some(path) = backends::debugpy_path() {
                env["TANZANITE_DEBUGPY_PATH"] = json!(path);
            }
        }
    }
    env["TANZANITE_RUN_ID"] = json!(id);
    env["TANZANITE_RUNTIME_DIR"] = json!(session::runtime_dir()?);
    env["TANZANITE_WORKSPACE"] = json!(project.workspace);
    env["TANZANITE_HOST_DIR"] = json!(cwd);
    env["TANZANITE_APPHOST_DIR"] = json!(cwd);
    if let Some(runtime) = config.runtime {
        env["TANZANITE_RUNTIME"] = json!(runtime);
    }
    request["arguments"] = json!({
        "program": program, "cwd": cwd, "args": config.args, "env": env,
        "stopOnEntry": config.stop_on_entry,
    });
    Ok(Target::Launched {
        workspace: project.workspace,
        id,
    })
}

impl Target {
    // DCP can interrupt the traced program before terminating Delve. A
    // stopped debugger may then hold the old replica until DCP times out.
    // Zed gives each child its own adapter, so watch only this generation.
    pub async fn retired(&self) {
        let Self::Delve {
            workspace,
            run,
            instance,
        } = self
        else {
            return std::future::pending().await;
        };
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(750)).await;
            let host = match session::owned(workspace, run) {
                Ok(Some(host)) => host,
                Ok(None) => return,
                Err(_) => continue,
            };
            // The Host can be paused under LLDB. Only a successful snapshot
            // can confirm that the debugger was retired during a restart.
            if let Ok(snapshot) = host.targets().await {
                if !snapshot.resources().any(|(_, id)| id == instance) {
                    return;
                }
            }
        }
    }

    // Resume and detach from a registered Host so it can process /stop. A
    // launch paused before registration can be terminated directly by LLDB.
    pub fn disconnect(&self, request: &mut Value) -> Result<Option<session::Session>> {
        let detach = !matches!(self, Self::Launched { .. })
            || request["arguments"]["terminateDebuggee"] == false;
        let owned = match self {
            Self::Launched { workspace, id } if !detach => session::owned(workspace, id)?,
            _ => None,
        };
        request["arguments"] = json!({
            "terminateDebuggee": !detach && owned.is_none(), "suspendDebuggee": false,
        });
        Ok(owned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attach_never_terminates_an_existing_process() {
        let mut packet = json!({"arguments":{"terminateDebuggee":true, "suspendDebuggee":true}});
        assert!(Target::Attached.disconnect(&mut packet).unwrap().is_none());
        assert_eq!(
            packet["arguments"],
            json!({"terminateDebuggee":false,"suspendDebuggee":false})
        );
    }

    #[test]
    fn profiles_select_a_target_by_name_only() {
        assert!(Profile::parse(&json!({"resource":"api"}), false).is_ok());
        assert!(Profile::parse(&json!({"resource":"api"}), true).is_err());
        assert!(Profile::parse(&json!({"pid":42}), false).is_err());
        assert!(Profile::parse(&json!({"program":"/tmp/other"}), true).is_err());
        assert!(Profile::parse(&json!({"runtime":"unknown"}), true).is_err());
    }
}

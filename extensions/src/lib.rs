use std::{env, fs};
use zed_extension_api::{
    self as zed,
    serde_json::{self, Value},
    StartDebuggingRequestArgumentsRequest as Request,
};

struct Tanzanite;

fn request_kind(config: &Value) -> zed::Result<Request> {
    match config["request"].as_str() {
        Some("launch") => Ok(Request::Launch),
        Some("attach") => Ok(Request::Attach),
        _ => Err("Tanzanite requires a 'launch' or 'attach' request".into()),
    }
}

// Zed gives each WASM extension its own writable directory. Keep the bundled
// adapter there, separate from project files and independent of the CLI.
fn adapter_path() -> zed::Result<String> {
    const SOURCE: &str = include_str!("../adapter.cjs");
    let path = env::current_dir()
        .map_err(|err| err.to_string())?
        .join("adapter.cjs");
    if fs::read_to_string(&path).as_deref().ok() != Some(SOURCE) {
        fs::write(&path, SOURCE)
            .map_err(|err| format!("Install Tanzanite debug adapter: {err}"))?;
    }
    Ok(path.to_string_lossy().into_owned())
}

fn debug_adapter(
    configuration: String,
    node: String,
    script: String,
    root: String,
    mut envs: zed::EnvVars,
) -> zed::Result<zed::DebugAdapterBinary> {
    let config: Value = serde_json::from_str(&configuration).map_err(|err| err.to_string())?;
    let request = request_kind(&config)?;
    // LLDB is started at DAP initialize, before the launch/attach arguments.
    if let Some(path) = config.get("lldbPath") {
        let path = path
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("Invalid lldbPath")?;
        envs.retain(|(key, _)| key != "TANZANITE_LLDB_DAP");
        envs.push(("TANZANITE_LLDB_DAP".into(), path.into()));
    }
    Ok(zed::DebugAdapterBinary {
        command: Some(node),
        arguments: vec![script, root.clone()],
        envs,
        cwd: Some(root),
        connection: None,
        request_args: zed::StartDebuggingRequestArguments {
            request,
            configuration,
        },
    })
}

impl zed::Extension for Tanzanite {
    fn new() -> Self {
        Self
    }

    fn dap_request_kind(&mut self, _: String, config: Value) -> zed::Result<Request> {
        request_kind(&config)
    }

    fn get_dap_binary(
        &mut self,
        _: String,
        task: zed::DebugTaskDefinition,
        node_override: Option<String>,
        worktree: &zed::Worktree,
    ) -> zed::Result<zed::DebugAdapterBinary> {
        let node = match node_override {
            Some(path) => path,
            None => zed::node_binary_path().or_else(|err| worktree.which("node").ok_or(err))?,
        };
        debug_adapter(
            task.config,
            node,
            adapter_path()?,
            worktree.root_path(),
            worktree.shell_env(),
        )
    }
}

zed::register_extension!(Tanzanite);

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn debug_json_selects_the_dap_request_without_a_pid() {
        let launch = json!({"request": "launch", "manifestPath": "host/Cargo.toml"});
        let attach = json!({"request": "attach", "resource": "web-1"});
        assert!(matches!(request_kind(&launch), Ok(Request::Launch)));
        assert!(matches!(request_kind(&attach), Ok(Request::Attach)));
        assert!(request_kind(&json!({})).is_err());
        assert!(request_kind(&json!({"request": "run"})).is_err());
    }

    #[test]
    fn forwards_config_over_stdio_and_selects_lldb_before_initialize() {
        let config = json!({
            "request": "attach", "resource": "web-1", "runId": "a-run",
            "manifestPath": "host/Cargo.toml", "lldbPath": "/custom/lldb-dap"
        })
        .to_string();
        let binary = debug_adapter(
            config.clone(),
            "/bin/node".into(),
            "/extensions/tanzanite/adapter.cjs".into(),
            "/my project".into(),
            vec![("TANZANITE_LLDB_DAP".into(), "other".into())],
        )
        .unwrap();
        assert_eq!(binary.command.as_deref(), Some("/bin/node"));
        assert_eq!(
            binary.arguments,
            ["/extensions/tanzanite/adapter.cjs", "/my project"]
        );
        assert_eq!(binary.cwd.as_deref(), Some("/my project"));
        assert!(binary.connection.is_none());
        assert_eq!(
            binary.envs,
            [("TANZANITE_LLDB_DAP".into(), "/custom/lldb-dap".into())]
        );
        assert!(matches!(binary.request_args.request, Request::Attach));
        assert_eq!(binary.request_args.configuration, config);
    }
}

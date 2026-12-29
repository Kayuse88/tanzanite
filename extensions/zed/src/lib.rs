use std::{env, fs, io, path::Path};
use zed_extension_api::{
    self as zed,
    serde_json::{self, Value},
    StartDebuggingRequestArgumentsRequest as Request,
};

#[derive(Default)]
struct Tanzanite {
    adapter: Option<String>,
}

fn request_kind(config: &Value) -> zed::Result<Request> {
    match config["request"].as_str() {
        Some("launch") => Ok(Request::Launch),
        Some("attach") => Ok(Request::Attach),
        _ => Err("Tanzanite requires a 'launch' or 'attach' request".into()),
    }
}

// Zed loads this extension as WASM. Compile the bundled native stdio adapter
// for the user's platform in Zed's private extension directory, never in the
// project being debugged. The native process owns Cargo, LLDB and Host access.
fn install_sources(directory: &Path) -> io::Result<()> {
    fs::create_dir_all(directory.join("src"))?;
    for (name, contents) in [
        ("Cargo.toml", include_str!("../adapter/Cargo.toml")),
        ("Cargo.lock", include_str!("../adapter/Cargo.lock")),
        ("src/main.rs", include_str!("../adapter/src/main.rs")),
        (
            "src/backends.rs",
            include_str!("../adapter/src/backends.rs"),
        ),
        (
            "src/coordinator.rs",
            include_str!("../adapter/src/coordinator.rs"),
        ),
        ("src/project.rs", include_str!("../adapter/src/project.rs")),
        (
            "src/protocol.rs",
            include_str!("../adapter/src/protocol.rs"),
        ),
        ("src/session.rs", include_str!("../adapter/src/session.rs")),
        ("src/target.rs", include_str!("../adapter/src/target.rs")),
    ] {
        let path = directory.join(name);
        if fs::read_to_string(&path).as_deref().ok() != Some(contents) {
            fs::write(path, contents)?;
        }
    }
    Ok(())
}

fn build_args(directory: &Path) -> Vec<String> {
    vec![
        "build".into(),
        "--locked".into(),
        "--profile=bundled".into(),
        "--quiet".into(),
        "--message-format=json-render-diagnostics".into(),
        "--manifest-path".into(),
        directory.join("Cargo.toml").to_string_lossy().into_owned(),
        "--target-dir".into(),
        directory.join("target").to_string_lossy().into_owned(),
    ]
}

fn executable(output: &[u8]) -> zed::Result<String> {
    output
        .split(|&b| b == b'\n')
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .find(|m| {
            m["reason"] == "compiler-artifact" && m["target"]["name"] == "tanzanite-zed-adapter"
        })
        .and_then(|msg| msg["executable"].as_str().map(str::to_owned))
        .ok_or_else(|| "Cargo did not report the Tanzanite adapter executable".into())
}

fn build_adapter(worktree: &zed::Worktree) -> zed::Result<String> {
    let cargo = worktree
        .which("cargo")
        .ok_or("Install Rust and Cargo to build the Tanzanite adapter")?;
    let dir = env::current_dir()
        .map_err(|e| e.to_string())?
        .join("adapter");
    install_sources(&dir).map_err(|e| format!("Install Tanzanite adapter sources: {e}"))?;
    let output = zed::process::Command::new(cargo)
        .args(build_args(&dir))
        .envs(
            worktree
                .shell_env()
                .into_iter()
                .filter(|(name, _)| matches!(name.as_str(), "PATH" | "CARGO_HOME" | "RUSTUP_HOME")),
        )
        .output()?;
    if output.status != Some(0) {
        return Err(format!(
            "Cannot build the Tanzanite adapter: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    executable(&output.stdout)
}

fn debug_adapter(
    configuration: String,
    command: String,
    root: String,
    mut envs: zed::EnvVars,
) -> zed::Result<zed::DebugAdapterBinary> {
    let config: Value = serde_json::from_str(&configuration).map_err(|err| err.to_string())?;
    let request = request_kind(&config)?;
    // Child sessions inherit the same executable and environment.
    for (setting, name) in [
        ("lldbPath", "TANZANITE_LLDB_DAP"),
        ("dlvPath", "TANZANITE_DLV_PATH"),
        ("jsDebugPath", "TANZANITE_JS_DEBUG_DAP"),
        ("debugpyPath", "TANZANITE_DEBUGPY_PATH"),
    ] {
        if let Some(path) = config.get(setting) {
            let path = path
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| format!("Invalid {setting}"))?;
            envs.retain(|(key, _)| key != name);
            envs.push((name.into(), path.into()));
        }
    }
    Ok(zed::DebugAdapterBinary {
        command: Some(command),
        arguments: vec![],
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
        Self::default()
    }

    fn dap_request_kind(&mut self, _: String, config: Value) -> zed::Result<Request> {
        request_kind(&config)
    }

    fn get_dap_binary(
        &mut self,
        _: String,
        task: zed::DebugTaskDefinition,
        user_installed_path: Option<String>,
        worktree: &zed::Worktree,
    ) -> zed::Result<zed::DebugAdapterBinary> {
        let cached = self
            .adapter
            .as_ref()
            .filter(|path| Path::new(path).is_file());
        let path = match user_installed_path.or_else(|| cached.cloned()) {
            Some(path) => path,
            None => {
                let path = build_adapter(worktree)?;
                self.adapter = Some(path.clone());
                path
            }
        };
        debug_adapter(
            task.config,
            path,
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
    fn starts_the_native_adapter_with_the_worktree_and_debugger_paths() {
        let config = json!({
            "request": "attach", "resource": "web-1", "runId": "a-run",
            "manifestPath": "host/Cargo.toml", "lldbPath": "/custom/lldb-dap",
            "jsDebugPath": "/custom/dapDebugServer.js", "debugpyPath": "/custom/libs",
            "dlvPath": "/custom/dlv"
        })
        .to_string();
        let binary = debug_adapter(
            config.clone(),
            "/path to/adapter".into(),
            "/my project".into(),
            vec![("TANZANITE_LLDB_DAP".into(), "other".into())],
        )
        .unwrap();
        assert_eq!(binary.command.as_deref(), Some("/path to/adapter"));
        assert!(binary.arguments.is_empty());
        assert_eq!(binary.cwd.as_deref(), Some("/my project"));
        assert!(binary.connection.is_none());
        assert_eq!(
            binary.envs,
            [
                ("TANZANITE_LLDB_DAP".into(), "/custom/lldb-dap".into()),
                ("TANZANITE_DLV_PATH".into(), "/custom/dlv".into()),
                (
                    "TANZANITE_JS_DEBUG_DAP".into(),
                    "/custom/dapDebugServer.js".into()
                ),
                ("TANZANITE_DEBUGPY_PATH".into(), "/custom/libs".into()),
            ]
        );
        assert!(matches!(binary.request_args.request, Request::Attach));
        assert_eq!(binary.request_args.configuration, config);
    }

    #[test]
    #[ignore = "builds the bundled adapter from scratch, as on first use in Zed"]
    fn bundled_sources_build_without_the_checkout() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("extension work directory");
        install_sources(&dir).unwrap();
        let build = std::process::Command::new("cargo")
            .current_dir(temp.path())
            .args(build_args(&dir))
            .output()
            .unwrap();
        assert!(
            build.status.success(),
            "{}",
            String::from_utf8_lossy(&build.stderr)
        );
        let path = executable(&build.stdout).unwrap();
        assert!(Path::new(&path).is_file());
    }
}

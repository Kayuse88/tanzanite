//! Automatic debugger discovery for a single editor-owned Host run.
//! DCP still owns the child process, its service ports, output and lifetime.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
};

use anyhow::{Context, Result};
use serde::Serialize;
use tempfile::TempDir;
use uuid::Uuid;

use super::parameters::Parameters;

#[derive(Default)]
pub(super) struct DebugSession {
    enabled: BTreeSet<String>,
    node_options: Option<String>,
    debugpy_path: Option<String>,
    launches: Mutex<BTreeMap<String, Arc<Launch>>>,
}

struct Launch {
    id: Uuid,
    adapter: &'static str,
    directory: Option<TempDir>,
    endpoint: OnceLock<u32>,
}

#[derive(Serialize)]
pub(super) struct DebugConnection {
    #[serde(skip)]
    pub(super) pid: u32,
    id: String,
    adapter: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    port: Option<u16>,
}

impl Launch {
    fn connection(&self, mut pid: u32) -> Option<DebugConnection> {
        let mut port = None;
        if let Some(dir) = &self.directory {
            let native = self.adapter == "lldb";
            // The runtime binds loopback port zero and reports the actual
            // port only once it is listening. Never probe a DAP socket:
            // debugpy may accept only a single client.
            if self.endpoint.get().is_none() {
                let path = dir.path().join(if native { "pid" } else { "port" });
                let meta = fs::symlink_metadata(&path).ok()?;
                if !meta.is_file() || !(1..=10).contains(&meta.len()) {
                    return None;
                }
                let value = fs::read_to_string(path).ok()?.parse::<u32>().ok()?;
                if value == 0 || (!native && value > u16::MAX.into()) {
                    return None;
                }
                #[cfg(target_os = "macos")]
                if native {
                    use rustix::process::{getpgid, Pid};
                    let child = Pid::from_raw(value.try_into().ok()?)?;
                    let supervisor = Pid::from_raw(pid.try_into().ok()?)?;
                    if child == supervisor
                        || getpgid(Some(child)).ok()? != getpgid(Some(supervisor)).ok()?
                    {
                        return None;
                    }
                }
                let _ = self.endpoint.set(value);
            }
            let value = *self.endpoint.get()?;
            if native {
                pid = value;
            } else {
                port = Some(value.try_into().ok()?);
            }
        }
        Some(DebugConnection {
            pid,
            id: self.id.to_string(),
            adapter: self.adapter,
            port,
        })
    }
}

impl DebugSession {
    pub(super) fn for_run(id: Uuid, background: bool, parameters: &Parameters) -> Self {
        Self::configure(id, background, |key| parameters.inherited(key))
    }

    pub(super) fn configure(
        id: Uuid,
        background: bool,
        read: impl Fn(&str) -> Option<String>,
    ) -> Self {
        if background || read("TANZANITE_DEBUG_SESSION").as_deref() != Some(&id.to_string()) {
            return Self::default();
        }
        Self {
            enabled: read("TANZANITE_DEBUG_LANGUAGES")
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .filter(|language| matches!(*language, "rust" | "javascript" | "python"))
                .map(str::to_owned)
                .collect(),
            node_options: read("NODE_OPTIONS"),
            debugpy_path: read("TANZANITE_DEBUGPY_PATH"),
            ..Self::default()
        }
    }

    pub(super) fn enabled(&self, language: &str) -> bool {
        self.enabled.contains(language)
    }

    pub(super) fn retire(&self, name: &str) {
        self.launches.lock().unwrap().remove(name);
    }

    pub(super) fn connection(&self, name: &str, pid: u32) -> Option<DebugConnection> {
        let launch = self.launches.lock().unwrap().get(name).cloned()?;
        launch.connection(pid)
    }

    /// Prepare only typed local integrations. Never infer the language of
    /// arbitrary shell commands from their executable name or file extension.
    pub(super) fn prepare(
        &self,
        language: &str,
        instance: &str,
        program: PathBuf,
        args: &mut Vec<String>,
        vars: &mut Vec<(String, String)>,
    ) -> Result<PathBuf> {
        if !self.enabled(language) {
            return Ok(program);
        }
        let (adapter, directory, program) = match language {
            #[cfg(not(target_os = "macos"))]
            "rust" => ("lldb", None, program),
            #[cfg(target_os = "macos")]
            "rust" => {
                // Darwin reparents a traced process to debugserver. Let DCP
                // wait on an untraced supervisor so a sibling's SIGCHLD
                // cannot make the DCP reaper lose this still-running service.
                let (dir, file) = bootstrap("supervise.sh", include_str!("debug/supervise.sh"))?;
                let marker = dir.path().join("pid");
                args.splice(
                    0..0,
                    [
                        file,
                        marker
                            .to_str()
                            .context("debugger path must be UTF-8")?
                            .into(),
                        program
                            .to_str()
                            .context("process path must be UTF-8")?
                            .into(),
                    ],
                );
                ("lldb", Some(dir), "/bin/sh".into())
            }
            "javascript" => {
                // Bun uses a different inspector protocol from Node.
                if program.file_stem().is_some_and(|name| name == "bun") {
                    return Ok(program);
                }
                let existing = vars.iter().position(|(key, _)| key == "NODE_OPTIONS");
                let options = existing
                    .map(|i| vars[i].1.clone())
                    .or_else(|| self.node_options.clone())
                    .unwrap_or_default();
                if options
                    .split_whitespace()
                    .any(|arg| arg.starts_with("--inspect"))
                {
                    eprintln!("Tanzanite: keeping explicit inspector settings for '{instance}'");
                    return Ok(program);
                }
                let preload = if args.first().is_some_and(|arg| arg == "--") {
                    "entry.cjs"
                } else {
                    "runner.cjs"
                };
                let (dir, file) = bootstrap(preload, include_str!("debug/node.cjs"))?;
                let value = format!("--require={} {options}", serde_json::to_string(&file)?);
                if let Some(i) = existing {
                    vars[i].1 = value;
                } else {
                    vars.push(("NODE_OPTIONS".into(), value));
                }
                ("node", Some(dir), program)
            }
            "python" => {
                // Both Python integrations lead with -u and then -- or -m.
                // Leave an explicitly configured debugpy invocation alone.
                if !matches!(args.get(1).map(String::as_str), Some("--" | "-m"))
                    || args.get(2).is_none_or(|entry| entry == "debugpy")
                {
                    return Ok(program);
                }
                let (dir, file) = bootstrap("python.py", include_str!("debug/python.py"))?;
                args.splice(1..1, [file, self.debugpy_path.clone().unwrap_or_default()]);
                ("debugpy", Some(dir), program)
            }
            _ => return Ok(program),
        };
        self.launches.lock().unwrap().insert(
            instance.to_owned(),
            Arc::new(Launch {
                id: Uuid::new_v4(),
                adapter,
                directory,
                endpoint: OnceLock::new(),
            }),
        );
        Ok(program)
    }
}

fn bootstrap(name: &str, source: &str) -> Result<(TempDir, String)> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("tanzanite-debug-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let directory = builder
        .tempdir()
        .context("create private debugger directory")?;
    let file = directory.path().join(name);
    fs::write(&file, source)?;
    // Node resolves symlinks before setting __filename. Keep the preload
    // path identical so it can remove itself from inherited NODE_OPTIONS.
    #[cfg(unix)]
    let file = file.canonicalize()?;
    Ok((
        directory,
        file.to_str()
            .context("debugger path must be UTF-8")?
            .to_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn editor() -> DebugSession {
        let id = Uuid::new_v4();
        DebugSession::configure(id, false, |key| match key {
            "TANZANITE_DEBUG_SESSION" => Some(id.to_string()),
            "TANZANITE_DEBUG_LANGUAGES" => Some("rust, javascript,python,native".into()),
            "NODE_OPTIONS" => Some("--trace-warnings".into()),
            "TANZANITE_DEBUGPY_PATH" => Some("bundled libs".into()),
            _ => None,
        })
    }

    #[test]
    fn only_the_requested_foreground_run_changes_commands() -> Result<()> {
        let id = Uuid::new_v4();
        let read = |key: &str| match key {
            "TANZANITE_DEBUG_SESSION" => Some(id.to_string()),
            "TANZANITE_DEBUG_LANGUAGES" => Some("javascript".into()),
            _ => None,
        };
        for session in [
            DebugSession::default(),
            DebugSession::configure(Uuid::new_v4(), false, read),
            DebugSession::configure(id, true, read),
        ] {
            let mut env = vec![];
            let mut args = vec!["--".into(), "web.js".into()];
            let program =
                session.prepare("javascript", "web", "node".into(), &mut args, &mut env)?;
            assert_eq!(program, PathBuf::from("node"));
            assert_eq!(args, ["--", "web.js"]);
            assert!(env.is_empty());
            assert!(session.connection("web", 123).is_none());
        }
        let session = DebugSession::configure(id, false, read);
        assert!(session.enabled("javascript"));
        assert!(!session.enabled("python"));
        assert!(!editor().enabled("native"));
        Ok(())
    }

    #[test]
    fn replicas_and_restarts_publish_only_ready_listeners() -> Result<()> {
        let session = editor();
        let start = |name| -> Result<PathBuf> {
            let mut args = vec!["-u".into(), "-m".into(), "jobs".into(), "a b".into()];
            let program =
                session.prepare("python", name, "venv/python".into(), &mut args, &mut vec![])?;
            assert_eq!(program, PathBuf::from("venv/python"));
            assert_eq!(args[0], "-u");
            assert_eq!(args[2..], ["bundled libs", "-m", "jobs", "a b"]);
            Ok(PathBuf::from(&args[1]).with_file_name("port"))
        };
        let first = start("job-1")?;
        let second = start("job-2")?;
        assert_ne!(first, second);
        assert!(session.connection("job-1", 123).is_none());
        for invalid in ["", "0", "65536", "wrong", "12345678901"] {
            fs::write(&first, invalid)?;
            assert!(session.connection("job-1", 123).is_none());
        }
        fs::write(&first, "52433")?;
        let old = session.connection("job-1", 123).unwrap();
        assert_eq!(
            serde_json::to_value(&old)?,
            json!({"id":old.id,"adapter":"debugpy","port":52433})
        );
        assert!(session.connection("job-2", 124).is_none());
        session.retire("job-1");
        assert!(!first.exists());
        assert!(session.connection("job-1", 123).is_none());
        fs::write(start("job-1")?, "52433")?;
        assert_ne!(old.id, session.connection("job-1", 123).unwrap().id);
        Ok(())
    }

    #[test]
    fn node_preserves_options_and_skips_existing_debuggers() -> Result<()> {
        let session = editor();
        for option in [None, Some("--enable-source-maps")] {
            let mut env: Vec<_> = option
                .into_iter()
                .map(|s| ("NODE_OPTIONS".into(), s.into()))
                .collect();
            let mut args = vec!["--".into(), "turbo.js".into()];
            session.prepare("javascript", "web", "node".into(), &mut args, &mut env)?;
            assert_eq!(args, ["--", "turbo.js"]);
            assert_eq!(env.len(), 1);
            assert!(env[0].1.starts_with("--require="));
            assert!(env[0].1.ends_with(option.unwrap_or("--trace-warnings")));
            session.retire("web");
        }
        let mut env = vec![("NODE_OPTIONS".into(), "--inspect-brk=12345".into())];
        session.prepare("javascript", "web", "node".into(), &mut vec![], &mut env)?;
        assert_eq!(env[0].1, "--inspect-brk=12345");
        let mut args = vec!["-u".into(), "-m".into(), "debugpy".into()];
        session.prepare("python", "worker", "python".into(), &mut args, &mut vec![])?;
        assert_eq!(args, ["-u", "-m", "debugpy"]);
        session.prepare("javascript", "bun", "bun".into(), &mut vec![], &mut vec![])?;
        assert!(session.launches.lock().unwrap().is_empty());
        Ok(())
    }
}

//! Supervise one local executable and the readers for its two output pipes.
use std::{path::Path, process::Stdio, time::Duration};

use anyhow::{Context, Result};
#[cfg(unix)]
use rustix::process::{kill_process_group, Pid, Signal};
use tokio::{
    process::{Child, Command},
    task::JoinSet,
    time::timeout,
};

use super::Logs;
use crate::host::parameters::Parameters;

pub(super) struct Process {
    pub(super) pid: u32,
    child: Child,
    readers: JoinSet<()>,
}

impl Process {
    pub(super) fn spawn(
        program: &Path,
        args: &[String],
        cwd: &Path,
        env: &[(String, String)],
        parameters: &Parameters,
        logs: Logs,
    ) -> Result<Self> {
        let mut command = Command::new(program);
        parameters.remove_sources(&mut command);
        command
            .env_remove("TANZANITE_CLI_PARENT")
            .env_remove("TANZANITE_DEBUG_SESSION")
            .env_remove("TANZANITE_DEBUG_LANGUAGES")
            .env_remove("TANZANITE_DEBUGPY_PATH")
            .env_remove("TANZANITE_DLV_PATH")
            .env_remove("TANZANITE_BUNDLED_CLI")
            .env_remove("TANZANITE_DCP_PATH")
            .env_remove("DCP_SECURE_TOKEN")
            .env_remove("DCP_LOG_SOCKET")
            .envs(env.iter().map(|(key, value)| (key, value)))
            .current_dir(cwd)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        #[cfg(windows)]
        command.creation_flags(0x0000_0200); // CREATE_NEW_PROCESS_GROUP

        let mut child = command
            .spawn()
            .with_context(|| format!("launch {program:?}"))?;
        let pid = child.id().context("missing child process ID")?;
        let stdout = child.stdout.take().context("missing stdout pipe")?;
        let stderr = child.stderr.take().context("missing stderr pipe")?;
        let mut readers = JoinSet::new();
        readers.spawn(async move { logs.stdout.pump(stdout).await });
        readers.spawn(async move { logs.stderr.pump(stderr).await });
        Ok(Self {
            pid,
            child,
            readers,
        })
    }

    #[cfg(unix)]
    fn group(&self) -> rustix::io::Result<Pid> {
        i32::try_from(self.pid)
            .ok()
            .and_then(Pid::from_raw)
            .ok_or(rustix::io::Errno::INVAL)
    }

    #[cfg(unix)]
    fn signal_group(&self, signal: Signal) -> rustix::io::Result<()> {
        match kill_process_group(self.group()?, signal) {
            Ok(()) | Err(rustix::io::Errno::SRCH) => Ok(()),
            Err(error) => Err(error),
        }
    }

    pub(super) async fn wait(&mut self) -> Result<i32> {
        // Child::wait caches its status, and join_next leaves pending tasks in
        // the set if a stop command interrupts either await.
        #[cfg(unix)]
        let first_wait = self.child.id().is_some();
        let exit = self.child.wait().await.context("wait for local process")?;
        #[cfg(unix)]
        if first_wait {
            // A launcher may exit before its workers and leave pipes open.
            // Do this immediately after reaping, never on a later cached wait.
            let cleanup = self.signal_group(Signal::KILL);
            // On Darwin killpg can return EPERM when the last descendant
            // is exiting. Only accept a confirmed disappearance, and never
            // send a second signal to a potentially reused group ID.
            #[cfg(target_os = "macos")]
            let cleanup = if cleanup == Err(rustix::io::Errno::PERM) {
                tokio::time::sleep(Duration::from_millis(20)).await;
                match rustix::process::test_kill_process_group(self.group()?) {
                    Err(rustix::io::Errno::SRCH) => Ok(()),
                    _ => cleanup,
                }
            } else {
                cleanup
            };
            cleanup.context("clean up workload process group")?;
        }
        // An escaped descendant may retain a pipe indefinitely.
        let drained = timeout(Duration::from_secs(2), async {
            while let Some(result) = self.readers.join_next().await {
                result.context("collect process logs")?;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await;
        match drained {
            Ok(result) => result?,
            Err(_) => self.readers.shutdown().await,
        }
        Ok(exit.code().unwrap_or(-1))
    }

    pub(super) async fn stop(&mut self) -> Result<()> {
        if self.child.id().is_some() {
            #[cfg(unix)]
            {
                self.signal_group(Signal::TERM)
                    .context("stop workload process group")?;
                match timeout(Duration::from_secs(3), self.wait()).await {
                    Ok(result) => return result.map(|_| ()),
                    Err(_) if self.child.id().is_some() => self
                        .signal_group(Signal::KILL)
                        .context("kill workload process group")?,
                    Err(_) => (),
                }
            }
            #[cfg(windows)]
            {
                let taskkill = std::env::var_os("SystemRoot")
                    .map(|root| Path::new(&root).join("System32/taskkill.exe"))
                    .context("missing Windows system directory")?;
                let mut kill = Command::new(taskkill);
                kill.args(["/F", "/T", "/PID", &self.pid.to_string()])
                    .kill_on_drop(true)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                let _ = timeout(Duration::from_secs(5), kill.status()).await;
                if self.child.try_wait()?.is_none() {
                    self.child.start_kill()?;
                }
            }
        }
        self.wait().await?;
        Ok(())
    }
}

#[cfg(unix)]
impl Drop for Process {
    fn drop(&mut self) {
        if self.child.id().is_some() {
            let _ = self.signal_group(Signal::KILL);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use futures_util::TryStreamExt;

    #[tokio::test]
    async fn exit_drains_both_pipes_and_preserves_literal_arguments() -> Result<()> {
        let logs = Logs::default();
        let directory = tempfile::tempdir()?;
        let mut process = Process::spawn(
            Path::new("/bin/sh"),
            &[
                "-c".into(),
                r#"printf %s "$1"; printf %s "$MESSAGE" >&2; exit 23"#.into(),
                "fixture".into(),
                "literal {{.Name}} $MESSAGE".into(),
            ],
            directory.path(),
            &[("MESSAGE".into(), "second".into())],
            &Parameters::default(),
            logs.clone(),
        )?;
        assert_eq!(process.wait().await?, 23);
        logs.close();
        for (source, expected) in [
            ("stdout", "literal {{.Name}} $MESSAGE"),
            ("stderr", "second"),
        ] {
            let bytes = logs
                .stream(source, true)
                .try_collect::<Vec<_>>()
                .await?
                .concat();
            assert_eq!(bytes, expected.as_bytes());
        }
        process.stop().await?;
        Ok(())
    }

    #[tokio::test]
    async fn a_cancelled_wait_can_be_stopped_and_reaped() -> Result<()> {
        let logs = Logs::default();
        let mut process = Process::spawn(
            Path::new("/bin/sh"),
            &["-c".into(), "sleep 30 & echo ready; wait".into()],
            Path::new("."),
            &[],
            &Parameters::default(),
            logs.clone(),
        )?;
        let mut output = logs.stream("stdout", true);
        tokio::select! {
            biased;
            result = process.wait() => panic!("unexpected exit: {result:?}"),
            bytes = output.try_next() => assert_eq!(bytes?.unwrap(), "ready\n"),
        }
        timeout(Duration::from_secs(5), process.stop()).await??;
        assert!(process.child.id().is_none());
        assert!(process.readers.is_empty());
        Ok(())
    }
}

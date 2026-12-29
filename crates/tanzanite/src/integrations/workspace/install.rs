//! A shared install belongs to a workspace root, independent of its Host or apps.
use std::{
    fs::{self, File, TryLockError},
    io::{Read, Seek, Write},
    path::Path,
    process::Stdio,
    time::Duration,
};

use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use tokio::process::{Child, Command};

use super::PackageManager;
use crate::{cache, host::Parameters};

pub(super) async fn install(
    root: &Path,
    manager: PackageManager,
    parameters: &Parameters,
) -> Result<()> {
    let executable = manager.executable();
    let mut command = Command::new(executable);
    parameters.remove_sources(&mut command);
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("TANZANITE_") {
            command.env_remove(key);
        }
    }
    command
        .env_remove("DCP_SECURE_TOKEN")
        .env_remove("DCP_LOG_SOCKET");
    install_once(root, &cache::cache_dir()?, executable, command)
        .await
        .with_context(|| format!("install workspace dependencies in {}", root.display()))
}

// Keep the lock and the last successful fingerprint in the same stable file.
// A cancelled waiter has no background job acquiring or holding the lock.
async fn lock(root: &Path, cache: &Path) -> Result<File> {
    cache::private_dir(cache)?;
    let dir = cache.join("workspace-installs");
    cache::private_dir(&dir)?;
    let key = Sha256::digest(root.as_os_str().as_encoded_bytes());
    let path = dir.join(format!("{key:x}"));
    let mut options = File::options();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(&path)?;
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file() && !cache::is_link(&metadata),
        "invalid workspace install cache entry"
    );
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::Error(e)) => return Err(e.into()),
            Err(TryLockError::WouldBlock) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
}

async fn install_once(
    root: &Path,
    cache: &Path,
    executable: &'static str,
    mut command: Command,
) -> Result<()> {
    let mut stamp = lock(root, cache).await?;
    // Check only after acquiring the lock. Another Host may just have installed.
    let mut previous = [0; 32];
    if stamp.metadata()?.len() == 32 {
        stamp.read_exact(&mut previous)?;
        if previous == fingerprint(root, executable).await? {
            return Ok(());
        }
    }
    // Never trust an older success after a failed or interrupted install, even
    // if the user later restores the old lockfile.
    stamp.set_len(0)?;
    stamp.rewind()?;
    eprintln!("Running {executable} install in {}", root.display());
    command
        .arg("install")
        .current_dir(root)
        .stdin(Stdio::null())
        // Package scripts can print registry credentials or other secrets.
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let mut child = Installer(command.spawn().with_context(|| {
        format!("could not start {executable} install, check that {executable} is on PATH")
    })?);
    let status = child.0.wait().await?;
    ensure!(
        status.success(),
        "{executable} install failed ({status}). Run `{executable} install` at the workspace root for details"
    );
    // The manager may have just created the lockfile and linked local packages.
    stamp.write_all(&fingerprint(root, executable).await?)?;
    Ok(())
}

struct Installer(Child);

#[cfg(unix)]
impl Drop for Installer {
    fn drop(&mut self) {
        use rustix::process::{kill_process_group, Pid, Signal};
        if let Some(pid) = self.0.id().and_then(|id| Pid::from_raw(id as i32)) {
            // Also stop lifecycle scripts if the Host cancels preparation.
            let _ = kill_process_group(pid, Signal::KILL);
        }
    }
}

const ROOT_FILES: &[&str] = &[
    "pnpm-workspace.yaml",
    "pnpm-lock.yaml",
    ".pnpmfile.cjs",
    ".pnpmfile.mjs",
    ".npmrc",
    "package-lock.json",
    "npm-shrinkwrap.json",
    "yarn.lock",
    ".yarnrc",
    ".yarnrc.yml",
    "bun.lock",
    "bun.lockb",
    "bunfig.toml",
];

async fn fingerprint(root: &Path, executable: &'static str) -> Result<[u8; 32]> {
    let root = root.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut files = Vec::new();
        let mut directories = vec![root.clone()];
        while let Some(dir) = directories.pop() {
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                let name = entry.file_name();
                let name = name.to_str().unwrap_or_default();
                if name == "package.json" || (dir == root && ROOT_FILES.contains(&name)) {
                    let path = entry.path();
                    ensure!(path.is_file(), "not a file: {}", path.display());
                    files.push(path);
                } else if !name.starts_with('.')
                    && !matches!(
                        name,
                        "node_modules" | "target" | "dist" | "build" | "coverage"
                    )
                    && entry.file_type()?.is_dir()
                    && !cache::is_link(&entry.metadata()?)
                {
                    directories.push(entry.path());
                }
            }
        }
        files.sort_unstable();
        let mut hash = Sha256::new();
        hash.update(executable.as_bytes());
        hash.update([root.join(".pnp.cjs").is_file() as u8]);
        for path in files {
            let key = path.as_os_str().as_encoded_bytes();
            hash.update(key.len().to_le_bytes());
            hash.update(key);
            let mut contents = Sha256::new();
            std::io::copy(&mut File::open(&path)?, &mut contents)?;
            hash.update(contents.finalize());
            if path.ends_with("package.json") {
                hash.update([path.with_file_name("node_modules").is_dir() as u8]);
            }
        }
        Ok(hash.finalize().into())
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fingerprints_manifests_and_config_but_not_generated_packages() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let app = root.join("apps/group/web");
        fs::create_dir_all(&app)?;
        fs::write(root.join("package.json"), "{}")?;
        fs::write(app.join("package.json"), "{}")?;
        let modules = app.join("node_modules");
        fs::create_dir(&modules)?;
        let original = fingerprint(root, "pnpm").await?;
        fs::write(modules.join("package.json"), "{}")?;
        fs::write(app.join("app.js"), "edited")?;
        fs::create_dir(root.join("target"))?;
        fs::write(root.join("target/package.json"), "{}")?;
        assert_eq!(original, fingerprint(root, "pnpm").await?);
        assert_ne!(original, fingerprint(root, "yarn").await?);
        for file in [
            "package.json",
            "apps/group/web/package.json",
            "pnpm-workspace.yaml",
            "pnpm-lock.yaml",
            ".npmrc",
        ] {
            let path = root.join(file);
            let before = fingerprint(root, "pnpm").await?;
            fs::write(path, "edited")?;
            assert_ne!(before, fingerprint(root, "pnpm").await?, "{file}");
        }
        let before = fingerprint(root, "pnpm").await?;
        fs::rename(modules, app.join(".removed"))?;
        assert_ne!(before, fingerprint(root, "pnpm").await?);
        Ok(())
    }

    #[cfg(unix)]
    fn installer(script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-ec", script]);
        command
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn concurrent_hosts_share_the_post_install_state_and_retry_failures() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let cache = root.join(".cache");
        let manifest = root.join("package.json");
        fs::write(&manifest, "{}")?;
        let run = || {
            install_once(
                root,
                &cache,
                "pnpm",
                installer(
                    r#"test "$0" = install; echo ok >> calls; mkdir -p node_modules; touch pnpm-lock.yaml"#,
                ),
            )
        };
        tokio::try_join!(run(), run())?;
        run().await?;
        assert_eq!(fs::read_to_string(root.join("calls"))?, "ok\n");

        fs::write(&manifest, "changed")?;
        let error = install_once(root, &cache, "pnpm", installer("echo private >&2; exit 17"))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("17") && !error.contains("private"));
        fs::write(manifest, "{}")?;
        run().await?;
        assert_eq!(fs::read_to_string(root.join("calls"))?, "ok\nok\n");
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancelled_install_releases_lock_without_recording_success() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let cache = root.join(".cache");
        let deadline = Duration::from_secs(5);
        {
            let pending = install_once(root, &cache, "pnpm", installer("touch started; sleep 30"));
            tokio::select! {
                result = pending => panic!("installer exited early: {result:?}"),
                result = tokio::time::timeout(deadline, async {
                    while !root.join("started").exists() {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                }) => result?,
            }
        }
        let retry = install_once(root, &cache, "pnpm", installer("touch retried"));
        tokio::time::timeout(deadline, retry).await??;
        assert!(root.join("retried").exists());
        Ok(())
    }
}

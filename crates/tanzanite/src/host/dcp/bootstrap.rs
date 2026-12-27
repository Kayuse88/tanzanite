//! Resolve an installed DCP first. Cache only the pinned NuGet package.
use std::collections::BTreeMap;
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use crate::cache::{cache_dir, is_link, private_dir};
use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tempfile::{NamedTempFile, TempDir};
use tokio_util::sync::CancellationToken;
use zip::ZipArchive;

use crate::host::runtime::resolve_program;

#[cfg(test)]
mod tests;

const EXE: &str = if cfg!(windows) { "dcp.exe" } else { "dcp" };
const MAX_PACKAGE: usize = 128 * 1024 * 1024;

#[derive(Deserialize)]
struct Lock {
    dcp_version: String,
    dcp_commit: String,
    nuget_version: String,
    targets: BTreeMap<String, Package>,
}

#[derive(Deserialize)]
struct Package {
    rid: String,
    sha256: String,
}

static LOCK: LazyLock<Lock> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../dcp-packages.lock.json"))
        .expect("valid embedded DCP package lock")
});

pub(super) fn version() -> &'static str {
    &LOCK.dcp_version
}

pub(super) struct Program {
    pub path: PathBuf,
    _files: Option<TempDir>,
}

// The CLI cannot know which runtime a Host builder selects. Ask for the
// embedded payload only once the Microsoft runtime actually starts.
async fn configured_dcp() -> Result<Option<PathBuf>> {
    if let Some(path) = env::var_os("TANZANITE_DCP_PATH").filter(|p| !p.is_empty()) {
        return Ok(Some(path.into()));
    }
    let Some(cli) = env::var_os("TANZANITE_BUNDLED_CLI")
        .filter(|_| env::var("TANZANITE_CLI_PARENT").as_deref() == Ok("1"))
    else {
        return Ok(None);
    };
    ensure!(
        Path::new(&cli).is_absolute(),
        "expected an absolute packaged CLI path"
    );
    let cache = cache_dir()?;
    let mut command = tokio::process::Command::new(cli);
    command
        .arg("resolve-bundled-dcp")
        .env_clear()
        .env("TANZANITE_CACHE_DIR", &cache)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    if let Some(root) = env::var_os("SystemRoot") {
        command.env("SystemRoot", root);
    }
    let output = tokio::time::timeout(Duration::from_secs(120), command.output())
        .await
        .context("packaged CLI timed out resolving DCP")?
        .context("extract DCP from packaged CLI")?;
    ensure!(
        output.status.success(),
        "packaged CLI failed to resolve DCP ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    let path: PathBuf = serde_json::from_slice(&output.stdout).context("read bundled DCP path")?;
    ensure!(
        path.file_name() == Some(OsStr::new(EXE))
            && path.parent().and_then(Path::parent) == Some(cache.join("dcp").as_path()),
        "unexpected bundled DCP path"
    );
    Ok(Some(path))
}

pub(super) async fn resolve() -> Result<Program> {
    if let Some(path) = installed(
        configured_dcp().await?.as_deref().map(Path::as_os_str),
        env::var_os("PATH").as_deref(),
        &env::current_dir()?,
    )? {
        return Ok(Program { path, _files: None });
    }
    // Windows toolchains share one official package per architecture.
    let platform = match env::consts::OS {
        "macos" => "apple-darwin",
        "windows" => "pc-windows-msvc",
        "linux" if cfg!(target_env = "musl") => "unknown-linux-musl",
        "linux" if cfg!(target_env = "gnu") => "unknown-linux-gnu",
        other => other,
    };
    let target = format!("{}-{platform}", env::consts::ARCH);
    let package = LOCK
        .targets
        .get(&target)
        .with_context(|| format!("no pinned DCP package for {target}; set TANZANITE_DCP_PATH"))?;
    let auto = match env::var("TANZANITE_DCP_AUTO_INSTALL") {
        Err(env::VarError::NotPresent) => true,
        Ok(s) if s == "0" || s.eq_ignore_ascii_case("false") => false,
        Ok(s) if s == "1" || s.eq_ignore_ascii_case("true") => true,
        _ => bail!("TANZANITE_DCP_AUTO_INSTALL must be 1, 0, true, or false"),
    };
    provision(&cache_dir()?, package, auto)
        .await
        .with_context(|| {
            format!(
                "prepare DCP {} for {target}; alternatively set TANZANITE_DCP_PATH",
                version()
            )
        })
}

fn installed(
    configured: Option<&OsStr>,
    path: Option<&OsStr>,
    cwd: &Path,
) -> Result<Option<PathBuf>> {
    let configured = configured.filter(|s| !s.is_empty());
    let name = Path::new(configured.unwrap_or_else(|| OsStr::new(EXE)));
    if name.file_name() != Some(name.as_os_str()) {
        return resolve_program(&cwd.join(name), cwd)
            .map(Some)
            .context("invalid TANZANITE_DCP_PATH");
    }
    // Skip empty PATH segments rather than accidentally trusting a project file.
    let mut inaccessible = None;
    for dir in path
        .into_iter()
        .flat_map(env::split_paths)
        .filter(|p| !p.as_os_str().is_empty())
    {
        let candidate = cwd.join(dir).join(name);
        if let Ok(program) = resolve_program(&candidate, cwd) {
            return Ok(Some(program));
        }
        if candidate.symlink_metadata().is_ok() {
            inaccessible = Some(candidate);
        }
    }
    if configured.is_some() {
        bail!("invalid TANZANITE_DCP_PATH: {name:?} not executable on PATH");
    }
    if let Some(candidate) = inaccessible {
        bail!("DCP on PATH is not executable: {}", candidate.display());
    }
    Ok(None)
}

async fn provision(root: &Path, package: &Package, auto: bool) -> Result<Program> {
    let dir = root.join("host-dcp");
    let id = format!("aspire.hosting.orchestration.{}", package.rid);
    let version = &LOCK.nuget_version;
    let filename = format!("{id}.{version}.nupkg");
    let path = dir.join(&filename);
    ensure!(
        auto || path.try_exists()?,
        "DCP missing and TANZANITE_DCP_AUTO_INSTALL is disabled"
    );
    private_dir(root)?;
    private_dir(&dir)?;
    let (bytes, downloaded) = match path.symlink_metadata() {
        Ok(meta) => {
            ensure!(
                meta.is_file() && !is_link(&meta) && meta.len() <= MAX_PACKAGE as u64,
                "unsafe DCP package cache at {}",
                path.display()
            );
            (tokio::fs::read(&path).await?, false)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound && auto => {
            eprintln!(
                "Downloading DCP {} ({}) from NuGet",
                LOCK.dcp_version, package.rid
            );
            let url = format!("https://api.nuget.org/v3-flatcontainer/{id}/{version}/{filename}");
            let mut response = reqwest::Client::builder()
                .https_only(true)
                .timeout(Duration::from_secs(120))
                .build()?
                .get(url)
                .send()
                .await?
                .error_for_status()?;
            let mut data = Vec::new();
            while let Some(chunk) = response.chunk().await? {
                ensure!(
                    data.len() + chunk.len() <= MAX_PACKAGE,
                    "DCP package too large"
                );
                data.extend_from_slice(&chunk);
            }
            (data, true)
        }
        Err(e) => return Err(e.into()),
    };
    let expected = package.sha256.clone();
    // Dropping a spawn_blocking handle does not interrupt decompression.
    let cancel = CancellationToken::new();
    let _guard = cancel.clone().drop_guard();
    tokio::task::spawn_blocking(move || {
        ensure!(
            format!("{:x}", Sha256::digest(&bytes)) == expected,
            "SHA-256 mismatch for DCP package at {}",
            path.display()
        );
        let program = extract(&bytes, &dir, &cancel)?;
        if downloaded && !cancel.is_cancelled() {
            let mut staging = NamedTempFile::new_in(&dir)?;
            staging.write_all(&bytes)?;
            match staging.persist_noclobber(&path) {
                Ok(_) => {}
                // Concurrent Hosts use their own verified bytes and never execute
                // anything installed by the other process.
                Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.error.into()),
            }
        }
        Ok(program)
    })
    .await?
}

fn extract(bytes: &[u8], dir: &Path, cancel: &CancellationToken) -> Result<Program> {
    let mut archive = ZipArchive::new(Cursor::new(bytes))?;
    for i in 0..archive.len() {
        let entry = archive.by_index_raw(i)?;
        let name = entry.name();
        ensure!(
            !entry.is_symlink()
                && entry.enclosed_name().is_some()
                && !name.contains(['\\', ':'])
                && !name
                    .trim_end_matches('/')
                    .split('/')
                    .any(|s| matches!(s, "" | "." | "..")),
            "unsafe DCP archive member {name:?}"
        );
    }
    let mut manifest = String::new();
    archive
        .by_name("tools/_manifest/spdx_2.2/bsi.json")?
        .read_to_string(&mut manifest)?;
    let origin: serde_json::Value = serde_json::from_str(manifest.trim_start_matches('\u{feff}'))?;
    ensure!(
        origin["Data"]["Build.BuildNumber"] == LOCK.dcp_version
            && origin["Data"]["Build.SourceVersion"] == LOCK.dcp_commit,
        "DCP package SBOM does not match the pinned build"
    );

    // Never reuse extracted executables. Use a private temporary directory
    // and fixed output basenames, independent of archive paths.
    let mut staging = tempfile::Builder::new();
    staging.prefix("run-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        staging.permissions(fs::Permissions::from_mode(0o700));
    }
    let files = staging.tempdir_in(dir)?;
    for name in [
        EXE,
        "dcptun_c",
        "LICENSE",
        "NOTICE",
        "THIRD-PARTY-NOTICES.TXT",
    ] {
        let member = if name == "THIRD-PARTY-NOTICES.TXT" {
            name.to_owned()
        } else {
            format!("tools/{name}")
        };
        let mut source = archive.by_name(&member)?;
        ensure!(source.is_file(), "invalid DCP package member {member}");
        let mut target = fs::File::create_new(files.path().join(name))?;
        loop {
            if cancel.is_cancelled() {
                return Err(super::DcpStartCancelled.into());
            }
            const CHUNK: u64 = 1024 * 1024;
            if io::copy(&mut source.by_ref().take(CHUNK), &mut target)? < CHUNK {
                break;
            }
        }
        #[cfg(unix)]
        if name == EXE || name == "dcptun_c" {
            use std::os::unix::fs::PermissionsExt;
            target.set_permissions(fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(Program {
        path: files.path().join(EXE),
        _files: Some(files),
    })
}

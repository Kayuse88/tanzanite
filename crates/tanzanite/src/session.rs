use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

/// Resolve an integration's project path from the Host package directory.
/// The CLI supplies that directory. Cargo also exposes it for direct `cargo run`
/// launches from elsewhere in a workspace. A standalone binary uses its cwd.
pub fn host_path(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    let path = path.as_ref();
    if path.is_absolute() {
        return Ok(path.to_owned());
    }
    let base = [
        "TANZANITE_HOST_DIR",
        "TANZANITE_APPHOST_DIR",
        "CARGO_MANIFEST_DIR",
    ]
    .into_iter()
    .find_map(|key| env::var_os(key).filter(|v| !v.is_empty()))
    .map(PathBuf::from)
    .unwrap_or_default();
    std::path::absolute(base.join(path))
}

/// Shared location for per-Host local data, independent of runtime sessions.
#[cfg(any(feature = "host", feature = "secrets", feature = "history"))]
pub(crate) fn data_dir() -> anyhow::Result<PathBuf> {
    use anyhow::{anyhow, ensure};
    let dir = env::var_os("TANZANITE_DATA_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            #[cfg(windows)]
            let base = env::var_os("LOCALAPPDATA").map(PathBuf::from);
            #[cfg(unix)]
            let base = env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/share")));
            base.map(|p| p.join("tanzanite"))
        })
        .ok_or_else(|| anyhow!("cannot locate data directory, set TANZANITE_DATA_DIR"))?;
    ensure!(dir.is_absolute(), "TANZANITE_DATA_DIR must be absolute");
    Ok(dir)
}

/// Preserve the existing identifier used for volumes and database passwords.
/// The input must be the canonical Host package directory.
#[cfg(any(feature = "host", feature = "secrets", feature = "history"))]
pub(crate) fn host_id(host: &Path) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(host.as_os_str().as_encoded_bytes());
    format!("{digest:x}")[..16].to_owned()
}

/// The per-user root for discovering local Host sessions.
pub fn runtime_dir() -> io::Result<PathBuf> {
    let dir = match env::var_os("TANZANITE_RUNTIME_DIR") {
        Some(path) => PathBuf::from(path),
        None => default_dir()?,
    };
    if !dir.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Tanzanite runtime directory must be absolute",
        ));
    }
    private_dir(dir)
}

pub fn sessions_dir() -> io::Result<PathBuf> {
    private_dir(runtime_dir()?.join("sessions"))
}

#[cfg(unix)]
fn default_dir() -> io::Result<PathBuf> {
    if let Some(base) = env::var_os("XDG_RUNTIME_DIR") {
        return Ok(PathBuf::from(base).join("tanzanite"));
    }
    Ok(env::temp_dir().join(format!("tanzanite-{}", rustix::process::getuid().as_raw())))
}

#[cfg(windows)]
fn default_dir() -> io::Result<PathBuf> {
    env::var_os("LOCALAPPDATA")
        .map(|base| PathBuf::from(base).join("Tanzanite").join("run"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "LOCALAPPDATA is unavailable"))
}

pub(crate) fn private_dir(path: PathBuf) -> io::Result<PathBuf> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&path)?;
    let meta = fs::symlink_metadata(&path)?;
    if !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("expected a private directory at {}", path.display()),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != rustix::process::getuid().as_raw() || meta.mode() & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "{} must be owned by the current user and private (mode 0700)",
                    path.display()
                ),
            ));
        }
    }
    Ok(path)
}

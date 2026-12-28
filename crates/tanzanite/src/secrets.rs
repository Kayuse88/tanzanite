//! Local development secrets shared by the CLI and Host. Values are plaintext
//! in the user's data directory, separate from generated database credentials.
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
};

use anyhow::{anyhow, ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};

use crate::cache::{is_link, private_dir};
use crate::session::{data_dir, host_id};

pub const MAX_VALUE_BYTES: usize = 64 * 1024;
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
const FILE_NAME: &str = "secrets.json";
type Values = BTreeMap<String, String>;

pub fn validate_name(name: &str) -> Result<()> {
    ensure!(
        crate::parameter::valid_segment(name),
        "invalid secret name: use ASCII letters and digits with single '-' or '_' separators"
    );
    Ok(())
}

fn validate_value(value: &str) -> Result<()> {
    ensure!(!value.is_empty(), "secret cannot be empty");
    ensure!(!value.contains('\0'), "secret cannot contain NUL");
    ensure!(value.len() <= MAX_VALUE_BYTES, "secret exceeds 64 KiB");
    Ok(())
}

pub fn generate() -> Result<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|_| anyhow!("could not generate secret"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// A location, never a cache of secret values. No directory is created until
/// the first write. Keys are exact strings even on case-insensitive filesystems.
pub struct Store {
    data: PathBuf,
    id: String,
}

impl Store {
    pub fn for_host(host: &Path) -> Result<Self> {
        let host = host.canonicalize().context("resolve Host directory")?;
        ensure!(host.is_dir(), "expected a Host directory");
        Ok(Self {
            data: data_dir()?,
            id: host_id(&host),
        })
    }

    pub fn list(&self) -> Result<Vec<String>> {
        Ok(self.snapshot()?.into_keys().collect())
    }

    pub fn contains(&self, name: &str) -> Result<bool> {
        validate_name(name)?;
        Ok(self.snapshot()?.contains_key(name))
    }

    pub(crate) fn snapshot(&self) -> Result<Values> {
        match self.directory(false)? {
            Some(dir) => load(&dir),
            None => Ok(Values::new()),
        }
    }

    pub fn set(&self, name: &str, value: &str, overwrite: bool) -> Result<bool> {
        validate_name(name)?;
        validate_value(value)?;
        self.update(true, |values| {
            if !overwrite && values.contains_key(name) {
                return false;
            }
            values.insert(name.to_owned(), value.to_owned());
            true
        })
    }

    pub fn remove(&self, name: &str) -> Result<bool> {
        validate_name(name)?;
        self.update(false, |values| values.remove(name).is_some())
    }

    fn directory(&self, create: bool) -> Result<Option<PathBuf>> {
        let secrets = self.data.join("secrets");
        let dir = secrets.join(&self.id);
        // Inspect each level before following it to a child, including dangling links.
        for path in [&self.data, &secrets, &dir] {
            let meta = match fs::symlink_metadata(path) {
                Ok(meta) => meta,
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    if !create {
                        return Ok(None);
                    }
                    private_dir(path)?;
                    fs::symlink_metadata(path)?
                }
                Err(e) => return Err(e.into()),
            };
            ensure!(meta.is_dir() && !is_link(&meta), "unsafe secret directory");
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                // The data root is also used for other Tanzanite application data.
                let mask = if path == &self.data { 0o022 } else { 0o077 };
                ensure!(
                    meta.uid() == rustix::process::getuid().as_raw() && meta.mode() & mask == 0,
                    "secret directories must be private and owned by the current user"
                );
            }
        }
        Ok(Some(dir))
    }

    fn update(&self, create: bool, change: impl FnOnce(&mut Values) -> bool) -> Result<bool> {
        let Some(dir) = self.directory(create)? else {
            return Ok(false);
        };
        // Lock a stable file, since every successful edit replaces the JSON
        // inode. Readers see one complete version without taking the lock.
        let lock = open(&dir.join("write.lock"), true)?.context("open secret store lock")?;
        lock.lock().context("lock secret store")?;
        let mut values = load(&dir)?;
        if !change(&mut values) {
            return Ok(false);
        }
        let mut file = tempfile::NamedTempFile::new_in(&dir)?;
        serde_json::to_writer(&mut file, &values)?;
        ensure!(
            file.as_file().metadata()?.len() <= MAX_FILE_BYTES,
            "secret store exceeds 16 MiB"
        );
        file.as_file().sync_all()?;
        file.persist(dir.join(FILE_NAME)).map_err(|e| e.error)?;
        Ok(true)
    }
}

fn open(path: &Path, lock: bool) -> Result<Option<File>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => ensure!(
            meta.is_file() && !is_link(&meta),
            "unsafe secret store file"
        ),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            if !lock {
                return Ok(None);
            }
        }
        Err(e) => return Err(e.into()),
    }
    let mut options = File::options();
    options.read(true).write(lock).create(lock);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && !is_link(&meta),
        "unsafe secret store file"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            meta.uid() == rustix::process::getuid().as_raw()
                && meta.mode() & 0o077 == 0
                && meta.nlink() <= 1,
            "secret store files must be private and owned by the current user"
        );
    }
    Ok(Some(file))
}

fn load(dir: &Path) -> Result<Values> {
    let Some(file) = open(&dir.join(FILE_NAME), false)? else {
        return Ok(Values::new());
    };
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_FILE_BYTES,
        "secret store exceeds 16 MiB"
    );
    // Serde diagnostics may contain the offending input. Never forward them
    // and never silently overwrite a malformed store on the next edit.
    let values: Values =
        serde_json::from_slice(&bytes).map_err(|_| anyhow!("invalid secret store contents"))?;
    for (name, value) in &values {
        validate_name(name)?;
        validate_value(value)?;
    }
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(root: &Path, host: &str) -> Store {
        Store {
            data: root.join("data"),
            id: host_id(&root.join(host)),
        }
    }

    #[test]
    fn missing_reads_and_rejected_writes_leave_no_files() -> Result<()> {
        let root = tempfile::tempdir()?;
        let store = store(root.path(), "host");
        assert!(!store.contains("db-password")?);
        assert!(store.list()?.is_empty());
        assert!(!store.remove("db-password")?);
        for key in ["", "../db", "db/name", "two--words", "KEY=VALUE"] {
            assert!(store.set(key, "value", true).is_err());
        }
        for value in ["", "ab\0cd", &"x".repeat(MAX_VALUE_BYTES + 1)] {
            assert!(store.set("password", value, true).is_err());
        }
        assert!(!store.data.exists());
        Ok(())
    }

    #[test]
    fn names_are_exact_values_are_literal_and_hosts_are_isolated() -> Result<()> {
        let root = tempfile::tempdir()?;
        let first = store(root.path(), "one");
        let second = store(root.path(), "two");
        let original = " $literal\n{{template}} 한글 ";
        assert!(first.set("api-key", original, false)?);
        assert!(!first.set("api-key", "ignored", false)?);
        assert!(first.set("API-key", "different", false)?);
        assert_eq!(first.list()?, ["API-key", "api-key"]);
        assert_eq!(first.snapshot()?["api-key"], original);
        assert!(!second.contains("api-key")?);
        let generated = generate()?;
        assert_eq!(URL_SAFE_NO_PAD.decode(&generated)?.len(), 32);
        assert!(first.set("api-key", &generated, true)?);
        assert_eq!(first.snapshot()?["api-key"], generated);
        assert!(first.remove("api-key")?);
        assert!(!first.remove("api-key")?);
        assert_eq!(first.list()?, ["API-key"]);
        Ok(())
    }

    #[test]
    fn concurrent_updates_do_not_lose_unrelated_keys() -> Result<()> {
        let root = tempfile::tempdir()?;
        let store = store(root.path(), "host");
        let barrier = std::sync::Barrier::new(5);
        std::thread::scope(|scope| {
            let (store, barrier) = (&store, &barrier);
            for i in 0..5 {
                scope.spawn(move || {
                    barrier.wait();
                    assert!(store.set(&format!("key-{i}"), "value", true).unwrap());
                });
            }
        });
        assert_eq!(store.list()?.len(), 5);
        Ok(())
    }

    #[test]
    fn corrupted_files_are_not_disclosed_or_replaced() -> Result<()> {
        let root = tempfile::tempdir()?;
        let store = store(root.path(), "host");
        store.set("key", "original", true)?;
        let path = store.directory(false)?.unwrap().join(FILE_NAME);
        for invalid in [
            r#""private-contents""#,
            r#"{"bad/key":"private-contents"}"#,
            "{",
        ] {
            fs::write(&path, invalid)?;
            let error = store.set("key", "replacement", true).unwrap_err();
            assert!(!format!("{error:#}").contains("private-contents"));
            assert!(store.list().is_err());
            assert_eq!(fs::read_to_string(&path)?, invalid);
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn refuses_permissive_or_redirected_store_paths() -> Result<()> {
        use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};

        let root = tempfile::tempdir()?;
        let store = store(root.path(), "host");
        store.set("key", "value", true)?;
        let dir = store.directory(false)?.unwrap();
        let path = dir.join(FILE_NAME);
        assert_eq!(dir.metadata()?.mode() & 0o777, 0o700);
        assert_eq!(path.metadata()?.mode() & 0o777, 0o600);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
        assert!(store.list().is_err());
        assert!(store.set("key", "new", true).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        for original in [
            path,
            dir.join("write.lock"),
            dir,
            store.data.join("secrets"),
        ] {
            let moved = original.with_extension("moved");
            fs::rename(&original, &moved)?;
            symlink(&moved, &original)?;
            assert!(store.set("key", "new", true).is_err());
            fs::remove_file(&original)?;
            fs::rename(moved, original)?;
        }
        assert_eq!(store.snapshot()?["key"], "value");
        Ok(())
    }
}

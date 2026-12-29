//! DCP runs Delve as the resource's foreground process. The editor attaches
//! to its existing Go target over DAP, without spawning another copy.
use std::{
    fs::File,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};

pub(super) fn resolve(configured: Option<String>) -> Option<PathBuf> {
    let executable = configured
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| if cfg!(windows) { "dlv.exe" } else { "dlv" }.to_owned());
    crate::host::runtime::resolve_program(Path::new(&executable), &crate::host_path(".").ok()?).ok()
}

pub(super) fn configure(program: &Path, directory: &Path, args: &mut Vec<String>) -> Result<()> {
    let marker = directory.join("port");
    let marker = marker.to_str().context("Delve log path must be UTF-8")?;
    let binary = program
        .to_str()
        .context("Go executable path must be UTF-8")?;
    args.splice(
        0..0,
        [
            "exec".into(),
            binary.to_owned(),
            "--headless".into(),
            "--listen=127.0.0.1:0".into(),
            format!("--log-dest={marker}"),
            "--".into(),
        ],
    );
    Ok(())
}

// Delve redirects its listening announcement to --log-dest, even without
// verbose logging. Require a complete line before caching a dynamic port.
pub(super) fn port(path: &Path) -> Option<u16> {
    let mut input = BufReader::new(File::open(path).ok()?.take(1024));
    let mut first = String::new();
    input.read_line(&mut first).ok()?;
    first
        .strip_suffix('\n')?
        .trim_end_matches('\r')
        .strip_prefix("API server listening at: 127.0.0.1:")?
        .parse::<u16>()
        .ok()
        .filter(|port| *port != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::debug::DebugSession;
    use std::fs;
    use uuid::Uuid;

    fn session(dlv: &Path) -> DebugSession {
        let id = Uuid::new_v4();
        DebugSession::configure(id, false, |key| match key {
            "TANZANITE_DEBUG_SESSION" => Some(id.to_string()),
            "TANZANITE_DEBUG_LANGUAGES" => Some("go".into()),
            "TANZANITE_DLV_PATH" => Some(dlv.to_str().unwrap().into()),
            _ => None,
        })
    }

    #[test]
    fn only_a_complete_local_announcement_makes_a_go_target_ready() -> Result<()> {
        let dlv = std::env::current_exe()?;
        let debug = session(&dlv);
        let mut args = vec!["--port".into(), "two words".into()];
        let program = debug.prepare("go", "api", "my app".into(), &mut args, &mut vec![])?;
        assert_eq!(program, dlv);
        assert_eq!(
            &args[..4],
            ["exec", "my app", "--headless", "--listen=127.0.0.1:0"]
        );
        assert_eq!(&args[5..], ["--", "--port", "two words"]);
        let marker = Path::new(args[4].strip_prefix("--log-dest=").unwrap());
        assert!(debug.connection("api", 123).is_none());
        for invalid in [
            "127.0.0.1:12",
            "127.0.0.1:0\n",
            "127.0.0.1:65536\n",
            "0.0.0.0:123\n",
        ] {
            fs::write(marker, format!("API server listening at: {invalid}"))?;
            assert!(debug.connection("api", 123).is_none());
        }
        fs::write(marker, "API server listening at: 127.0.0.1:49152\r\n")?;
        let connection = debug.connection("api", 123).unwrap();
        assert_eq!(connection.adapter, "delve");
        assert_eq!(connection.port, Some(49152));
        debug.retire("api");
        assert!(!marker.exists());
        assert!(debug.connection("api", 123).is_none());
        Ok(())
    }

    #[test]
    fn missing_delve_or_an_ordinary_run_preserves_the_go_command() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for debug in [DebugSession::default(), session(&dir.path().join("absent"))] {
            let mut args = vec!["--help".into()];
            let program = debug.prepare("go", "api", "service".into(), &mut args, &mut vec![])?;
            assert_eq!(program, Path::new("service"));
            assert_eq!(args, ["--help"]);
            assert!(debug.connection("api", 123).is_none());
        }
        Ok(())
    }
}

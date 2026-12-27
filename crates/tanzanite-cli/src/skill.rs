//! Install the skill shipped with this CLI, without a network or Cargo dependency.
use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

use anyhow::{ensure, Context, Result};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::json;
use tanzanite::cache::is_link;

use crate::output;

const SKILL: &str = include_str!("../skills/tanzanite/SKILL.md");

#[derive(Args)]
pub struct Options {
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Preview the bundled Tanzanite skill without writing files
    Show,
    /// Compare an installed skill with this version of the CLI
    Status(Destination),
    /// Install the bundled skill in the current directory or a user skills directory
    Install {
        #[command(flatten)]
        destination: Destination,
        /// Replace a different SKILL.md, including local edits
        #[arg(long)]
        force: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Agent {
    Codex,
    #[value(alias = "claude-code")]
    Claude,
}

#[derive(Args)]
struct Destination {
    /// Choose .agents/skills (Codex) or .claude/skills (Claude Code)
    #[arg(long, value_enum, default_value = "codex")]
    agent: Agent,
    /// Use the home directory instead of the current directory
    #[arg(long)]
    global: bool,
    /// Custom skills directory to contain tanzanite/SKILL.md
    #[arg(long, value_name = "PATH", conflicts_with_all = ["agent", "global"])]
    dir: Option<PathBuf>,
}

impl Destination {
    fn path(self) -> Result<PathBuf> {
        let skills = if let Some(dir) = self.dir {
            ensure!(!dir.as_os_str().is_empty(), "empty skills directory");
            std::path::absolute(dir)?
        } else {
            let root = if self.global {
                std::env::home_dir()
                    .filter(|home| home.is_absolute())
                    .context("cannot locate home directory, use --dir")?
            } else {
                std::env::current_dir()?
            };
            root.join(match self.agent {
                Agent::Codex => ".agents/skills",
                Agent::Claude => ".claude/skills",
            })
        };
        Ok(skills.join("tanzanite/SKILL.md"))
    }
}

#[derive(PartialEq)]
enum State {
    Missing,
    Current,
    Modified,
}

fn inspect(path: &Path, create: bool) -> Result<State> {
    // Check each directory from the top down before accessing its children.
    // A project may contain links that redirect installation outside the project.
    let parent = path.parent().context("missing skill directory")?;
    let ancestors = parent.ancestors().collect::<Vec<_>>();
    for entry in ancestors.into_iter().rev() {
        // macOS supplies these system aliases for absolute temporary paths.
        #[cfg(target_os = "macos")]
        if entry == Path::new("/var") || entry == Path::new("/tmp") {
            continue;
        }
        let meta = match fs::symlink_metadata(entry) {
            Ok(meta) => meta,
            Err(e) if create && e.kind() == ErrorKind::NotFound => {
                fs::create_dir(entry).with_context(|| format!("create {}", entry.display()))?;
                fs::symlink_metadata(entry)?
            }
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(State::Missing),
            Err(e) => return Err(e).with_context(|| format!("inspect {}", entry.display())),
        };
        ensure!(
            meta.is_dir() && !is_link(&meta),
            "expected a regular directory at {}",
            entry.display()
        );
    }
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(State::Missing),
        Err(e) => return Err(e).with_context(|| format!("inspect {}", path.display())),
    };
    ensure!(
        meta.is_file() && !is_link(&meta),
        "expected a regular file at {}",
        path.display()
    );
    if meta.len() == SKILL.len() as u64 && fs::read(path)? == SKILL.as_bytes() {
        Ok(State::Current)
    } else {
        Ok(State::Modified)
    }
}

fn install(path: &Path, force: bool) -> Result<&'static str> {
    let state = inspect(path, true)?;
    if state == State::Current {
        return Ok("unchanged");
    }
    if state == State::Modified && !force {
        return Err(output::error(
            "skill_conflict",
            "Existing skill differs. Compare with 'tanzanite skill show' or use --force to replace it",
        ));
    }
    let dir = path.parent().context("missing skill directory")?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(SKILL.as_bytes())?;
    if state == State::Missing {
        file.persist_noclobber(path)?;
        Ok("installed")
    } else {
        file.persist(path)?;
        Ok("updated")
    }
}

pub fn execute(options: Options, json: bool) -> Result<i32> {
    let (command, path, status) = match options.action {
        Action::Show => {
            if json {
                output::emit(json!({"ok": true, "command": "skill show", "content": SKILL}))?;
            } else {
                print!("{SKILL}");
            }
            return Ok(0);
        }
        Action::Status(destination) => {
            let path = destination.path()?;
            let status = match inspect(&path, false)? {
                State::Missing => "missing",
                State::Current => "current",
                State::Modified => "modified",
            };
            ("skill status", path, status)
        }
        Action::Install { destination, force } => {
            let path = destination.path()?;
            let status = install(&path, force)
                .with_context(|| format!("install skill at {}", path.display()))?;
            ("skill install", path, status)
        }
    };
    if json {
        output::emit(json!({
            "ok": true, "command": command, "path": path.to_string_lossy(), "status": status
        }))?;
    } else {
        println!("{status} {}", path.display());
    }
    Ok(0)
}

//! Manage the local secrets of a Host package without building or launching it.
mod input;

use std::path::Path;

use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use serde_json::json;
use tanzanite::secrets::{self, Store};

use crate::{output, project};

/// Identify the command even when clap failed before producing matches.
/// A resource called "secret" on another command should keep its usual errors.
pub fn invoked() -> bool {
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--manifest-path" {
            args.next();
        } else if arg != "--json" && !arg.as_encoded_bytes().starts_with(b"--manifest-path=") {
            return arg == "secret" || arg == "secrets";
        }
    }
    false
}

#[derive(Args)]
pub struct Options {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Save or replace a secret. Prompts without echo when run in a terminal.
    Set {
        #[command(flatten)]
        key: Key,
        /// Read a UTF-8 value from a pipe, stripping one final LF or CRLF
        #[arg(long, conflicts_with = "from_env")]
        stdin: bool,
        /// Copy the value of an existing environment variable
        #[arg(long, value_name = "VARIABLE")]
        from_env: Option<String>,
    },
    /// Generate and store a URL-safe secret from 32 random bytes
    Generate {
        #[command(flatten)]
        key: Key,
        /// Replace an existing local value
        #[arg(long)]
        force: bool,
    },
    /// List stored names in alphabetical order
    List,
    /// Check whether a name is stored locally, without printing its value
    #[command(visible_alias = "status")]
    Get(Key),
    /// Remove a stored value for future runs
    #[command(visible_alias = "delete")]
    Remove(Key),
}

#[derive(Args)]
struct Key {
    /// Exact name declared with add_secret or add_connection_string
    #[arg(value_parser = name)]
    name: String,
}

fn name(raw: &str) -> Result<String, String> {
    secrets::validate_name(raw).map_err(|e| e.to_string())?;
    Ok(raw.to_owned())
}

fn missing(name: &str) -> anyhow::Error {
    output::error(
        "not_found",
        format!("No local secret named '{name}' for this Host."),
    )
}

pub async fn execute(manifest: Option<&Path>, options: Options, json: bool) -> Result<i32> {
    let (manifest, _) = project::host_manifests(manifest).await?;
    let store = Store::for_host(manifest.parent().context("missing Host directory")?)?;
    let (action, name, message) = match options.command {
        Command::List => {
            let names = store.list()?;
            if json {
                output::emit(json!({"ok":true, "command":"secret list", "secrets":names}))?;
            } else if names.is_empty() {
                println!("No local secrets for this Host.");
            } else {
                for name in names {
                    println!("{name}");
                }
            }
            return Ok(0);
        }
        Command::Set {
            key,
            stdin,
            from_env,
        } => {
            let value = input::read(stdin, from_env.as_deref(), json)?;
            store.set(&key.name, &value, true)?;
            ("set", key.name, "Saved")
        }
        Command::Generate { key, force } => {
            if !store.set(&key.name, &secrets::generate()?, force)? {
                return Err(output::error(
                    "secret_exists",
                    format!(
                        "Local secret '{}' already exists. Use --force to replace it.",
                        key.name
                    ),
                ));
            }
            ("generate", key.name, "Generated")
        }
        Command::Get(key) => {
            if !store.contains(&key.name)? {
                return Err(missing(&key.name));
            }
            ("get", key.name, "Configured")
        }
        Command::Remove(key) => {
            if !store.remove(&key.name)? {
                return Err(missing(&key.name));
            }
            ("remove", key.name, "Removed")
        }
    };
    if json {
        output::emit(json!({
            "ok":true, "command":format!("secret {action}"), "name":name,
            "configured":action != "remove"
        }))?;
    } else {
        println!("{message} local secret '{name}'.");
    }
    Ok(0)
}

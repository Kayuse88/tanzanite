//! Editor profiles use the CLI as a stdio adapter and resolve the target at debug time.
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::{ErrorKind, Write},
    path::Path,
};

use anyhow::{ensure, Context, Result};
use clap::{Args, ValueEnum};
use serde_json::{json, Value};

use super::{HOST, RESOURCE};

#[derive(Clone, Copy, ValueEnum)]
enum Editor {
    Vscode,
    Zed,
}

#[derive(Args)]
pub(super) struct Setup {
    /// Editor to configure in the current directory
    #[arg(value_enum)]
    editor: Editor,
    /// Add an attach profile for a running process resource. Repeat for more resources.
    #[arg(long = "resource", value_name = "NAME")]
    resources: Vec<String>,
    /// Print JSON keyed by file path for manual merging instead of writing files
    #[arg(long)]
    print: bool,
}

type Files = BTreeMap<&'static str, Value>;

pub(super) fn create(manifest: Option<&Path>, dap: &super::Options, options: &Setup) -> Result<()> {
    let exe = std::env::current_exe()?;
    let exe = exe.to_str().context("CLI path must be UTF-8")?;
    let manifest = match manifest {
        Some(path) => Some(crate::project::locate_manifest(Some(path))?),
        None => crate::project::locate_manifest(None).ok(),
    };
    let mut args = vec!["dap"];
    if let Some(path) = &manifest {
        args.extend([
            "--manifest-path",
            path.to_str().context("manifest path must be UTF-8")?,
        ]);
    }
    let runtime = dap.runtime.map(|value| value.to_string());
    if let Some(name) = &runtime {
        args.extend(["--runtime", name]);
    }
    if let Some(bin) = &dap.bin {
        args.extend(["--bin", bin]);
    }
    if let Some(path) = &dap.adapter {
        args.extend([
            "--adapter",
            path.to_str().context("adapter path must be UTF-8")?,
        ]);
    }
    let files = options.files(exe, &args)?;
    if options.print {
        println!("{}", serde_json::to_string_pretty(&files)?);
        return Ok(());
    }
    write_files(Path::new("."), &files)
}

impl Setup {
    fn files(&self, exe: &str, args: &[&str]) -> Result<Files> {
        let profile = |name: &str, request: &str, program: &str| match self.editor {
            Editor::Vscode => json!({
                "type": "lldb-dap", "name": name, "request": request, "program": program,
                "debugAdapterExecutable": exe, "debugAdapterArgs": args,
            }),
            Editor::Zed => json!({
                "adapter": "CodeLLDB", "label": name, "request": request, "program": program,
            }),
        };
        let mut profiles = vec![
            profile("Tanzanite: Launch Host", "launch", HOST),
            profile("Tanzanite: Attach to Host", "attach", HOST),
        ];
        let mut seen = HashSet::new();
        for name in &self.resources {
            ensure!(!name.trim().is_empty(), "resource name cannot be empty");
            if seen.insert(name) {
                profiles.push(profile(
                    &format!("Tanzanite: Attach to {name}"),
                    "attach",
                    &format!("{RESOURCE}{name}"),
                ));
            }
        }
        Ok(match self.editor {
            Editor::Vscode => Files::from([(
                ".vscode/launch.json",
                json!({"version": "0.2.0", "configurations": profiles}),
            )]),
            Editor::Zed => Files::from([
                (".zed/debug.json", Value::Array(profiles)),
                (
                    ".zed/settings.json",
                    json!({"dap": {"CodeLLDB": {"binary": exe, "args": args}}}),
                ),
            ]),
        })
    }
}

fn write_files(root: &Path, files: &Files) -> Result<()> {
    // Check both Zed files before creating either, including dangling links.
    for name in files.keys() {
        let file = root.join(name);
        let dir = file.parent().unwrap();
        if let Ok(meta) = fs::symlink_metadata(dir) {
            ensure!(
                meta.is_dir() && !tanzanite::cache::is_link(&meta),
                "expected a regular directory at {}",
                dir.display()
            );
        }
        match fs::symlink_metadata(&file) {
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
            Ok(_) => anyhow::bail!("refusing to overwrite {name}. Use --print to merge manually"),
        }
    }
    for (name, contents) in files {
        let file = root.join(name);
        fs::create_dir_all(file.parent().unwrap())?;
        let mut output = fs::File::create_new(file).with_context(|| format!("create {name}"))?;
        writeln!(output, "{}", serde_json::to_string_pretty(contents)?)?;
        println!("Created {name}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vscode_uses_the_cli_for_every_profile() -> Result<()> {
        let args = ["dap", "--manifest-path", "/my project/host/Cargo.toml"];
        let files = Setup {
            editor: Editor::Vscode,
            resources: vec!["web".into()],
            print: true,
        }
        .files("/my cli", &args)?;
        let profiles = files[".vscode/launch.json"]["configurations"]
            .as_array()
            .unwrap();
        assert_eq!(profiles[0]["request"], "launch");
        assert_eq!(profiles[1]["request"], "attach");
        assert_eq!(profiles[2]["program"], "tanzanite:resource:web");
        for p in profiles {
            assert_eq!(p["type"], "lldb-dap");
            assert_eq!(p["debugAdapterExecutable"], "/my cli");
            assert_eq!(p["debugAdapterArgs"], json!(args));
        }
        Ok(())
    }

    #[test]
    fn zed_preserves_existing_settings_before_creating_profiles() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join(".zed");
        fs::create_dir(&dir)?;
        fs::write(dir.join("settings.json"), "// local settings")?;
        let files = Setup {
            editor: Editor::Zed,
            resources: vec!["web".into(), "web".into()],
            print: false,
        }
        .files("cli", &["dap"])?;
        assert_eq!(
            files[".zed/settings.json"]["dap"]["CodeLLDB"],
            json!({"binary": "cli", "args": ["dap"]})
        );
        let profiles = files[".zed/debug.json"].as_array().unwrap();
        assert_eq!(profiles.len(), 3);
        assert_eq!(profiles[2]["program"], "tanzanite:resource:web");
        assert!(write_files(tmp.path(), &files).is_err());
        assert!(!dir.join("debug.json").exists());
        assert_eq!(
            fs::read_to_string(dir.join("settings.json"))?,
            "// local settings"
        );
        Ok(())
    }
}

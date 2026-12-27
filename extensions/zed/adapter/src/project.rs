//! Resolve the worktree for attach, and defer Host selection and building to launch.
use std::{
    env,
    path::{Path, PathBuf},
    process::Stdio,
};

use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use tokio::process::Command;

pub struct Project {
    pub workspace: PathBuf,
    root: PathBuf,
    manifest: PathBuf,
    packages: Vec<Package>,
}

#[derive(Deserialize)]
struct Metadata {
    workspace_root: PathBuf,
    packages: Vec<Package>,
}

#[derive(Deserialize)]
struct Package {
    id: String,
    name: String,
    manifest_path: PathBuf,
    default_run: Option<String>,
    dependencies: Vec<Dependency>,
    targets: Vec<Target>,
}

#[derive(Deserialize)]
struct Dependency {
    name: String,
    kind: Option<String>,
    uses_default_features: bool,
    features: Vec<String>,
}

#[derive(Deserialize)]
struct Target {
    name: String,
    kind: Vec<String>,
}

impl Package {
    fn binaries(&self) -> impl Iterator<Item = &str> {
        self.targets
            .iter()
            .filter(|target| target.kind.iter().any(|k| k == "bin"))
            .map(|target| target.name.as_str())
    }

    fn is_host(&self) -> bool {
        self.binaries().next().is_some()
            && self.dependencies.iter().any(|dep| {
                dep.name == "tanzanite"
                    && dep.kind.is_none()
                    && (dep.uses_default_features
                        || dep
                            .features
                            .iter()
                            .any(|f| !matches!(f.as_str(), "cargo" | "http")))
            })
    }
}

async fn cargo(root: &Path, manifest: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let program = env::var_os("CARGO")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "cargo".into());
    let output = Command::new(program)
        .current_dir(root)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .args(args)
        .arg("--manifest-path")
        .arg(manifest)
        .output()
        .await
        .with_context(|| format!("Could not run cargo {}", args[0]))?;
    ensure!(
        output.status.success(),
        "cargo {} failed: {}",
        args[0],
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(output.stdout)
}

impl Project {
    pub async fn discover(root: &Path, manifest_path: Option<&str>) -> Result<Self> {
        let manifest = if let Some(path) = manifest_path.filter(|p| !p.is_empty()) {
            root.join(path)
        } else {
            let host = root.join("host/Cargo.toml");
            let legacy = root.join("apphost/Cargo.toml");
            match (host.is_file(), legacy.is_file()) {
                (true, false) => host,
                (false, true) => legacy,
                _ => root.join("Cargo.toml"),
            }
        };
        let manifest = manifest.canonicalize().with_context(|| {
            format!(
                "Cannot open {}. Set manifestPath to the Host Cargo.toml.",
                manifest.display()
            )
        })?;
        let output = cargo(
            root,
            &manifest,
            &["metadata", "--no-deps", "--format-version=1"],
        )
        .await?;
        let metadata: Metadata =
            serde_json::from_slice(&output).context("Invalid Cargo metadata")?;
        Ok(Self {
            workspace: metadata.workspace_root.canonicalize()?,
            root: root.to_owned(),
            manifest,
            packages: metadata.packages,
        })
    }

    fn host(&self) -> Result<&Package> {
        if let Some(package) = self.packages.iter().find(|p| {
            p.manifest_path
                .canonicalize()
                .is_ok_and(|path| path == self.manifest)
        }) {
            return Ok(package);
        }
        let mut hosts = self.packages.iter().filter(|p| p.is_host());
        hosts
            .next()
            .filter(|_| hosts.next().is_none())
            .context("Set manifestPath to one Host package in this workspace.")
    }

    pub async fn build(&self, bin: Option<&str>) -> Result<(PathBuf, PathBuf)> {
        let package = self.host()?;
        let bins: Vec<_> = package.binaries().collect();
        let fallback = match bins.as_slice() {
            [only] => *only,
            _ => &package.name,
        };
        let name = bin.or(package.default_run.as_deref()).unwrap_or(fallback);
        ensure!(
            bins.contains(&name),
            "Set bin to a Host binary in {} ({}).",
            package.name,
            bins.join(", ")
        );
        let output = cargo(
            &self.root,
            &package.manifest_path,
            &[
                "build",
                "--package",
                &package.name,
                "--bin",
                name,
                "--message-format=json-render-diagnostics",
            ],
        )
        .await?;
        // Respect Cargo's target directory, target triple and platform executable suffix.
        for line in output
            .split(|&byte| byte == b'\n')
            .filter(|line| !line.is_empty())
        {
            let msg: serde_json::Value = serde_json::from_slice(line)?;
            if msg["reason"] == "compiler-artifact"
                && msg["package_id"] == package.id
                && msg["target"]["name"] == name
                && msg["target"]["kind"]
                    .as_array()
                    .is_some_and(|kinds| kinds.iter().any(|kind| kind == "bin"))
            {
                if let Some(path) = msg["executable"].as_str() {
                    let cwd = package
                        .manifest_path
                        .parent()
                        .context("Invalid Host manifest path")?;
                    return Ok((path.into(), cwd.to_owned()));
                }
            }
        }
        anyhow::bail!("Cargo produced no executable for {name}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[tokio::test]
    async fn discovers_the_workspace_and_builds_the_selected_binary() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let host = root.join("apphost");
        fs::create_dir_all(host.join("src/bin"))?;
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = ['apphost']\n",
        )?;
        fs::write(
            host.join("Cargo.toml"),
            "[package]\nname='demo'\nversion='0.1.0'\ndefault-run='worker'\n",
        )?;
        fs::write(host.join("src/main.rs"), "fn main() {}")?;
        fs::write(host.join("src/bin/worker.rs"), "fn main() {}")?;
        let project = Project::discover(&root, None).await?;
        assert_eq!(project.workspace, root);
        let (worker, cwd) = project.build(None).await?;
        assert_eq!(cwd.canonicalize()?, host);
        assert!(worker.is_file());
        assert_eq!(worker.file_stem().unwrap(), "worker");
        assert!(project
            .build(Some("missing"))
            .await
            .unwrap_err()
            .to_string()
            .contains("Set bin"));
        let (demo, _) = project.build(Some("demo")).await?;
        assert_eq!(demo.file_stem().unwrap(), "demo");
        Ok(())
    }

    #[tokio::test]
    async fn virtual_workspaces_ignore_clients_and_require_an_unambiguous_host() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = ['cli', 'server', 'client']\n",
        )?;
        for (name, feature) in [("cli", "cargo"), ("client", "http"), ("server", "rust")] {
            let package = root.join(name);
            fs::create_dir_all(package.join("src"))?;
            fs::write(package.join("src/main.rs"), "fn main() {}")?;
            fs::write(package.join("Cargo.toml"), format!(
                "[package]\nname='{name}'\nversion='0.1.0'\n[dependencies.tanzanite]\nversion='1'\ndefault-features=false\nfeatures=['{feature}']\n"
            ))?;
        }
        let mut project = Project::discover(root, None).await?;
        assert_eq!(project.host()?.name, "server");
        for pkg in &mut project.packages {
            pkg.dependencies[0].uses_default_features = true;
        }
        assert!(project.host().is_err());
        let explicit = Project::discover(root, Some("server/Cargo.toml")).await?;
        assert_eq!(explicit.host()?.name, "server");
        Ok(())
    }
}

//! Workspace settings are shared. Each app remains an ordinary, independently
//! addressable process with its own endpoint, lifecycle and debugger.
mod install;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};

use crate::{AppModel, Process, Resource, ResourceBuilder};

/// Package manager used for workspace installation and direct package scripts.
/// Import a variant, e.g. `use tanzanite::PackageManager::Pnpm;`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PackageManager {
    Npm,
    Pnpm,
    Yarn,
    Bun,
}

impl PackageManager {
    fn executable(self) -> &'static str {
        match (self, cfg!(windows)) {
            (Self::Npm, true) => "npm.exe",
            (Self::Pnpm, true) => "pnpm.exe",
            (Self::Yarn, true) => "yarn.exe",
            (Self::Bun, true) => "bun.exe",
            (Self::Npm, false) => "npm",
            (Self::Pnpm, false) => "pnpm",
            (Self::Yarn, false) => "yarn",
            (Self::Bun, false) => "bun",
        }
    }

    fn detect(root: &Path) -> Result<Self> {
        let path = root.join("package.json");
        let bytes = std::fs::read(&path).with_context(|| format!("read {}", path.display()))?;
        let manifest: serde_json::Value =
            serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))
                .with_context(|| format!("parse {}", path.display()))?;
        ensure!(
            manifest.is_object(),
            "expected an object in {}",
            path.display()
        );
        if let Some(field) = manifest.get("packageManager") {
            let value = field.as_str().context("packageManager must be a string")?;
            return match value.split('@').next() {
                Some("pnpm") => Ok(Self::Pnpm),
                Some("npm") => Ok(Self::Npm),
                Some("yarn") => Ok(Self::Yarn),
                Some("bun") => Ok(Self::Bun),
                _ => bail!(
                    "unsupported packageManager in {}, specify .package_manager(...) explicitly",
                    path.display()
                ),
            };
        }

        let markers: &[(Self, &[&str])] = &[
            (Self::Pnpm, &["pnpm-lock.yaml", "pnpm-workspace.yaml"]),
            (Self::Yarn, &["yarn.lock"]),
            (Self::Bun, &["bun.lock", "bun.lockb"]),
            (Self::Npm, &["package-lock.json", "npm-shrinkwrap.json"]),
        ];
        let mut found = markers
            .iter()
            .filter(|(_, files)| files.iter().any(|file| root.join(file).is_file()))
            .map(|(manager, _)| *manager);
        let manager = found.next().unwrap_or(Self::Npm);
        ensure!(
            found.next().is_none(),
            "multiple package managers detected in {}, set packageManager or call .package_manager(...)",
            root.display()
        );
        Ok(manager)
    }
}

// Only local runtime preparation needs these plans. A snapshot or Compose
// export must never install anything or depend on a package manager on PATH.
#[derive(Default)]
pub(crate) struct Workspaces {
    roots: BTreeMap<PathBuf, Plan>,
    #[cfg(feature = "turbo")]
    pub(super) local_turbo: std::collections::BTreeSet<String>,
}

struct Plan {
    manager: PackageManager,
    install: bool,
}

impl Workspaces {
    fn check_manager(&self, root: &Path, manager: PackageManager) -> Result<()> {
        if let Some(plan) = self.roots.get(root) {
            ensure!(
                plan.manager == manager,
                "conflicting package managers for {} ({:?} and {manager:?})",
                root.display(),
                plan.manager
            );
        }
        Ok(())
    }

    pub(crate) async fn prepare(
        self,
        _model: &mut AppModel,
        parameters: &crate::host::Parameters,
    ) -> Result<()> {
        let installs = self.roots.iter().filter(|(_, plan)| plan.install);
        futures_util::future::try_join_all(
            installs.map(|(root, plan)| install::install(root, plan.manager, parameters)),
        )
        .await?;
        // A fresh checkout has no local Turbo binary at declaration time.
        // Recheck after installing, including for legacy add_turbo_build tasks,
        // without replacing a caller's explicit executable.
        if !self.roots.values().any(|plan| plan.install) {
            return Ok(());
        }
        #[cfg(feature = "turbo")]
        for spec in &mut _model.resources {
            if !self.local_turbo.contains(&spec.name) {
                continue;
            }
            let crate::ResourceKindSpec::Process {
                program,
                cwd: Some(root),
                ..
            } = &mut spec.kind
            else {
                continue;
            };
            if self
                .roots
                .get(&root.canonicalize()?)
                .is_some_and(|plan| plan.install)
            {
                if let Some(binary) = super::turbo::local_binary(&root.join("node_modules")) {
                    *program = binary;
                }
            }
        }
        Ok(())
    }
}

/// Shared configuration for apps in a JavaScript monorepo.
///
/// Declare the workspace first, then register a separate app for every process
/// that needs its own ports, environment, restart controls or debugger.
#[must_use = "register applications on the workspace with add_app or add_task"]
pub struct Workspace<'a> {
    builder: &'a ResourceBuilder,
    name: String,
    root: PathBuf,
    manager: std::sync::OnceLock<PackageManager>,
    install: bool,
    executable: Option<PathBuf>,
    #[cfg(feature = "turbo")]
    turbo: bool,
}

impl ResourceBuilder {
    /// Open a JavaScript workspace and run package scripts directly. Enable the
    /// corresponding pnpm, yarn, bun or javascript (npm) feature for the runner.
    #[cfg(any(
        feature = "pnpm",
        feature = "javascript",
        feature = "yarn",
        feature = "bun"
    ))]
    pub fn add_workspace(
        &self,
        name: impl Into<String>,
        root: impl AsRef<Path>,
    ) -> Result<Workspace<'_>> {
        Workspace::new(self, name.into(), root.as_ref())
    }

    /// Open a pnpm workspace. Equivalent to `add_workspace(...)?.package_manager(Pnpm)`.
    #[cfg(feature = "pnpm")]
    pub fn add_pnpm_workspace(
        &self,
        name: impl Into<String>,
        root: impl AsRef<Path>,
    ) -> Result<Workspace<'_>> {
        Ok(self
            .add_workspace(name, root)?
            .package_manager(PackageManager::Pnpm))
    }

    /// Run individual apps through Turborepo. Only the `turbo` feature is needed.
    ///
    /// ```no_run
    /// # fn main() -> anyhow::Result<()> {
    /// use tanzanite::{Host, PackageManager::Pnpm};
    ///
    /// let host = Host::new();
    /// let frontend = host.add_turbo_workspace("frontend", "../frontend")?
    ///     .package_manager(Pnpm)
    ///     .install();
    /// let api = frontend.add_app("api", "@acme/api")?.http_endpoint("PORT");
    /// frontend.add_app("web", "@acme/web")?.http_endpoint("PORT").reference(api);
    /// # Ok(())
    /// # }
    /// ```
    #[cfg(feature = "turbo")]
    pub fn add_turbo_workspace(
        &self,
        name: impl Into<String>,
        root: impl AsRef<Path>,
    ) -> Result<Workspace<'_>> {
        let mut workspace = Workspace::new(self, name.into(), root.as_ref())?;
        ensure!(
            ["turbo.json", "turbo.jsonc"]
                .iter()
                .any(|p| workspace.root.join(p).is_file()),
            "Turbo workspace '{}' must contain turbo.json or turbo.jsonc",
            workspace.name
        );
        workspace.turbo = true;
        Ok(workspace)
    }
}

impl<'a> Workspace<'a> {
    fn new(builder: &'a ResourceBuilder, name: String, root: &Path) -> Result<Self> {
        ensure!(
            crate::builder::valid_name(&name),
            "invalid workspace name '{name}'"
        );
        ensure!(
            !root.as_os_str().is_empty(),
            "empty workspace root for '{name}'"
        );
        let root = crate::host_path(root)?
            .canonicalize()
            .with_context(|| format!("resolve workspace '{name}' at {}", root.display()))?;
        ensure!(
            root.join("package.json").is_file(),
            "workspace '{name}' needs a package.json at {}",
            root.display()
        );
        Ok(Self {
            builder,
            name,
            root,
            manager: std::sync::OnceLock::new(),
            install: false,
            executable: None,
            #[cfg(feature = "turbo")]
            turbo: false,
        })
    }

    /// Override detection from package.json's packageManager field, then
    /// workspace files and lockfiles. With no hints the default is npm.
    pub fn package_manager(mut self, manager: PackageManager) -> Self {
        self.manager = manager.into();
        self
    }

    /// Opt into a shared install before startup. The Host checks the workspace
    /// once for all registered apps. Declaration, validation and publishing are offline.
    pub fn install(mut self) -> Self {
        self.install = true;
        self
    }

    /// Override the application runner (Turbo or the package script runner).
    /// The installer still uses the selected package manager on PATH.
    pub fn executable(mut self, path: impl Into<PathBuf>) -> Self {
        self.executable = Some(path.into());
        self
    }

    /// Run the selected package's `dev` task.
    pub fn add_app(
        &self,
        name: impl Into<String>,
        package: impl Into<String>,
    ) -> Result<Resource<'a, Process>> {
        self.add_task(name, package, "dev")
    }

    /// Run another script, such as `start`. Use `.run_to_completion()` for a finite task.
    pub fn add_task(
        &self,
        name: impl Into<String>,
        package: impl Into<String>,
        task: impl Into<String>,
    ) -> Result<Resource<'a, Process>> {
        let name = name.into();
        let package = package.into();
        let task = task.into();
        ensure!(
            crate::builder::valid_name(&name),
            "invalid app name '{name}'"
        );
        ensure!(
            !package.trim().is_empty() && !package.starts_with('-') && !package.contains('\0'),
            "invalid package for app '{name}'"
        );
        ensure!(
            !task.trim().is_empty() && !task.starts_with('-') && !task.contains('\0'),
            "invalid task for app '{name}'"
        );
        let manager = if let Some(manager) = self.manager.get() {
            *manager
        } else {
            let detected = PackageManager::detect(&self.root)
                .with_context(|| format!("detect package manager for workspace '{}'", self.name))?;
            *self.manager.get_or_init(|| detected)
        };
        // A failed command declaration must never schedule an install. Recheck
        // when committing the plan in case another thread added a workspace.
        self.builder
            .draft()
            .workspaces
            .check_manager(&self.root, manager)?;
        let resource = self.register_process(name, package, task, manager)?;
        let mut draft = self.builder.draft();
        draft.workspaces.check_manager(&self.root, manager)?;
        let plan = draft
            .workspaces
            .roots
            .entry(self.root.clone())
            .or_insert(Plan {
                manager,
                install: false,
            });
        plan.install |= self.install;
        Ok(resource)
    }

    fn register_process(
        &self,
        name: String,
        package: String,
        task: String,
        manager: PackageManager,
    ) -> Result<Resource<'a, Process>> {
        #[cfg(feature = "turbo")]
        if self.turbo {
            let mut ws = crate::TurboWorkspace::new(&self.root).filter(package);
            if let Some(path) = &self.executable {
                ws = ws.executable(path);
            }
            return self.builder.add_turbo_task(name, ws, task);
        }
        match manager {
            #[cfg(feature = "pnpm")]
            PackageManager::Pnpm => {
                let mut ws = crate::PnpmWorkspace::new(&self.root).filter(package);
                if let Some(path) = &self.executable {
                    ws = ws.executable(path);
                }
                self.builder.add_pnpm_script(name, ws, task)
            }
            #[cfg(feature = "yarn")]
            PackageManager::Yarn => {
                let mut ws = crate::YarnWorkspace::new(&self.root).package(package);
                if let Some(path) = &self.executable {
                    ws = ws.executable(path);
                }
                self.builder.add_yarn_script(name, ws, task)
            }
            #[cfg(feature = "bun")]
            PackageManager::Bun => {
                let mut ws = crate::BunWorkspace::new(&self.root).filter(package);
                if let Some(path) = &self.executable {
                    ws = ws.executable(path);
                }
                self.builder.add_bun_script(name, ws, task)
            }
            #[cfg(feature = "javascript")]
            PackageManager::Npm => {
                let program = self
                    .executable
                    .clone()
                    .unwrap_or_else(|| manager.executable().into());
                ensure!(
                    !program.as_os_str().is_empty(),
                    "empty npm executable for '{name}'"
                );
                Ok(self
                    .builder
                    .add_process(name, program)
                    .debug_language("javascript")
                    .env_style(crate::EnvStyle::Portable)
                    .cwd(&self.root)
                    .arg(format!("--workspace={package}"))
                    .arg("run")
                    .arg(task)
                    .arg("--")
                    .local_launcher())
            }
            #[cfg(not(all(
                feature = "pnpm",
                feature = "yarn",
                feature = "bun",
                feature = "javascript"
            )))]
            other => bail!(
                "enable the '{}' feature to run {other:?} scripts",
                if other == PackageManager::Npm {
                    "javascript"
                } else {
                    other.executable().trim_end_matches(".exe")
                }
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PackageManager::*;
    use super::*;
    use std::fs;

    fn project() -> Result<tempfile::TempDir> {
        let root = tempfile::tempdir()?;
        fs::write(root.path().join("package.json"), "{}")?;
        Ok(root)
    }

    #[test]
    fn manifest_wins_over_markers_and_ambiguous_markers_require_a_choice() -> Result<()> {
        let dir = project()?;
        let root = dir.path();
        assert_eq!(PackageManager::detect(root)?, Npm);
        for (file, manager) in [
            ("pnpm-workspace.yaml", Pnpm),
            ("pnpm-lock.yaml", Pnpm),
            ("yarn.lock", Yarn),
            ("bun.lock", Bun),
            ("bun.lockb", Bun),
            ("package-lock.json", Npm),
            ("npm-shrinkwrap.json", Npm),
        ] {
            fs::write(root.join(file), "")?;
            assert_eq!(PackageManager::detect(root)?, manager);
            fs::remove_file(root.join(file))?;
        }
        fs::write(root.join("pnpm-lock.yaml"), "")?;
        fs::write(root.join("yarn.lock"), "")?;
        assert!(PackageManager::detect(root).is_err());
        for (value, manager) in [
            ("pnpm@12.18.0+sha512.abc", Pnpm),
            ("npm@11", Npm),
            ("yarn@4.1.0", Yarn),
            ("bun@1.3", Bun),
        ] {
            fs::write(
                root.join("package.json"),
                format!(r#"{{"packageManager":"{value}"}}"#),
            )?;
            assert_eq!(PackageManager::detect(root)?, manager);
        }
        for invalid in [
            "{",
            "[]",
            r#"{"packageManager":"unsupported@1"}"#,
            r#"{"packageManager":true}"#,
        ] {
            fs::write(root.join("package.json"), invalid)?;
            assert!(PackageManager::detect(root).is_err());
        }
        Ok(())
    }

    #[cfg(feature = "turbo")]
    #[test]
    fn canonical_root_shares_one_plan_and_each_app_gets_its_own_process() -> Result<()> {
        let dir = project()?;
        let root = dir.path();
        fs::write(root.join("turbo.jsonc"), "{}")?;
        fs::write(root.join("package.json"), r#"{"packageManager":"pnpm@12"}"#)?;
        fs::create_dir(root.join("apps"))?;
        let host = crate::Host::new();
        let frontend = host.add_turbo_workspace("frontend", root)?;
        let api = frontend.add_app("api", "@demo/api")?.http_endpoint("PORT");
        let other = host
            .add_turbo_workspace("ui", root.join("apps/.."))?
            .install()
            .package_manager(Pnpm);
        other
            .add_task("web", "@demo/web", "serve")?
            .reference(api)
            .wait(api);
        assert!(host
            .add_turbo_workspace("wrong", root)?
            .package_manager(Yarn)
            .add_app("admin", "admin")
            .is_err());
        host.add_turbo_build("assets", root, "build")?;
        let draft = host.draft();
        assert_eq!(draft.workspaces.roots.len(), 1);
        let plan = &draft.workspaces.roots[&root.canonicalize()?];
        assert!(plan.install);
        assert_eq!(plan.manager, Pnpm);
        assert_eq!(draft.debug_languages.len(), 2);
        for app in ["api", "web"] {
            assert_eq!(draft.debug_languages[app], "javascript");
        }
        drop(draft);
        let app = host.build()?;
        let resources = &app.model().resources;
        assert_eq!(resources.len(), 3);
        for (spec, task, filter) in [
            (&resources[0], "dev", "--filter=@demo/api"),
            (&resources[1], "serve", "--filter=@demo/web"),
        ] {
            let crate::ResourceKindSpec::Process { args, cwd, .. } = &spec.kind else {
                panic!("expected process")
            };
            assert_eq!(cwd.as_ref(), Some(&root.canonicalize()?));
            assert_eq!(
                args,
                &[
                    "run",
                    task,
                    "--ui=stream",
                    "--log-order=stream",
                    filter,
                    "--"
                ]
            );
            assert_eq!(
                spec.env["pnpm_config_verify_deps_before_run"],
                "false".into()
            );
        }
        assert_eq!(resources[1].wait_for_ready, ["api".into()]);
        assert!(!root.join("node_modules").exists());
        Ok(())
    }

    #[cfg(feature = "turbo")]
    #[test]
    fn failed_declarations_do_not_schedule_an_install() -> Result<()> {
        let dir = project()?;
        let host = ResourceBuilder::new();
        assert!(host.add_turbo_workspace("frontend", dir.path()).is_err());
        fs::write(dir.path().join("turbo.json"), "{}")?;
        let ws = host.add_turbo_workspace("frontend", dir.path())?.install();
        assert!(ws.add_task("worker", "jobs", "--help").is_err());
        assert!(ws.add_app("web", " ").is_err());
        assert!(ws.executable("").add_app("web", "@demo/web").is_err());
        assert!(host.draft().workspaces.roots.is_empty());
        assert!(host.model().resources.is_empty());
        Ok(())
    }

    #[cfg(feature = "pnpm")]
    #[test]
    fn explicit_manager_overrides_manifest_and_manual_install_is_the_default() -> Result<()> {
        let dir = project()?;
        let host = ResourceBuilder::new();
        fs::write(
            dir.path().join("package.json"),
            r#"{"packageManager":"yarn@4"}"#,
        )?;
        fs::write(dir.path().join("pnpm-workspace.yaml"), "packages: []")?;
        let ws = host
            .add_workspace("frontend", dir.path())?
            .package_manager(Pnpm);
        ws.add_app("web", "@acme/web")?;
        host.add_pnpm_workspace("jobs", dir.path())?
            .add_task("worker", "worker", "start")?;
        let draft = host.draft();
        let plan = &draft.workspaces.roots[&dir.path().canonicalize()?];
        assert!(!plan.install);
        assert_eq!(plan.manager, Pnpm);
        let crate::ResourceKindSpec::Process { args, .. } = &draft.model.resources[0].kind else {
            panic!("expected process")
        };
        assert_eq!(
            args,
            &["--filter=@acme/web", "--fail-if-no-match", "run", "dev"]
        );
        Ok(())
    }
}

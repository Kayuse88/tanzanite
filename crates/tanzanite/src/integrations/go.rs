//! Compile a Go main package once, then let DCP own the executable and replicas.
use std::path::PathBuf;
use std::process::Stdio;

use anyhow::{ensure, Context, Result};
use tokio::process::Command;

use crate::{EnvStyle, Process, Resource, ResourceBuilder};

/// A Go project and the main package to build. Paths start at the Host directory.
///
/// A directory selects its current package. Supply a relative package such as
/// `./cmd/api` for a multi-command module, or pass a single `.go` file directly.
/// The service starts in the project directory unless overridden with `.cwd()`.
#[derive(Clone, Debug)]
pub struct GoApp {
    directory: PathBuf,
    package: Option<String>,
    executable: PathBuf,
}

impl GoApp {
    pub fn new(project: impl Into<PathBuf>) -> Self {
        Self {
            directory: project.into(),
            package: None,
            executable: if cfg!(windows) { "go.exe" } else { "go" }.into(),
        }
    }

    /// Select one main package relative to the build directory.
    pub fn package(mut self, package: impl Into<String>) -> Self {
        self.package = Some(package.into());
        self
    }

    /// Select the Go toolchain by name on PATH or by path relative to the project.
    pub fn executable(mut self, executable: impl Into<PathBuf>) -> Self {
        self.executable = executable.into();
        self
    }

    fn resolve(mut self) -> Result<Self> {
        ensure!(
            !self.directory.as_os_str().is_empty(),
            "empty Go project path"
        );
        let path = crate::host_path(&self.directory)?;
        self.directory = if path.is_dir() {
            path
        } else {
            ensure!(path.is_file(), "missing Go project {}", path.display());
            if path.extension().is_some_and(|ext| ext == "go") {
                ensure!(
                    self.package.is_none(),
                    "choose a Go source file or a package, not both"
                );
                let file = path
                    .file_name()
                    .and_then(|f| f.to_str())
                    .context("Go source file must be UTF-8")?;
                self.package = Some(format!("./{file}"));
            } else {
                ensure!(
                    path.ends_with("go.mod") || path.ends_with("go.work"),
                    "expected a directory, go.mod, go.work or .go source file"
                );
            }
            path.parent()
                .context("missing Go project directory")?
                .to_owned()
        };
        let package = self.package.as_deref().unwrap_or(".");
        ensure!(
            !package.trim().is_empty() && !package.starts_with('-') && !package.contains('\0'),
            "invalid Go package {package:?}"
        );
        ensure!(
            !self.executable.as_os_str().is_empty(),
            "empty Go executable"
        );
        if self.executable.components().count() > 1 {
            self.executable = self.directory.join(self.executable);
        }
        Ok(self)
    }

    pub(crate) async fn build(
        self,
        output: PathBuf,
        debug: bool,
        parameters: &crate::host::Parameters,
    ) -> Result<PathBuf> {
        let package = self.package.as_deref().unwrap_or(".");
        // With a directory as -o, Go only writes commands. In particular a
        // library must never be launched as if its archive were an executable.
        std::fs::create_dir_all(&output)?;
        let mut command = Command::new(&self.executable);
        parameters.remove_sources(&mut command);
        command
            .current_dir(&self.directory)
            .env_remove("TANZANITE_DEBUG_SESSION")
            .env_remove("TANZANITE_DEBUG_LANGUAGES")
            .env_remove("TANZANITE_DLV_PATH")
            .env_remove("DCP_SECURE_TOKEN")
            .env_remove("DCP_LOG_SOCKET")
            .arg("build")
            .arg("-o")
            .arg(&output)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        if debug {
            command.arg("-gcflags=all=-N -l");
        }
        let result = command.arg(package).output().await.with_context(|| {
            format!(
                "start Go compiler '{}', check the Go SDK installation",
                self.executable.display()
            )
        })?;
        ensure!(
            result.status.success(),
            "go build {package} in {} failed ({}): {}",
            self.directory.display(),
            result.status,
            String::from_utf8_lossy(&result.stderr).trim()
        );
        let mut entries = std::fs::read_dir(&output)?;
        let file = entries.next().transpose()?.with_context(|| {
            format!("Go package '{package}' produced no executable, select a main package")
        })?;
        ensure!(
            file.file_type()?.is_file() && entries.next().is_none(),
            "Go package '{package}' must produce one executable"
        );
        Ok(file.path())
    }
}

impl<P: Into<PathBuf>> From<P> for GoApp {
    fn from(project: P) -> Self {
        Self::new(project)
    }
}

impl ResourceBuilder {
    /// Build a Go service at local startup. A restart reuses the binary for this Host run.
    ///
    /// ```no_run
    /// use tanzanite::{GoApp, Host};
    /// # fn main() -> anyhow::Result<()> {
    /// let host = Host::new();
    /// let api = host.add_go_app("api", "../api")?.http_endpoint("PORT");
    /// host.add_go_app("worker", GoApp::new("../jobs").package("./cmd/worker"))?
    ///     .reference(api)
    ///     .wait_tcp(api.get_endpoint("http"));
    /// # Ok(())
    /// # }
    /// ```
    pub fn add_go_app(
        &self,
        name: impl Into<String>,
        app: impl Into<GoApp>,
    ) -> Result<Resource<'_, Process>> {
        let name = name.into();
        ensure!(
            crate::builder::valid_name(&name),
            "invalid Go resource name '{name}'"
        );
        let app = app
            .into()
            .resolve()
            .with_context(|| format!("configure Go app '{name}'"))?;
        let process = self
            .add_process(&name, &app.executable)
            .cwd(&app.directory)
            .debug_language("go")
            .env_style(EnvStyle::Portable);
        self.draft().go_apps.insert(name, app);
        Ok(process)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Host, ResourceKindSpec};
    use std::fs;

    #[test]
    fn declarations_need_no_toolchain_and_keep_build_options_out_of_argv() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        fs::write(root.join("go.mod"), "module example.com/fixture")?;
        let host = Host::new();
        let api = host.add_process("api", "service").http_endpoint("PORT");
        let project = GoApp::new(root.join("go.mod"))
            .executable("tools/custom-go")
            .package("./cmd/web");
        host.add_go_app("web", project)?
            .arg("two words")
            .reference(api)
            .http_endpoint("PORT");
        {
            let draft = host.draft();
            assert_eq!(draft.debug_languages["web"], "go");
            assert_eq!(draft.go_apps["web"].package.as_deref(), Some("./cmd/web"));
        }
        let app = host.build()?;
        let web = &app.model().resources[1];
        let ResourceKindSpec::Process { program, args, cwd } = &web.kind else {
            panic!("expected process")
        };
        assert_eq!(program, &root.join("tools/custom-go"));
        assert_eq!(args, &["two words"]);
        assert_eq!(cwd.as_deref(), Some(root));
        assert_eq!(web.env_style, EnvStyle::Portable);
        assert_eq!(web.references[0].resource, "api");
        Ok(())
    }

    #[test]
    fn accepts_a_source_file_or_a_workspace_package() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        for file in ["go.work", "my service.go"] {
            fs::write(root.join(file), "")?;
        }
        let app = GoApp::new(root.join("my service.go")).resolve()?;
        assert_eq!(app.directory, root);
        assert_eq!(app.package.as_deref(), Some("./my service.go"));
        let app = GoApp::new(root.join("go.work"))
            .package("./api")
            .resolve()?;
        assert_eq!(app.directory, root);
        assert_eq!(app.package.as_deref(), Some("./api"));
        Ok(())
    }

    #[test]
    fn invalid_declarations_do_not_register_partial_resources() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        fs::write(root.join("main.go"), "")?;
        fs::write(root.join("go.sum"), "")?;
        let host = Host::new();
        assert!(host.add_go_app("../invalid", root).is_err());
        for project in [
            GoApp::new(""),
            GoApp::new(root.join("missing")),
            GoApp::new(root.join("go.sum")),
            GoApp::new(root.join("main.go")).package("./cmd"),
            GoApp::new(root).executable(""),
            GoApp::new(root).package(" "),
            GoApp::new(root).package("-o"),
            GoApp::new(root).package("app\0"),
        ] {
            assert!(host.add_go_app("api", project).is_err());
        }
        let draft = host.draft();
        assert!(draft.model.resources.is_empty());
        assert!(draft.go_apps.is_empty());
        assert!(draft.debug_languages.is_empty());
        Ok(())
    }
}

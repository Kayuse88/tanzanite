//! Declare local processes and containers, then run them with Rust or Microsoft DCP.
//!
//! ```no_run
//! use tanzanite::Host;
//!
//! # async fn example() -> anyhow::Result<()> {
//! let host = Host::new();
//! host.add_process("check", "rustc").arg("--version").run_to_completion();
//! host.run().await
//! # }
//! ```

mod backend;
mod certificates;
mod compose;
mod control;
mod dashboard;
mod dcp;
mod debug;
mod discovery;
mod environment;
mod health;
mod input;
mod observe;
mod parameters;
mod redaction;
mod running;
mod runtime;
mod telemetry;
pub(crate) use parameters::Parameters;
pub use running::RunningApplication;

use std::collections::BTreeMap;
use std::fmt;
use std::ops::{Deref, DerefMut};

use crate::{AppModel, ProcessPreparation, ResourceBuilder, Runtime};
use anyhow::Result;

/// Declare local resources and their dependencies before building an application.
///
/// Resource methods and enabled integrations are available directly on the Host
/// through its [`ResourceBuilder`].
#[derive(Default)]
pub struct Host {
    builder: ResourceBuilder,
    runtime: Runtime,
}

impl Host {
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the default runtime before adding resources. The default is
    /// [`Runtime::Microsoft`]. Override it at launch with `TANZANITE_RUNTIME`
    /// or `tanzanite run --runtime rust`.
    ///
    /// ```
    /// use tanzanite::{Host, Runtime};
    /// let host = Host::new().runtime(Runtime::Rust);
    /// host.add_process("check", "rustc").arg("--version").run_to_completion();
    /// let app = host.build()?;
    /// # Ok::<(), anyhow::Error>(())
    /// ```
    #[must_use]
    pub fn runtime(mut self, runtime: Runtime) -> Self {
        self.runtime = runtime;
        self
    }

    /// Validate the declarations and transfer ownership to an [`Application`].
    /// This works without an async runtime. Project builds, address allocation
    /// and runtime startup are deferred until [`Application::run`] or [`Application::start`].
    ///
    /// ```
    /// use tanzanite::Host;
    ///
    /// let host = Host::new();
    /// let api = host.add_process("api", "./api").http_endpoint("PORT");
    /// host.add_process("web", "./web").reference(api).wait(api);
    /// let app = host.build()?;
    /// assert_eq!(app.model().resources.len(), 2);
    /// # Ok::<(), anyhow::Error>(())
    /// ```
    ///
    /// Building consumes the Host. Finish configuring all handles first.
    ///
    /// ```compile_fail,E0505
    /// use tanzanite::Host;
    ///
    /// let host = Host::new();
    /// let api = host.add_process("api", "./api");
    /// let app = host.build().unwrap();
    /// api.http_endpoint("PORT"); // The handle still borrows the consumed Host.
    /// ```
    pub fn build(self) -> Result<Application> {
        self.validate()?;
        let draft = self.builder.into_draft();
        Ok(Application {
            runtime: self.runtime,
            model: draft.model,
            preparations: draft.preparations,
            #[cfg(feature = "go")]
            go_apps: draft.go_apps,
            #[cfg(any(
                feature = "turbo",
                feature = "pnpm",
                feature = "javascript",
                feature = "bun",
                feature = "yarn"
            ))]
            workspaces: draft.workspaces,
            debug_languages: draft.debug_languages,
            publish_args: draft.publish_args,
        })
    }

    /// Build and run the application in one step, equivalent to `host.build()?.run().await`.
    pub async fn run(self) -> Result<()> {
        self.build()?.run().await
    }
}

impl Deref for Host {
    type Target = ResourceBuilder;

    fn deref(&self) -> &Self::Target {
        &self.builder
    }
}

impl DerefMut for Host {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.builder
    }
}

/// A validated application, ready to run once. Created by [`Host::build`].
pub struct Application {
    runtime: Runtime,
    model: AppModel,
    preparations: BTreeMap<String, ProcessPreparation>,
    #[cfg(feature = "go")]
    go_apps: BTreeMap<String, crate::GoApp>,
    #[cfg(any(
        feature = "turbo",
        feature = "pnpm",
        feature = "javascript",
        feature = "bun",
        feature = "yarn"
    ))]
    workspaces: crate::integrations::workspace::Workspaces,
    debug_languages: BTreeMap<String, &'static str>,
    publish_args: BTreeMap<String, crate::builder::PublishArgs>,
}

impl Application {
    /// Borrow the validated declarations before runtime defaults and endpoint
    /// addresses are applied. Unlike [`ResourceBuilder::model`], this does not copy them.
    pub fn model(&self) -> &AppModel {
        &self.model
    }

    /// Resolve the selected runtime without starting it.
    pub fn runtime(&self) -> Result<Runtime> {
        Ok(Runtime::from_env()?.unwrap_or(self.runtime))
    }

    /// Prepare the registered projects and run the application.
    pub async fn run(self) -> Result<()> {
        if let Some(dir) = std::env::var_os("TANZANITE_PUBLISH_DIR") {
            return compose::from_cli(&self, std::path::Path::new(&dir)).await;
        }
        runtime::run(self).await
    }

    /// Write compose.yaml and a redacted .env.example without preparing
    /// executables, resolving credentials or contacting DCP.
    pub fn publish(&self, directory: impl AsRef<std::path::Path>) -> Result<std::path::PathBuf> {
        compose::publish(self, directory.as_ref())
    }
}

impl fmt::Debug for Application {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Resource arguments and environment values can contain credentials.
        f.debug_struct("Application")
            .field("runtime", &self.runtime)
            .field("resource_count", &self.model.resources.len())
            .field("preparation_count", &self.preparations.len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::bail;

    #[test]
    fn build_and_inspect_without_running_preparations() {
        let host = Host::new();
        let api = host
            .add_process_with("api", "input.manifest", async {
                panic!("preparation polled before run")
            })
            .http_endpoint("PORT");
        host.add_process("web", "web").reference(api).wait(api);
        let app = host.build().unwrap();
        let [api, web] = &app.model().resources[..] else {
            panic!("expected API and web")
        };
        assert_eq!(web.references[0].resource, api.name);
        assert_eq!(web.wait_for_ready[0].name, api.name);
        assert_eq!(api.endpoints[0].name, "http");
        drop(app);
    }

    #[test]
    fn build_rejects_an_unknown_dependency() {
        let host = Host::new();
        host.add_process("web", "web").reference("missing-api");
        let error = host.build().unwrap_err().to_string();
        assert!(error.contains("missing-api"), "{error}");
    }

    #[tokio::test]
    async fn invalid_model_never_polls_preparation() {
        let host = Host::new();
        host.add_process_with("duplicate", "input.manifest", async {
            panic!("invalid model began preparing an executable")
        });
        host.add_process("duplicate", "other");
        assert!(host
            .run()
            .await
            .unwrap_err()
            .to_string()
            .contains("duplicate resource"));
    }

    #[tokio::test]
    async fn failed_preparation_identifies_resource_and_preserves_cause() {
        let host = Host::new();
        host.add_process_with("worker", "input.manifest", async {
            bail!("compiler failed")
        });
        let app = host.build().unwrap();
        let error = app.run().await.unwrap_err();
        assert!(error.to_string().contains("preparing process 'worker'"));
        assert_eq!(error.root_cause().to_string(), "compiler failed");
    }
}

use tanzanite::{Host, PackageManager::Pnpm, PnpmWorkspace, TurboWorkspace};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let app = Host::new();
    if std::env::var_os("TANZANITE_TEST_INSTALL").is_some() {
        let scripts = app
            .add_workspace("scripts", "..")?
            .package_manager(Pnpm)
            .install();
        scripts
            .add_task("root", "fixture", "probe")?
            .run_to_completion();
        scripts
            .add_task("script", "@fixture/app", "probe")?
            .arg("direct")
            .run_to_completion();

        // Auto-detection and an explicit manager should share the same install.
        let turbo = app.add_turbo_workspace("frontend", "../.")?.install();
        #[cfg(windows)]
        let turbo = match std::env::var_os("TANZANITE_TEST_TURBO") {
            Some(path) => turbo.executable(path),
            None => turbo,
        };
        turbo
            .add_task("build", "@fixture/app", "build")?
            .run_to_completion();
        return Ok(app.run().await?);
    }

    let package = PnpmWorkspace::new("..").filter("@fixture/app");
    app.add_pnpm_script("script", package.clone(), "probe")?
        .arg("direct")
        .run_to_completion();
    app.add_pnpm_exec("exec", package, "node")?
        .arg("../../record.cjs")
        .arg("runs")
        .arg("exec")
        .run_to_completion();

    let mut turbo = TurboWorkspace::new("..").filter("@fixture/app");
    if let Some(executable) = std::env::var_os("TANZANITE_TEST_TURBO") {
        turbo = turbo.executable(executable);
    }
    app.add_turbo_build("build", turbo, "build")?;
    app.run().await?;
    Ok(())
}

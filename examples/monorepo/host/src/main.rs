use anyhow::Result;
use tanzanite::{Host, PnpmWorkspace, TurboWorkspace};

#[tokio::main]
async fn main() -> Result<()> {
    let host = Host::new();
    let frontend = host.add_turbo_workspace("frontend", "..")?.install();
    let web = TurboWorkspace::new("..").filter("@tanzanite/web");
    host.add_turbo_build("build-web", web, "build")?;

    let python = if cfg!(windows) {
        "python.exe"
    } else {
        "python3"
    };
    let api = host
        .add_pnpm_exec(
            "api",
            PnpmWorkspace::new("..").filter("@tanzanite/api"),
            python,
        )?
        .arg("server.py")
        .http_endpoint("PORT");
    frontend
        .add_app("web", "@tanzanite/web")?
        .http_endpoint("PORT")
        .reference(api)
        .wait_tcp(api.get_endpoint("http"));
    host.run().await
}

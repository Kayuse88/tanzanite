use std::{env, fs};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = tanzanite::Host::new();
    if env::var_os("TEST_RUST_BUILDER").is_some() {
        app = app.runtime(tanzanite::Runtime::Rust);
    }
    let worker =
        app.add_rust_app("worker", "worker/Cargo.toml")
            .command("report", |ctx| async move {
                fs::write("report.txt", ctx.status.state)?;
                Ok(())
            });
    if cfg!(unix) {
        worker.interactive();
    }
    app.run().await?;
    Ok(())
}

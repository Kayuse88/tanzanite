use anyhow::Result;
use tanzanite::Host;

#[tokio::main]
async fn main() -> Result<()> {
    let host = Host::new();
    host.add_rust_app("web", "web/Cargo.toml")
        .http_endpoint("PORT")
        .http_health_check("/health");
    host.run().await
}

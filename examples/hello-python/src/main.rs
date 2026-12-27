use anyhow::Result;
use tanzanite::Host;

#[tokio::main]
async fn main() -> Result<()> {
    let host = Host::new();
    host.add_python_app("web", "web", "server.py")?
        .http_endpoint("PORT");
    host.run().await
}

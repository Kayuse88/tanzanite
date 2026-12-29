//! Exercise logical MongoDB databases from the Host and a separate client container.
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use tanzanite::{testing::TestApp, HealthStatus, Host};
use tokio::time::{sleep, timeout};
use url::Url;

#[tokio::test]
#[ignore = "requires Docker or Podman and mongo:8.0"]
async fn mongodb_authenticates_and_round_trips_a_document() -> Result<()> {
    let host = Host::new();
    let orders = host.add_mongodb("mongo").add_database("orders");
    // Read the URI inside mongosh to keep credentials out of arguments and logs.
    host.add_container("client", "mongo:8.0")
        .reference(orders)
        .wait(orders)
        .entrypoint("sh")
        .args([
            "-c",
            r#"
if mongosh --quiet --norc --nodb --eval '
    const uri = process.env.MONGODB_URL;
    if (!uri || uri !== process.env.ORDERS_MONGODB_URL) quit(1);
    if (!uri.endsWith("@mongo.dev.internal:27017/orders?authSource=admin")) quit(1);
    const orders = connect(uri);
    if (orders.getName() !== "orders") quit(1);
    const items = orders.getCollection("items");
    items.insertOne({ _id: 42, state: "created" });
    if (items.findOne({ _id: 42 }).state !== "created") quit(1);
' >/dev/null 2>&1; then echo verified; else echo failed; fi
exec sleep 180
"#,
        ]);
    let app = TestApp::start(host).await?;
    let result = timeout(Duration::from_secs(45), verify(&app)).await;
    app.shutdown().await?;
    result.context("timed out waiting for MongoDB client")?
}

async fn verify(app: &TestApp) -> Result<()> {
    ensure!(app.status("mongo")?.health == Some(HealthStatus::Healthy));
    let endpoint = Url::parse(&app.endpoint("mongo", "mongodb")?)?;
    let base = app.connection_string("mongo")?;
    let uri = Url::parse(&base)?;
    ensure!(
        endpoint.scheme() == "mongodb"
            && uri.scheme() == endpoint.scheme()
            && uri.host() == endpoint.host()
            && uri.port() == endpoint.port()
            && uri.username() == "tanzanite"
            && uri.password().is_some_and(|p| !p.is_empty())
            && uri.path() == "/",
        "unexpected MongoDB server URI"
    );
    let orders = app.connection_string("orders")?;
    ensure!(
        orders == format!("{base}orders?authSource=admin")
            && orders == app.database_connection_string("mongo", "orders")?,
        "unexpected MongoDB database URI"
    );
    loop {
        let output = app.logs("client", "stdout").await?;
        ensure!(!output.contains("failed"), "MongoDB client failed");
        if output.contains("verified") {
            return Ok(());
        }
        sleep(Duration::from_millis(200)).await;
    }
}

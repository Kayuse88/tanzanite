//! Exercise RabbitMQ with the same generated credentials available to a local consumer.
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use percent_encoding::percent_decode_str;
use reqwest::{Method, StatusCode, Url};
use serde_json::{json, Value};
use tanzanite::{testing::TestApp, HealthStatus, Host};
use tokio::time::{sleep, timeout};

#[tokio::test]
#[ignore = "requires Docker or Podman and rabbitmq:4-management"]
async fn rabbitmq_routes_a_message_with_the_advertised_credentials() -> Result<()> {
    let host = Host::new();
    host.add_rabbitmq("broker").management_plugin();
    let app = TestApp::start(host).await?;
    let result = round_trip(&app).await;
    app.shutdown().await?;
    result
}

async fn round_trip(app: &TestApp) -> Result<()> {
    ensure!(app.status("broker")?.health == Some(HealthStatus::Healthy));
    let uri = Url::parse(&app.connection_string("broker")?)?;
    let endpoint = Url::parse(&app.endpoint("broker", "amqp")?)?;
    ensure!(
        uri.scheme() == "amqp"
            && uri.username() == "tanzanite"
            && uri.host() == endpoint.host()
            && uri.port() == endpoint.port()
            && uri.path() == "/%2F",
        "unexpected AMQP connection string"
    );
    let password =
        percent_decode_str(uri.password().context("missing AMQP password")?).decode_utf8()?;
    ensure!(!password.is_empty());
    let base = app.endpoint("broker", "management")?;
    let request = |method, path: &str| {
        app.client()
            .request(method, format!("{base}/api/{path}"))
            .basic_auth(uri.username(), Some(password.as_ref()))
    };

    // The management plugin can finish starting after AMQP is ready.
    timeout(Duration::from_secs(30), async {
        loop {
            let response = request(Method::PUT, "queues/%2F/orders")
                .json(&json!({"durable":true, "auto_delete":false, "arguments":{}}))
                .send()
                .await;
            match response {
                Ok(r) if r.status() == StatusCode::SERVICE_UNAVAILABLE => (),
                Ok(r) => return r.error_for_status(),
                Err(e) if e.is_connect() || e.is_request() => (),
                Err(e) => return Err(e),
            }
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .context("waiting for RabbitMQ management API")??;

    let published: Value = request(Method::POST, "exchanges/%2F/amq.default/publish")
        .json(&json!({
            "properties":{}, "routing_key":"orders",
            "payload":"order-created", "payload_encoding":"string"
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    ensure!(published["routed"] == true);
    let received: Value = request(Method::POST, "queues/%2F/orders/get")
        .json(&json!({"count":1, "ackmode":"ack_requeue_false", "encoding":"auto"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    ensure!(received[0]["payload"] == "order-created");
    Ok(())
}

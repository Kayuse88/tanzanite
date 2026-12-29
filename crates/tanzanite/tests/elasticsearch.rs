//! Verify authentication, indexing and search through the published HTTP endpoint.
use anyhow::{ensure, Context, Result};
use percent_encoding::percent_decode_str;
use reqwest::{Method, StatusCode, Url};
use serde_json::{json, Value};
use tanzanite::{testing::TestApp, HealthStatus, Host};

#[tokio::test]
#[ignore = "requires Docker or Podman and docker.elastic.co/elasticsearch/elasticsearch:9.6.0"]
async fn elasticsearch_authenticates_and_searches_a_document() -> Result<()> {
    let host = Host::new();
    host.add_elasticsearch("search");
    let app = TestApp::start(host).await?;
    let result = index_and_search(&app).await;
    app.shutdown().await?;
    result
}

async fn index_and_search(app: &TestApp) -> Result<()> {
    ensure!(app.status("search")?.health == Some(HealthStatus::Healthy));
    let uri = Url::parse(&app.connection_string("search")?)?;
    let endpoint = Url::parse(&app.endpoint("search", "http")?)?;
    ensure!(
        uri.scheme() == "http"
            && uri.host() == endpoint.host()
            && uri.port() == endpoint.port()
            && uri.username() == "elastic"
            && endpoint.username().is_empty()
            && endpoint.password().is_none(),
        "unexpected Elasticsearch connection string"
    );
    let password = percent_decode_str(uri.password().context("missing Elasticsearch password")?)
        .decode_utf8()?;
    let client = app.client();
    ensure!(client.get(endpoint.clone()).send().await?.status() == StatusCode::UNAUTHORIZED);
    let request = |method, path| -> Result<_> {
        Ok(client
            .request(method, endpoint.join(path)?)
            .basic_auth(uri.username(), Some(password.as_ref())))
    };
    request(Method::PUT, "orders/_doc/42?refresh=true")?
        .json(&json!({"product":"tanzanite"}))
        .send()
        .await?
        .error_for_status()?;
    let documents: Value = request(Method::POST, "orders/_search")?
        .json(&json!({"query":{"match":{"product":"tanzanite"}}}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    ensure!(documents["hits"]["hits"][0]["_id"] == "42");
    Ok(())
}

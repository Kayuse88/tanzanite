//! Connect through the published endpoint using a local consumer's Valkey URI.
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use percent_encoding::percent_decode_str;
use tanzanite::{testing::TestApp, HealthStatus, Host};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    time::timeout,
};
use url::Url;

#[tokio::test]
#[ignore = "requires Docker or Podman and valkey/valkey:8.1"]
async fn valkey_authenticates_and_round_trips_a_value() -> Result<()> {
    let host = Host::new();
    let password = host
        .add_secret("valkey-test-password")
        .default("fixture-P@ss:word/42");
    host.add_valkey_password("cache", password);
    let app = TestApp::start(host).await?;
    let result = timeout(Duration::from_secs(15), round_trip(&app)).await;
    app.shutdown().await?;
    result.context("timed out waiting for Valkey")?
}

async fn round_trip(app: &TestApp) -> Result<()> {
    ensure!(app.status("cache")?.health == Some(HealthStatus::Healthy));
    let uri = Url::parse(&app.connection_string("cache")?)?;
    let endpoint = Url::parse(&app.endpoint("cache", "valkey")?)?;
    ensure!(
        uri.scheme() == "redis"
            && uri.scheme() == endpoint.scheme()
            && uri.host() == endpoint.host()
            && uri.port() == endpoint.port()
            && uri.username() == "default"
            && uri.path() == "/0",
        "unexpected Valkey URI"
    );
    let password =
        percent_decode_str(uri.password().context("missing Valkey password")?).decode_utf8()?;
    ensure!(!password.is_empty());
    let mut stream = TcpStream::connect((
        uri.host_str().context("missing Valkey host")?,
        uri.port().context("missing Valkey port")?,
    ))
    .await?;
    // Exercise RESP directly so the secret stays out of client arguments and logs.
    stream.write_all(b"*1\r\n$4\r\nPING\r\n").await?;
    let mut stream = BufReader::new(stream);
    let mut reply = String::new();
    stream.read_line(&mut reply).await?;
    ensure!(
        reply.starts_with("-NOAUTH "),
        "expected Valkey to require authentication"
    );
    let auth = format!(
        "*3\r\n$4\r\nAUTH\r\n$7\r\ndefault\r\n${}\r\n{password}\r\n",
        password.len()
    );
    stream.write_all(auth.as_bytes()).await?;
    stream
        .write_all(
            b"*3\r\n$3\r\nSET\r\n$4\r\nitem\r\n$5\r\nready\r\n*2\r\n$3\r\nGET\r\n$4\r\nitem\r\n",
        )
        .await?;
    const EXPECTED: &[u8] = b"+OK\r\n+OK\r\n$5\r\nready\r\n";
    let mut response = [0; EXPECTED.len()];
    stream.read_exact(&mut response).await?;
    ensure!(response == EXPECTED, "Valkey AUTH, SET or GET failed");
    Ok(())
}

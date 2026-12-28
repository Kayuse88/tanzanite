//! Check both addresses learned by Kafka clients after bootstrapping.
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use tanzanite::{testing::TestApp, HealthStatus, Host};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::{sleep, timeout},
};

#[tokio::test]
#[ignore = "requires Docker or Podman and apache/kafka:4.2.0"]
async fn kafka_advertises_reachable_listeners_and_round_trips_messages() -> Result<()> {
    let host = Host::new();
    let broker = host.add_kafka("events");
    // Use the clients bundled with the broker image, on a different container.
    host.add_container("client", "apache/kafka:4.2.0")
        .reference(broker).wait(broker)
        .entrypoint("/bin/bash")
        .args(["-c", r#"
(
    set -euo pipefail
    cd /opt/kafka/bin
    test "$KAFKA_BOOTSTRAP_SERVERS" = "events.dev.internal:19092"
    test "$EVENTS_KAFKA_BOOTSTRAP_SERVERS" = "$KAFKA_BOOTSTRAP_SERVERS"
    server="$KAFKA_BOOTSTRAP_SERVERS"
    ./kafka-topics.sh --bootstrap-server "$server" --create --topic orders --partitions 1 --replication-factor 1
    echo order-created | ./kafka-console-producer.sh --bootstrap-server "$server" --topic orders
    received=$(./kafka-console-consumer.sh --bootstrap-server "$server" --topic orders --from-beginning --max-messages 1 --timeout-ms 25000)
    test "$received" = "order-created"
)
if [ $? = 0 ]; then echo verified; else echo failed; fi
exec sleep 180
"#]);
    let app = TestApp::start(host).await?;
    let result = timeout(Duration::from_secs(85), verify(&app)).await;
    app.shutdown().await?;
    result.context("timed out waiting for Kafka client")?
}

async fn verify(app: &TestApp) -> Result<()> {
    ensure!(app.status("events")?.health == Some(HealthStatus::Healthy));
    let bootstrap = app.connection_string("events")?;
    ensure!(app.endpoint("events", "kafka")? == format!("kafka://{bootstrap}"));
    let mut conn = TcpStream::connect(&bootstrap).await?;
    // Metadata v4 returns a broker list with an address for subsequent requests.
    let request = b"\x00\x03\x00\x04\x00\x00\x00\x07\x00\x04test\x00\x00\x00\x00\x00";
    conn.write_u32(request.len() as u32).await?;
    conn.write_all(request).await?;
    let _length = conn.read_u32().await?;
    ensure!(conn.read_i32().await? == 7);
    let _throttle = conn.read_i32().await?;
    ensure!(conn.read_i32().await? == 1);
    let _id = conn.read_i32().await?;
    let mut host = vec![0; conn.read_u16().await? as usize];
    conn.read_exact(&mut host).await?;
    let advertised = format!("{}:{}", String::from_utf8(host)?, conn.read_u32().await?);
    ensure!(
        advertised == bootstrap,
        "broker advertised {advertised} instead of {bootstrap}"
    );
    loop {
        let output = app.logs("client", "stdout").await?;
        ensure!(
            !output.contains("failed"),
            "Kafka message test failed: {}",
            app.logs("client", "stderr").await?
        );
        if output.contains("verified") {
            return Ok(());
        }
        sleep(Duration::from_millis(500)).await;
    }
}

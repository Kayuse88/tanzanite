//! A single KRaft broker with separate host and container listeners.
use std::time::Duration;

use crate::{
    expr, ConnectionKind, Container, DataStore, EnvValue, HealthReport, Resource, ResourceBuilder,
};

/// Marker for the standalone Apache Kafka container.
pub enum Kafka {}

impl DataStore for Kafka {
    const DATA_DIRECTORY: &'static str = "/var/lib/kafka/data";
}

impl ResourceBuilder {
    /// Run a single-node Kafka broker for local development. References provide
    /// a bare bootstrap address, including the port, for the consumer's network.
    /// The broker uses plaintext listeners without authentication. Persist its
    /// data with `data_volume()` so each run can advertise its new host port.
    ///
    /// ```
    /// use tanzanite::ResourceBuilder;
    /// let app = ResourceBuilder::new();
    /// let events = app.add_kafka("events").data_volume();
    /// app.add_process("worker", "worker").reference(events).wait(events);
    /// app.validate().unwrap();
    /// ```
    pub fn add_kafka(&self, name: impl Into<String>) -> Resource<'_, Container<Kafka>> {
        let broker = self.add_container(name, "apache/kafka:4.2.0")
            .specialize::<Kafka>()
            .connection_kind(ConnectionKind::Kafka)
            .register_endpoint("kafka", 9092, Some(19092))
            .endpoint_scheme("kafka", "kafka")
            .env("KAFKA_NODE_ID", "1")
            .env("KAFKA_PROCESS_ROLES", "broker,controller")
            .env("KAFKA_CONTROLLER_QUORUM_VOTERS", "1@localhost:9093")
            .env("KAFKA_CONTROLLER_LISTENER_NAMES", "CONTROLLER")
            .env("KAFKA_INTER_BROKER_LISTENER_NAME", "INTERNAL")
            .env(
                "KAFKA_LISTENER_SECURITY_PROTOCOL_MAP",
                "HOST:PLAINTEXT,INTERNAL:PLAINTEXT,CONTROLLER:PLAINTEXT",
            )
            .env(
                "KAFKA_LISTENERS",
                "HOST://:9092,INTERNAL://:19092,CONTROLLER://:9093",
            )
            .env("KAFKA_LOG_DIRS", Kafka::DATA_DIRECTORY)
            .env("KAFKA_OFFSETS_TOPIC_REPLICATION_FACTOR", "1")
            .env("KAFKA_TRANSACTION_STATE_LOG_REPLICATION_FACTOR", "1")
            .env("KAFKA_TRANSACTION_STATE_LOG_MIN_ISR", "1")
            .env("KAFKA_SHARE_COORDINATOR_STATE_TOPIC_REPLICATION_FACTOR", "1")
            .env("KAFKA_SHARE_COORDINATOR_STATE_TOPIC_MIN_ISR", "1")
            .env("KAFKA_GROUP_INITIAL_REBALANCE_DELAY_MS", "0")
            .health_check("kafka", |ctx| async move {
                if matches!(probe(ctx.endpoints["kafka"]).await, Ok(true)) {
                    HealthReport::healthy()
                } else {
                    HealthReport::unhealthy("waiting for Kafka broker metadata")
                }
            })
            .health_interval(Duration::from_secs(10))
            .health_timeout(Duration::from_secs(8))
            .publish_health_check(
                "/opt/kafka/bin/kafka-broker-api-versions.sh --bootstrap-server 127.0.0.1:19092 >/dev/null",
            );
        let endpoint = broker.get_endpoint("kafka");
        // Kafka clients learn the next address from the broker. The listener
        // serving the initial connection selects which address is returned.
        broker.connection_string(endpoint.address()).env(
            "KAFKA_ADVERTISED_LISTENERS",
            expr!(
                "INTERNAL://",
                endpoint.address(),
                ",HOST://",
                EnvValue::PublishedAddress(endpoint)
            ),
        )
    }
}

// Kafka Metadata v4, client ID "tanzanite", no topics and no auto-creation.
// Wait for a registered broker, not just a listening socket or a ready controller.
async fn probe(address: std::net::SocketAddr) -> std::io::Result<bool> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    const REQUEST: &[u8] = b"\x00\x03\x00\x04\x00\x00\x00\x01\x00\x09tanzanite\x00\x00\x00\x00\x00";
    let mut stream = tokio::net::TcpStream::connect(address).await?;
    stream.write_u32(REQUEST.len() as u32).await?;
    stream.write_all(REQUEST).await?;
    let len = stream.read_u32().await?;
    if !(16..=65536).contains(&len) || stream.read_u32().await? != 1 {
        return Ok(false);
    }
    let _throttle_ms = stream.read_i32().await?;
    let count = stream.read_i32().await?;
    Ok(count == 1 && stream.read_i32().await? == 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ContainerLifetime;

    #[test]
    fn internal_listener_cannot_be_published_as_another_endpoint() {
        let host = ResourceBuilder::new();
        host.add_kafka("events").endpoint("other", 19092);
        assert!(host
            .validate()
            .unwrap_err()
            .to_string()
            .contains("internal listener"));
    }

    #[test]
    fn single_node_broker_requires_a_fresh_host_listener() {
        let host = ResourceBuilder::new();
        host.add_kafka("events").replicas(2);
        assert!(host
            .validate()
            .unwrap_err()
            .to_string()
            .contains("single instance"));

        let host = ResourceBuilder::new();
        host.add_kafka("events")
            .lifetime(ContainerLifetime::Persistent);
        assert!(host
            .validate()
            .unwrap_err()
            .to_string()
            .contains("data_volume()"));
    }
}

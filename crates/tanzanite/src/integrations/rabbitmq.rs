use std::time::Duration;

use crate::{
    expr, ConnectionKind, Container, DataStore, HealthReport, Parameter, Resource, ResourceBuilder,
};

/// Marker for a standalone RabbitMQ broker.
pub enum RabbitMq {}

impl DataStore for RabbitMq {
    const DATA_DIRECTORY: &'static str = "/var/lib/rabbitmq";
}

impl ResourceBuilder {
    /// Start RabbitMQ with user `tanzanite` and a generated or configured
    /// `<name>-password` secret. Consumers receive an AMQP URI for the `/` vhost.
    ///
    /// ```
    /// use tanzanite::ResourceBuilder;
    ///
    /// let host = ResourceBuilder::new();
    /// let broker = host.add_rabbitmq("queue").data_volume().management_plugin();
    /// host.add_process("worker", "worker").reference(broker).wait(broker);
    /// host.validate().unwrap();
    /// ```
    pub fn add_rabbitmq(&self, name: impl Into<String>) -> Resource<'_, Container<RabbitMq>> {
        let name = name.into();
        let password = self.add_secret(format!("{name}-password")).generate();
        self.add_rabbitmq_password(name, password)
    }

    /// Use a separately declared secret when RabbitMQ initializes its data directory.
    pub fn add_rabbitmq_password(
        &self,
        name: impl Into<String>,
        password: Parameter<'_>,
    ) -> Resource<'_, Container<RabbitMq>> {
        let broker = self
            .add_container(name, "rabbitmq:4-management")
            .specialize::<RabbitMq>()
            .connection_kind(ConnectionKind::RabbitMq)
            .endpoint("amqp", 5672)
            .endpoint_scheme("amqp", "amqp")
            .health_check("amqp", |ctx| async move {
                if matches!(probe(ctx.endpoints["amqp"]).await, Ok(true)) {
                    HealthReport::healthy()
                } else {
                    HealthReport::unhealthy("waiting for RabbitMQ AMQP handshake")
                }
            })
            .health_interval(Duration::from_secs(10))
            .health_timeout(Duration::from_secs(8))
            .publish_health_check("rabbitmq-diagnostics -q check_port_listener 5672")
            .data_password(password)
            // RabbitMQ keys its on-disk state by node name. The container
            // hostname can change when recreating a broker with the same volume.
            .env("RABBITMQ_NODENAME", "rabbit@localhost")
            .env("RABBITMQ_DEFAULT_USER", "tanzanite")
            .env("RABBITMQ_DEFAULT_PASS", password);
        broker.connection_string(expr!(
            "amqp://tanzanite:",
            password.url_encoded(),
            "@",
            broker.get_endpoint("amqp").address(),
            "/%2F"
        ))
    }
}

impl Resource<'_, Container<RabbitMq>> {
    /// Publish the broker's management UI and HTTP API on the `management` endpoint.
    /// References to the whole broker continue to export its AMQP URI.
    pub fn management_plugin(self) -> Self {
        self.endpoint("management", 15672)
            .endpoint_scheme("management", "http")
            .http_health_check_on("management", "/")
            .publish_health_check(
                "rabbitmq-diagnostics -q check_port_listener 5672 && rabbitmq-diagnostics -q check_port_listener 15672",
            )
    }
}

async fn probe(address: std::net::SocketAddr) -> std::io::Result<bool> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(address).await?;
    stream.write_all(b"AMQP\x00\x00\x09\x01").await?;
    // AMQP 0-9-1 connection.start is a method frame on channel zero
    // with class 10, method 10. Read a fixed prefix before authentication.
    let mut prefix = [0; 13];
    stream.read_exact(&mut prefix).await?;
    Ok(prefix[..3] == [1, 0, 0] && prefix[7..] == [0, 10, 0, 10, 0, 9])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EndpointTarget, EnvValue, ResourceKindSpec};

    #[test]
    fn generated_password_and_volume_belong_to_the_broker() -> anyhow::Result<()> {
        let host = ResourceBuilder::new();
        host.add_rabbitmq("queue").data_volume();
        host.validate()?;
        let model = host.model();
        let broker = &model.resources[0];
        assert_eq!(broker.endpoints.len(), 1);
        assert_eq!(broker.endpoints[0].target, EndpointTarget::Fixed(5672));
        assert_eq!(broker.endpoints[0].scheme(), "amqp");
        assert_eq!(broker.env["RABBITMQ_NODENAME"], "rabbit@localhost".into());
        assert_eq!(broker.env["RABBITMQ_DEFAULT_USER"], "tanzanite".into());
        assert_eq!(model.parameters[0].name, "queue-password");
        assert!(model.parameters[0].generate);
        let ResourceKindSpec::Container { options, .. } = &broker.kind else {
            panic!("expected a broker container")
        };
        assert_eq!(options.data_password.as_deref(), Some("queue-password"));
        assert_eq!(options.mounts[0].target, "/var/lib/rabbitmq");
        Ok(())
    }

    #[test]
    fn management_plugin_keeps_the_secret_and_amqp_connection_symbolic() -> anyhow::Result<()> {
        let host = ResourceBuilder::new();
        let password = host.add_secret("credential");
        let broker = host
            .add_rabbitmq_password("queue", password)
            .management_plugin();
        host.add_process("worker", "worker")
            .reference(broker)
            .env("BUS", broker)
            .reference(broker.get_endpoint("management"));
        host.validate()?;
        let model = host.model();
        let spec = &model.resources[0];
        assert_eq!(model.parameters.len(), 1);
        assert_eq!(spec.endpoints[1].target, EndpointTarget::Fixed(15672));
        assert_eq!(spec.endpoints[1].scheme(), "http");
        assert_eq!(
            spec.env["RABBITMQ_DEFAULT_PASS"],
            EnvValue::Parameter("credential".into())
        );
        let env = model.reference_env(&model.resources[1])?;
        let expected: EnvValue = expr!(
            "amqp://tanzanite:",
            EnvValue::UrlParameter("credential".into()),
            "@",
            broker.get_endpoint("amqp").address(),
            "/%2F"
        )
        .into();
        assert_eq!(env["BUS"], expected);
        assert_eq!(env["QUEUE_RABBITMQ_URL"], expected);
        assert_eq!(env["RABBITMQ_URL"], expected);
        assert_eq!(
            env["QUEUE_MANAGEMENT_URL"],
            broker.get_endpoint("management").url()
        );
        Ok(())
    }
}

use crate::{Container, DataStore, Parameter, Resource, ResourceBuilder};

/// Marker for the Redis container.
pub enum Redis {}

impl DataStore for Redis {
    const DATA_DIRECTORY: &'static str = "/data";
}

impl ResourceBuilder {
    /// Start Redis with a generated secret or the configured `<name>-password` input.
    ///
    /// ```
    /// use tanzanite::ResourceBuilder;
    ///
    /// let host = ResourceBuilder::new();
    /// let server = host.add_redis("redis").data_volume();
    /// host.add_process("api", "api").reference(server).wait(server);
    /// host.validate().unwrap();
    /// ```
    pub fn add_redis(&self, name: impl Into<String>) -> Resource<'_, Container<Redis>> {
        let name = name.into();
        let password = self.add_secret(format!("{name}-password")).generate();
        self.add_redis_password(name, password)
    }

    /// Use a separately declared secret for authentication.
    pub fn add_redis_password(
        &self,
        name: impl Into<String>,
        password: Parameter<'_>,
    ) -> Resource<'_, Container<Redis>> {
        let server = self
            .add_container(name, "redis:7")
            .specialize::<Redis>()
            .connection_kind(crate::ConnectionKind::Redis)
            .publish_health_check(
                r#"REDISCLI_AUTH="$REDIS_PASSWORD" redis-cli ping | grep -q PONG"#,
            )
            .env("REDIS_PASSWORD", password)
            // Only the variable name is stored in the model and engine command.
            // Pass the expanded value as one argument to the image's normal entrypoint.
            .args([
                "sh",
                "-ec",
                r#"exec docker-entrypoint.sh redis-server --requirepass "$REDIS_PASSWORD""#,
            ]);
        super::resp::configure(server, "redis", password)
    }
}

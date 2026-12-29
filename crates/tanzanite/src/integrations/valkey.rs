use crate::{ConnectionKind, Container, DataStore, Parameter, Resource, ResourceBuilder};

/// Marker for a standalone Valkey container.
pub enum Valkey {}

impl DataStore for Valkey {
    const DATA_DIRECTORY: &'static str = "/data";
}

impl ResourceBuilder {
    /// Start Valkey with a generated or configured `<name>-password` secret.
    /// References provide a Redis-compatible URI for the default user and database 0.
    ///
    /// ```
    /// use tanzanite::ResourceBuilder;
    ///
    /// let host = ResourceBuilder::new();
    /// let cache = host.add_valkey("cache").data_volume();
    /// host.add_process("api", "api").reference(cache).wait(cache);
    /// host.validate().unwrap();
    /// ```
    pub fn add_valkey(&self, name: impl Into<String>) -> Resource<'_, Container<Valkey>> {
        let name = name.into();
        let password = self.add_secret(format!("{name}-password")).generate();
        self.add_valkey_password(name, password)
    }

    /// Use a separately declared secret for authentication.
    pub fn add_valkey_password(
        &self,
        name: impl Into<String>,
        password: Parameter<'_>,
    ) -> Resource<'_, Container<Valkey>> {
        let server = self
            .add_container(name, "valkey/valkey:8.1")
            .specialize::<Valkey>()
            .connection_kind(ConnectionKind::Valkey)
            // The CLI in Valkey 8.1 still reads REDISCLI_AUTH.
            .publish_health_check(
                r#"REDISCLI_AUTH="$VALKEY_PASSWORD" valkey-cli ping | grep -q PONG"#,
            )
            .env("VALKEY_PASSWORD", password)
            // Keep credentials symbolic and use the image's normal privilege drop.
            .args([
                "sh",
                "-ec",
                r#"exec docker-entrypoint.sh valkey-server --requirepass "$VALKEY_PASSWORD""#,
            ]);
        super::resp::configure(server, "valkey", password)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{expr, EndpointTarget, EnvValue, ResourceKindSpec};

    #[test]
    fn generated_password_follows_the_valkey_volume() -> anyhow::Result<()> {
        let host = ResourceBuilder::new();
        host.add_valkey("cache").data_volume();
        host.validate()?;
        let model = host.model();
        let server = &model.resources[0];
        let ResourceKindSpec::Container { image, options } = &server.kind else {
            panic!("expected a Valkey container")
        };
        assert_eq!(image, "valkey/valkey:8.1");
        assert_eq!(server.endpoints[0].target, EndpointTarget::Fixed(6379));
        assert_eq!(server.endpoints[0].scheme(), "redis");
        assert_eq!(model.parameters[0].name, "cache-password");
        assert!(model.parameters[0].generate);
        assert_eq!(options.data_password.as_deref(), Some("cache-password"));
        assert_eq!(options.mounts[0].target, "/data");
        Ok(())
    }

    #[test]
    fn valkey_uses_an_encoded_secret_and_its_own_connection_keys() -> anyhow::Result<()> {
        let host = ResourceBuilder::new();
        let password = host.add_secret("credential");
        let cache = host.add_valkey_password("cache", password);
        host.add_process("api", "api")
            .reference(cache)
            .env("SESSION_STORE", cache)
            .wait(cache);
        host.validate()?;
        let model = host.model();
        assert_eq!(model.parameters.len(), 1);
        assert_eq!(
            model.resources[0].env["VALKEY_PASSWORD"],
            EnvValue::Parameter("credential".into())
        );
        let env = model.reference_env(&model.resources[1])?;
        let expected: EnvValue = expr!(
            "redis://default:",
            EnvValue::UrlParameter("credential".into()),
            "@",
            cache.get_endpoint("valkey").address(),
            "/0"
        )
        .into();
        assert_eq!(env["CACHE_VALKEY_URL"], expected);
        assert_eq!(env["VALKEY_URL"], expected);
        assert_eq!(env["SESSION_STORE"], expected);
        Ok(())
    }

    #[cfg(feature = "redis")]
    #[test]
    fn redis_and_valkey_do_not_compete_for_the_same_alias() -> anyhow::Result<()> {
        let host = ResourceBuilder::new();
        let valkey = host.add_valkey("sessions");
        let redis = host.add_redis("cache");
        host.add_process("api", "api")
            .reference(valkey)
            .reference(redis);
        host.validate()?;
        let model = host.model();
        let env = model.reference_env(&model.resources[2])?;
        assert_eq!(env["SESSIONS_VALKEY_URL"], env["VALKEY_URL"]);
        assert_eq!(env["CACHE_REDIS_URL"], env["REDIS_URL"]);
        assert_ne!(env["REDIS_URL"], env["VALKEY_URL"]);
        Ok(())
    }
}

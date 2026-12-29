use std::time::Duration;

use crate::{
    expr, ConnectionKind, Container, DataStore, DatabaseServer, HealthReport, Parameter, Resource,
    ResourceBuilder,
};

/// Marker for the standalone MongoDB container.
pub enum MongoDb {}

impl DataStore for MongoDb {
    const DATA_DIRECTORY: &'static str = "/data/db";
}

impl DatabaseServer for MongoDb {
    // The first database selects the context for optional initialization scripts.
    const DATABASE_ENV: &'static str = "MONGO_INITDB_DATABASE";

    fn create_database(_name: &str) -> String {
        // MongoDB creates each database on the first write.
        String::new()
    }
}

impl ResourceBuilder {
    /// Start MongoDB with user `tanzanite` and a generated or configured
    /// `<name>-password` secret. The root user authenticates against `admin`.
    ///
    /// The first `add_database` selects the default database for initialization
    /// scripts on a new volume. MongoDB creates databases on the first write.
    ///
    /// ```
    /// use tanzanite::ResourceBuilder;
    ///
    /// let host = ResourceBuilder::new();
    /// let mongo = host.add_mongodb("mongo").data_volume();
    /// let orders = mongo.add_database("orders");
    /// host.add_process("api", "api").reference(orders).wait(orders);
    /// host.validate().unwrap();
    /// ```
    pub fn add_mongodb(&self, name: impl Into<String>) -> Resource<'_, Container<MongoDb>> {
        let name = name.into();
        let password = self.add_secret(format!("{name}-password")).generate();
        self.add_mongodb_password(name, password)
    }

    /// Use a separately declared secret when MongoDB initializes its data directory.
    pub fn add_mongodb_password(
        &self,
        name: impl Into<String>,
        password: Parameter<'_>,
    ) -> Resource<'_, Container<MongoDb>> {
        let server = self
            .add_container(name, "mongo:8.0")
            .specialize::<MongoDb>()
            .connection_kind(ConnectionKind::MongoDb)
            .endpoint("mongodb", 27017)
            .endpoint_scheme("mongodb", "mongodb")
            .health_check("mongodb", |ctx| async move {
                if matches!(probe(ctx.endpoints["mongodb"]).await, Ok(true)) {
                    HealthReport::healthy()
                } else {
                    HealthReport::unhealthy("waiting for MongoDB ping")
                }
            })
            .health_interval(Duration::from_secs(10))
            .health_timeout(Duration::from_secs(8))
            // Avoid passing the loopback-only initialization server in a new container.
            .publish_health_check(
                r#"mongosh --quiet --norc --host "$HOSTNAME" --eval 'quit(db.adminCommand({ping:1}).ok === 1 ? 0 : 1)'"#,
            )
            .data_password(password)
            .env("MONGO_INITDB_ROOT_USERNAME", "tanzanite")
            .env("MONGO_INITDB_ROOT_PASSWORD", password);
        server.connection_string(expr!(
            "mongodb://tanzanite:",
            password.url_encoded(),
            "@",
            server.get_endpoint("mongodb").address(),
            "/"
        ))
    }
}

// A port forwarder can accept TCP before mongod is ready. Use the unauthenticated
// ping command, which also works before a client has negotiated compression.
async fn probe(address: std::net::SocketAddr) -> std::io::Result<bool> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    const OP_MSG: u32 = 2013;
    const REQUEST_ID: u32 = 1;
    // BSON fields and terminator for { ping: 1, $db: "admin" }.
    const FIELDS: &[u8] = b"\x10ping\0\x01\0\0\0\x02$db\0\x06\0\0\0admin\0\0";
    let bson_len = 4 + FIELDS.len() as u32;
    let mut message = Vec::new();
    // Standard header, no flags, a single body section (kind 0).
    for field in [21 + bson_len, REQUEST_ID, 0, OP_MSG, 0] {
        message.extend_from_slice(&field.to_le_bytes());
    }
    message.push(0);
    message.extend_from_slice(&bson_len.to_le_bytes());
    message.extend_from_slice(FIELDS);

    let mut stream = tokio::net::TcpStream::connect(address).await?;
    stream.write_all(&message).await?;
    // A standalone server replies with the BSON double { ok: 1.0 }.
    let mut reply = [0; 38];
    stream.read_exact(&mut reply).await?;
    Ok(reply[8..12] == REQUEST_ID.to_le_bytes()
        && reply[12..16] == OP_MSG.to_le_bytes()
        && reply[20] == 0
        && reply[25..29] == *b"\x01ok\0"
        && reply[29..37] == 1.0_f64.to_le_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EndpointTarget, EnvValue, ResourceKindSpec};

    #[test]
    fn generated_root_password_follows_the_data_volume() -> anyhow::Result<()> {
        let host = ResourceBuilder::new();
        host.add_mongodb("mongo").data_volume();
        host.validate()?;
        let model = host.model();
        let server = &model.resources[0];
        assert_eq!(server.endpoints[0].target, EndpointTarget::Fixed(27017));
        assert_eq!(server.endpoints[0].scheme(), "mongodb");
        assert_eq!(server.env["MONGO_INITDB_ROOT_USERNAME"], "tanzanite".into());
        assert!(!server.env.contains_key("MONGO_INITDB_DATABASE"));
        assert_eq!(model.parameters[0].name, "mongo-password");
        assert!(model.parameters[0].generate);
        let ResourceKindSpec::Container { options, .. } = &server.kind else {
            panic!("expected a MongoDB container")
        };
        assert_eq!(options.data_password.as_deref(), Some("mongo-password"));
        assert_eq!(options.mounts[0].target, "/data/db");
        Ok(())
    }

    #[test]
    fn logical_databases_share_admin_authentication_without_sql() -> anyhow::Result<()> {
        let host = ResourceBuilder::new();
        let password = host.add_secret("credential");
        let mongo = host.add_mongodb_password("mongo", password);
        let orders = mongo.add_database("orders");
        let audit = mongo.add_database("audit");
        host.add_process("api", "api")
            .reference(orders)
            .env("ARCHIVE", audit)
            .wait(orders);
        host.validate()?;
        let model = host.model();
        let server = &model.resources[0];
        let ResourceKindSpec::Container { options, .. } = &server.kind else {
            panic!("expected a MongoDB container")
        };
        assert_eq!(model.parameters.len(), 1);
        assert_eq!(server.env["MONGO_INITDB_DATABASE"], "orders".into());
        assert!(options.init_sql.is_empty());
        assert_eq!(
            server.env["MONGO_INITDB_ROOT_PASSWORD"],
            EnvValue::Parameter("credential".into())
        );
        let base = expr!(
            "mongodb://tanzanite:",
            EnvValue::UrlParameter("credential".into()),
            "@",
            mongo.get_endpoint("mongodb").address(),
            "/"
        );
        assert_eq!(server.connection_string, Some((&base).into()));
        let env = model.reference_env(&model.resources[1])?;
        for (key, db) in [("ORDERS_MONGODB_URL", "orders"), ("ARCHIVE", "audit")] {
            assert_eq!(env[key], expr!(&base, db, "?authSource=admin").into());
        }
        assert_eq!(env["MONGODB_URL"], env["ORDERS_MONGODB_URL"]);
        Ok(())
    }
}

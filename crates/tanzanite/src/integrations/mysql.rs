use crate::{expr, Container, DataStore, DatabaseServer, Parameter, Resource, ResourceBuilder};

/// Marker for the MySQL container.
pub enum MySql {}

impl DataStore for MySql {
    const DATA_DIRECTORY: &'static str = "/var/lib/mysql";
}

impl DatabaseServer for MySql {
    const DATABASE_ENV: &'static str = "MYSQL_DATABASE";
    fn create_database(name: &str) -> String {
        format!("CREATE DATABASE IF NOT EXISTS `{name}`;")
    }
}

impl ResourceBuilder {
    /// Start MySQL with a generated secret or the configured `<name>-password` input.
    ///
    /// ```
    /// use tanzanite::ResourceBuilder;
    ///
    /// let host = ResourceBuilder::new();
    /// let server = host.add_mysql("mysql").data_volume();
    /// let data = server.add_database("orders");
    /// host.add_process("api", "api").reference(data).wait(data);
    /// host.validate().unwrap();
    /// ```
    pub fn add_mysql(&self, name: impl Into<String>) -> Resource<'_, Container<MySql>> {
        let name = name.into();
        let password = self.add_secret(format!("{name}-password")).generate();
        self.add_mysql_password(name, password)
    }

    /// Use a separately declared secret for authentication.
    pub fn add_mysql_password(
        &self,
        name: impl Into<String>,
        password: Parameter<'_>,
    ) -> Resource<'_, Container<MySql>> {
        let server = self
            .add_container(name, "mysql:8.4")
            .specialize::<MySql>()
            .connection_kind(crate::ConnectionKind::Database)
            .endpoint("mysql", 3306)
            .endpoint_scheme("mysql", "mysql")
            .health_check("mysql", |ctx| async move {
                if matches!(probe(ctx.endpoints["mysql"]).await, Ok(true)) {
                    crate::HealthReport::healthy()
                } else {
                    crate::HealthReport::unhealthy("waiting for server handshake")
                }
            })
            .publish_health_check(r#"mysqladmin ping -h 127.0.0.1 --silent"#)
            .data_password(password)
            .env("MYSQL_ROOT_PASSWORD", password);
        server.connection_string(expr!(
            "mysql://root:",
            password.url_encoded(),
            "@",
            server.get_endpoint("mysql").address(),
            "/"
        ))
    }
}

// A port-forwarder can accept TCP before the image finishes initialization.
async fn probe(address: std::net::SocketAddr) -> std::io::Result<bool> {
    let mut stream = tokio::net::TcpStream::connect(address).await?;
    use tokio::io::AsyncReadExt;
    // Initial server greeting: length, sequence number, protocol version.
    let mut greeting = [0; 5];
    stream.read_exact(&mut greeting).await?;
    Ok(greeting[3] == 0 && greeting[4] == 10)
}

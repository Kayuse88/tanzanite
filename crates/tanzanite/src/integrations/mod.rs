#[cfg(feature = "bun")]
mod bun;
#[cfg(feature = "elasticsearch")]
mod elasticsearch;
#[cfg(feature = "go")]
mod go;
#[cfg(feature = "javascript")]
mod javascript;
#[cfg(feature = "kafka")]
mod kafka;
#[cfg(feature = "mongodb")]
mod mongodb;
#[cfg(feature = "mysql")]
mod mysql;
#[cfg(feature = "pnpm")]
mod pnpm;
#[cfg(feature = "postgres")]
mod postgres;
#[cfg(feature = "python")]
mod python;
#[cfg(feature = "rabbitmq")]
mod rabbitmq;
#[cfg(feature = "redis")]
mod redis;
#[cfg(any(feature = "redis", feature = "valkey"))]
mod resp;
#[cfg(feature = "rust")]
mod rust;
#[cfg(feature = "turbo")]
mod turbo;
#[cfg(feature = "valkey")]
mod valkey;
#[cfg(any(
    feature = "turbo",
    feature = "pnpm",
    feature = "javascript",
    feature = "bun",
    feature = "yarn"
))]
pub(crate) mod workspace;
#[cfg(feature = "yarn")]
mod yarn;

#[cfg(feature = "bun")]
pub use bun::BunWorkspace;
#[cfg(feature = "elasticsearch")]
pub use elasticsearch::Elasticsearch;
#[cfg(feature = "go")]
pub use go::GoApp;
#[cfg(feature = "kafka")]
pub use kafka::Kafka;
#[cfg(feature = "mongodb")]
pub use mongodb::MongoDb;
#[cfg(feature = "mysql")]
pub use mysql::MySql;
#[cfg(feature = "pnpm")]
pub use pnpm::PnpmWorkspace;
#[cfg(feature = "postgres")]
pub use postgres::Postgres;
#[cfg(feature = "python")]
pub use python::PythonProject;
#[cfg(feature = "rabbitmq")]
pub use rabbitmq::RabbitMq;
#[cfg(feature = "redis")]
pub use redis::Redis;
#[cfg(feature = "rust")]
pub use rust::RustApp;
#[cfg(feature = "turbo")]
pub use turbo::TurboWorkspace;
#[cfg(feature = "valkey")]
pub use valkey::Valkey;
#[cfg(any(
    feature = "turbo",
    feature = "pnpm",
    feature = "javascript",
    feature = "bun",
    feature = "yarn"
))]
pub use workspace::{PackageManager, Workspace};
#[cfg(feature = "yarn")]
pub use yarn::YarnWorkspace;

#[cfg(all(
    test,
    feature = "rust",
    feature = "javascript",
    feature = "python",
    feature = "redis",
    feature = "postgres"
))]
#[test]
fn language_integrations_receive_portable_urls_without_client_libraries() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::write(dir.path().join("server.js"), "")?;
    let host = crate::Host::new();
    let api = host.add_process("catalog", "catalog").http_endpoint("PORT");
    let cache = host.add_redis("cache");
    let db = host.add_postgres("pg").add_database("orders");
    for app in [
        host.add_rust_app("worker", "Cargo.toml"),
        host.add_node_app("web", dir.path(), "server.js")?,
        host.add_python_module("jobs", dir.path(), "jobs")?,
    ] {
        app.reference(api).reference(cache).reference(db);
    }
    let app = host.build()?;
    let model = app.model();
    for client in &model.resources[3..] {
        let vars = model.reference_env(client)?;
        assert_eq!(vars["CATALOG_URL"], vars["CATALOG_HTTP_URL"]);
        assert_eq!(vars["REDIS_URL"], vars["CACHE_REDIS_URL"]);
        assert_eq!(vars["DATABASE_URL"], vars["ORDERS_DATABASE_URL"]);
        assert_eq!(vars.len(), 6);
        assert!(client.wait_dependencies().next().is_none());
    }
    Ok(())
}

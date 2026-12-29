use anyhow::{ensure, Result};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tanzanite::{testing::TestApp, Host, ResourceEvent};

#[tokio::test]
#[ignore = "requires Docker and redis:7"]
async fn container_task_waits_for_health_and_completes_once_before_its_consumer() -> Result<()> {
    let host = Host::new();
    // A standalone task runs before services, but still gets its OTLP tunnel.
    host.add_container("prepare", "redis:7")
        .otel()
        .entrypoint("sh")
        .args(["-ec", r#"test -n "$OTEL_EXPORTER_OTLP_ENDPOINT""#])
        .run_to_completion();
    let cache = host
        .add_container("cache", "redis:7")
        .endpoint("redis", 6379)
        .tcp_health_check("redis");
    let completed = Arc::new(AtomicUsize::new(0));
    let count = completed.clone();
    let seed = host
        .add_container("seed", "redis:7")
        .entrypoint("sh")
        .args([
            "-ec",
            r#"test "$(redis-cli -h "$CACHE_HOST" ping)" = PONG; echo seeded"#,
        ])
        .env("CACHE_HOST", cache.get_endpoint("redis").host())
        .wait(cache)
        .run_to_completion()
        .on(ResourceEvent::Completed, move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            async { Ok(()) }
        });
    let count = completed.clone();
    host.add_container("consumer", "redis:7")
        .entrypoint("sleep")
        .arg("180")
        .wait_completion(seed)
        .on(ResourceEvent::Starting, move |_| {
            let runs = count.load(Ordering::SeqCst);
            async move {
                ensure!(runs == 1, "seed must have completed exactly once");
                Ok(())
            }
        });

    let app = TestApp::start(host).await?;
    let result = async {
        ensure!(app.status("seed")?.kind == "task");
        ensure!(app.logs("seed", "stdout").await?.contains("seeded"));
        app.restart_resource("consumer").await?;
        ensure!(completed.load(Ordering::SeqCst) == 1);
        Ok(())
    }
    .await;
    app.shutdown().await?;
    result
}

#[tokio::test]
#[ignore = "requires Docker and redis:7"]
async fn failed_container_task_aborts_startup_before_the_dependent_process() -> Result<()> {
    let host = Host::new();
    let migrate = host
        .add_container("migrate", "redis:7")
        .entrypoint("sh")
        .args(["-c", "echo migration-failed >&2; exit 17"])
        .run_to_completion();
    let launches = Arc::new(AtomicUsize::new(0));
    let count = launches.clone();
    host.add_process("api", "rustc")
        .arg("--version")
        .wait_completion(migrate)
        .on(ResourceEvent::Starting, move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            async { Ok(()) }
        });
    let error = match TestApp::start(host).await {
        Err(error) => format!("{error:#}"),
        Ok(app) => {
            app.shutdown().await?;
            anyhow::bail!("a failed migration must abort startup");
        }
    };
    ensure!(
        error.contains("migrate") && error.contains("exit code 17"),
        "{error}"
    );
    ensure!(launches.load(Ordering::SeqCst) == 0);
    Ok(())
}

#[cfg(any(feature = "redis", feature = "postgres", feature = "mysql"))]
mod data_services {
    use super::*;
    use std::time::Duration;
    use tanzanite::{Container, Resource};

    fn probe<'a>(host: &'a Host, image: &str, script: &str) -> Resource<'a, Container> {
        host.add_container("client", image).entrypoint("sh").args([
            "-ec".to_string(),
            format!("if ({script}); then echo verified; else echo failed; fi; exec sleep 180"),
        ])
    }

    async fn verify(host: Host, check: impl FnOnce(&TestApp) -> Result<()>) -> Result<()> {
        let app = TestApp::start(host).await?;
        let result = async {
            check(&app)?;
            tokio::time::timeout(Duration::from_secs(20), async {
                loop {
                    let output = app.logs("client", "stdout").await?;
                    if output.contains("verified") {
                        return Ok(());
                    }
                    let status = app.status("client")?;
                    ensure!(
                        !output.contains("failed") && status.state == "Running",
                        "client failed: {}",
                        app.logs("client", "stderr").await?
                    );
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            })
            .await?
        }
        .await;
        app.shutdown().await?;
        result
    }

    #[cfg(feature = "redis")]
    #[tokio::test]
    #[ignore = "requires Docker and redis:7"]
    async fn redis_and_dockerfile() -> Result<()> {
        let context = tempfile::tempdir()?;
        std::fs::write(
            context.path().join("Dockerfile.test"),
            "FROM redis:7 AS server\nARG LABEL\nRUN test \"$LABEL\" = roadmap\n",
        )?;
        let host = Host::new();
        host.add_dockerfile("built", context.path())
            .dockerfile("Dockerfile.test")
            .build_arg("LABEL", "roadmap")
            .build_stage("server")
            .endpoint("redis", 6379)
            .tcp_health_check("redis")
            .replicas(2);
        host.add_connection_string("external")
            .default("fixture-external");
        let cache = host.add_redis("cache");
        probe(
            &host,
            "redis:7",
            r#"test "$(redis-cli -u "$REDIS_URL" ping)" = PONG"#,
        )
        .wait(cache)
        .reference(cache);
        verify(host, |app| {
            ensure!(app.connection_string("external")? == "fixture-external");
            let redis = app.connection_string("cache")?;
            ensure!(redis.starts_with("redis://default:") && redis.contains("@127.0.0.1:"));
            Ok(())
        })
        .await
    }

    #[cfg(feature = "postgres")]
    #[tokio::test]
    #[ignore = "requires Docker and postgres:17"]
    async fn postgres_databases() -> Result<()> {
        let host = Host::new();
        let pg = host.add_postgres("pg");
        let first = pg.add_database("orders");
        let second = pg.add_database("orders_archive");
        probe(
            &host, "postgres:17",
            r#"psql "$ORDERS_DATABASE_URL" -c 'SELECT 1' && psql "$ORDERS_ARCHIVE_DATABASE_URL" -c 'SELECT 1'"#,
        ).wait(first).reference(first).reference(second);
        verify(host, |app| {
            ensure!(
                app.connection_string("orders")?
                    == app.database_connection_string("pg", "orders")?
            );
            Ok(())
        })
        .await
    }

    #[cfg(feature = "mysql")]
    #[tokio::test]
    #[ignore = "requires Docker and mysql:8.4"]
    async fn mysql_databases() -> Result<()> {
        let host = Host::new();
        let password = host
            .add_secret("sample-db-secret")
            .default("fixture-P@ss:word/42");
        let mysql = host.add_mysql_password("sql", password);
        let main = mysql.add_database("inventory");
        let archive = mysql.add_database("inventory_archive");
        probe(
            &host, "mysql:8.4",
            r#"case "$INVENTORY_DATABASE_URL" in mysql://root:*@sql.dev.internal:3306/inventory) ;; *) exit 1 ;; esac
mysql -u root -h sql.dev.internal inventory -e 'SELECT 1' && mysql -u root -h sql.dev.internal inventory_archive -e 'SELECT 1'"#,
        ).wait(archive).reference(main).reference(archive).env("MYSQL_PWD", password);
        verify(host, |app| {
            let uri = app.connection_string("inventory_archive")?;
            ensure!(
                uri.starts_with("mysql://root:fixture-P%40ss%3Aword%2F42@127.0.0.1:")
                    && uri.ends_with("/inventory_archive")
            );
            ensure!(app.database_connection_string("sql", "orders").is_err());
            ensure!(app.connection_string("sample-db-secret").is_err());
            Ok(())
        })
        .await
    }
}

#[tokio::test]
#[ignore = "requires Docker and caddy:2-alpine"]
async fn non_root_https_container_reads_its_session_certificates() -> Result<()> {
    let context = tempfile::tempdir()?;
    std::fs::write(
        context.path().join("Dockerfile"),
        r#"FROM caddy:2-alpine
COPY Caddyfile /etc/caddy/Caddyfile
ENV XDG_DATA_HOME=/tmp/data XDG_CONFIG_HOME=/tmp/config
USER 65534:65534
"#,
    )?;
    std::fs::write(
        context.path().join("Caddyfile"),
        r#"{
    admin off
    auto_https off
    default_sni localhost
}
https://:8443 {
    tls {$TANZANITE_TLS_CERT} {$TANZANITE_TLS_KEY}
    respond "tls-ready" 200
}
"#,
    )?;
    let host = Host::new();
    host.add_dockerfile("tls-test", context.path())
        .https_endpoint(8443)
        .dev_certificate()
        .http_health_check("/health");
    let app = TestApp::start(host).await?;
    let result = app.get("tls-test", "/").await;
    app.shutdown().await?;
    ensure!(result?.text().await? == "tls-ready");
    Ok(())
}

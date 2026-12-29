use anyhow::Result;
use serde_json::Value;
use std::fs;
use tanzanite::Host;

#[cfg(all(feature = "postgres", feature = "redis"))]
#[test]
fn compose_exports_symbolic_inputs_and_database_dependencies() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let host = Host::new();
    let cache = host.add_redis("cache").data_volume();
    let secret = host
        .add_secret("db-pass")
        .from_env("TEST_PUBLISH_PASSWORD")
        .default("never-in-yaml");
    let pg = host.add_postgres_password("pg", secret);
    let db = pg.add_database("orders");
    let archive = pg.add_database("audit");
    let migrate = host
        .add_process("migrate", "./migrate")
        .publish_image("example/migrate:1")
        .reference(db)
        .wait(db)
        .run_to_completion();
    let api = host
        .add_process_with("api", "project", async {
            panic!("publish polled preparation")
        })
        .publish_image("example/api:1")
        .http_endpoint("PORT")
        .replicas(2)
        .reference(cache)
        .wait(cache)
        .reference_as(archive, "archive")
        .wait_completion(migrate)
        .env("MESSAGE", tanzanite::expr!("$notExpanded:", secret));
    host.add_container("web", "example/web:1")
        .reference(api)
        .wait_start(api)
        .explicit_start();
    let app = host.build()?;
    let yaml = app.publish(dir.path())?;
    let text = fs::read_to_string(yaml)?;
    assert!(!text.contains("never-in-yaml"));
    let env = fs::read_to_string(dir.path().join(".env.example"))?;
    assert!(!env.contains("never-in-yaml"));
    assert!(env.contains("TANZANITE_PARAMETER_DB_PASS="));
    let doc: Value = serde_yaml::from_str(&text)?;
    let services = &doc["services"];
    assert_eq!(services["api"]["deploy"]["replicas"], 2);
    assert_eq!(services["api"]["environment"]["PORT"], "8080");
    let conn = services["api"]["environment"]["ARCHIVE_DATABASE_URL"]
        .as_str()
        .unwrap();
    assert!(conn.starts_with("postgresql://postgres:"));
    assert!(conn.contains("TANZANITE_PARAMETER_DB_PASS_URLENCODED"));
    assert!(conn.ends_with("@pg:5432/audit"));
    assert!(services["api"]["environment"]["MESSAGE"]
        .as_str()
        .unwrap()
        .starts_with("$$notExpanded:"));
    assert_eq!(
        services["api"]["depends_on"]["cache"]["condition"],
        "service_healthy"
    );
    assert_eq!(
        services["api"]["depends_on"]["migrate"]["condition"],
        "service_completed_successfully"
    );
    assert_eq!(
        services["web"]["environment"]["API_HTTP_URL"],
        "http://api:8080"
    );
    assert_eq!(services["web"]["profiles"][0], "manual");
    assert!(doc["configs"]["pg-init"]["content"]
        .as_str()
        .unwrap()
        .contains("CREATE DATABASE \"audit\""));
    assert_eq!(services["pg"]["environment"]["POSTGRES_DB"], "orders");
    Ok(())
}

#[test]
fn publish_refuses_unmapped_processes_and_user_owned_output() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let host = Host::new();
    host.add_process("web", "bin");
    assert!(host
        .build()?
        .publish(dir.path())
        .unwrap_err()
        .to_string()
        .contains("publish_image"));
    let host = Host::new();
    host.add_container("app", "alpine");
    let app = host.build()?;
    let path = dir.path().join("compose.yaml");
    fs::write(&path, "original")?;
    assert!(app.publish(dir.path()).is_err());
    assert_eq!(fs::read_to_string(path)?, "original");
    assert!(!dir.path().join(".env.example").exists());
    Ok(())
}

#[test]
fn file_context_and_literal_arguments_are_preserved() -> Result<()> {
    let dir = tempfile::tempdir()?;
    fs::write(dir.path().join("Buildfile"), "FROM scratch\n")?;
    let host = Host::new();
    host.add_dockerfile("web", dir.path())
        .dockerfile("Buildfile")
        .build_stage("stage")
        .build_arg("VALUE", "$LITERAL")
        .args(["one two", "$arg"])
        .entrypoint("server")
        .bind_mount_read_only(dir.path(), "/assets")
        .volume("cache", "/cache");
    let path = host.build()?.publish(dir.path())?;
    let doc: Value = serde_yaml::from_str(&fs::read_to_string(path)?)?;
    let web = &doc["services"]["web"];
    assert_eq!(web["build"]["dockerfile"], "Buildfile");
    assert_eq!(web["build"]["args"]["VALUE"], "$$LITERAL");
    assert_eq!(web["command"][0], "one two");
    assert_eq!(web["volumes"][0]["read_only"], true);
    assert_eq!(doc["volumes"]["named-cache"]["name"], "cache");
    Ok(())
}

#[cfg(feature = "elasticsearch")]
#[test]
fn elasticsearch_exports_an_authenticated_url_and_a_public_endpoint() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let host = Host::new();
    let key = host.add_secret("search-key").default("never-in-yaml");
    let search = host.add_elasticsearch_password("search", key).data_volume();
    host.add_container("worker", "example/worker")
        .reference_as(search, "catalog")
        .env("SEARCH_HTTP", search.get_endpoint("http").url())
        .wait(search);
    host.add_process("backend", "dotnet")
        .publish_image("example/backend")
        .reference(search);
    let text = fs::read_to_string(host.build()?.publish(dir.path())?)?;
    let env = fs::read_to_string(dir.path().join(".env.example"))?;
    assert!(!text.contains("never-in-yaml") && !env.contains("never-in-yaml"));
    assert!(env.contains("TANZANITE_PARAMETER_SEARCH_KEY_URLENCODED"));
    let doc: Value = serde_yaml::from_str(&text)?;
    let services = &doc["services"];
    let node = &services["search"];
    assert_eq!(node["environment"]["discovery.type"], "single-node");
    assert_eq!(node["environment"]["xpack.security.enabled"], "true");
    assert_eq!(
        node["volumes"][0]["target"],
        "/usr/share/elasticsearch/data"
    );
    let check = node["healthcheck"]["test"][1].as_str().unwrap();
    assert!(check.contains("$$ELASTIC_PASSWORD") && check.contains("wait_for_status=yellow"));
    let worker = &services["worker"];
    assert_eq!(
        worker["depends_on"]["search"]["condition"],
        "service_healthy"
    );
    let vars = &worker["environment"];
    assert_eq!(vars["SEARCH_HTTP"], "http://search:9200");
    let url = vars["ELASTICSEARCH_URL"].as_str().unwrap();
    assert_eq!(vars["CATALOG_ELASTICSEARCH_URL"], url);
    assert_eq!(
        services["backend"]["environment"]["ConnectionStrings__search"],
        url
    );
    assert!(url.starts_with("http://elastic:") && url.ends_with("@search:9200"));
    assert!(url.contains("TANZANITE_PARAMETER_SEARCH_KEY_URLENCODED"));
    Ok(())
}

#[cfg(feature = "valkey")]
#[test]
fn valkey_publishes_a_redis_compatible_uri_under_its_own_keys() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let host = Host::new();
    let key = host.add_secret("cache-key").default("never-in-yaml");
    let cache = host.add_valkey_password("cache", key).data_volume();
    host.add_container("worker", "example/worker")
        .reference(cache)
        .wait(cache);
    host.add_process("backend", "dotnet")
        .publish_image("example/backend")
        .reference_as(cache, "sessions");
    let text = fs::read_to_string(host.build()?.publish(dir.path())?)?;
    let env = fs::read_to_string(dir.path().join(".env.example"))?;
    assert!(!text.contains("never-in-yaml") && !env.contains("never-in-yaml"));
    assert!(env.contains("TANZANITE_PARAMETER_CACHE_KEY_URLENCODED"));
    let doc: Value = serde_yaml::from_str(&text)?;
    let services = &doc["services"];
    let server = &services["cache"];
    assert_eq!(server["volumes"][0]["target"], "/data");
    assert!(server["command"][2]
        .as_str()
        .unwrap()
        .contains("$$VALKEY_PASSWORD"));
    let check = server["healthcheck"]["test"][1].as_str().unwrap();
    assert!(check.contains("$$VALKEY_PASSWORD") && check.contains("valkey-cli ping"));
    let worker = &services["worker"];
    assert_eq!(
        worker["depends_on"]["cache"]["condition"],
        "service_healthy"
    );
    let vars = &worker["environment"];
    assert!(vars["REDIS_URL"].is_null());
    let uri = vars["VALKEY_URL"].as_str().unwrap();
    assert_eq!(vars["CACHE_VALKEY_URL"], uri);
    assert_eq!(
        services["backend"]["environment"]["ConnectionStrings__sessions"],
        uri
    );
    assert!(uri.starts_with("redis://default:") && uri.ends_with("@cache:6379/0"));
    assert!(uri.contains("TANZANITE_PARAMETER_CACHE_KEY_URLENCODED"));
    Ok(())
}

#[cfg(feature = "mongodb")]
#[test]
fn mongodb_publishes_lazy_databases_and_escaped_credentials() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let host = Host::new();
    let secret = host.add_secret("db-pass").default("never-in-yaml");
    let mongo = host.add_mongodb_password("mongo", secret).data_volume();
    let orders = mongo.add_database("orders");
    let audit = mongo.add_database("audit");
    host.add_container("worker", "example/worker")
        .reference_as(audit, "archive")
        .env("MONGODB_URI", orders)
        .wait(audit);
    host.add_process("backend", "dotnet")
        .publish_image("example/backend")
        .reference(orders);
    let text = fs::read_to_string(host.build()?.publish(dir.path())?)?;
    let env = fs::read_to_string(dir.path().join(".env.example"))?;
    assert!(!text.contains("never-in-yaml") && !env.contains("never-in-yaml"));
    assert!(env.contains("TANZANITE_PARAMETER_DB_PASS_URLENCODED"));
    let doc: Value = serde_yaml::from_str(&text)?;
    let services = &doc["services"];
    let server = &services["mongo"];
    assert_eq!(server["image"], "mongo:8.0");
    assert_eq!(server["environment"]["MONGO_INITDB_DATABASE"], "orders");
    assert_eq!(server["volumes"][0]["target"], "/data/db");
    assert!(doc["configs"]["mongo-init"].is_null());
    assert!(server["healthcheck"]["test"][1]
        .as_str()
        .unwrap()
        .contains("mongosh"));
    let worker = &services["worker"];
    assert_eq!(
        worker["depends_on"]["mongo"]["condition"],
        "service_healthy"
    );
    let vars = &worker["environment"];
    assert_eq!(vars["MONGODB_URL"], vars["ARCHIVE_MONGODB_URL"]);
    assert!(vars["DATABASE_URL"].is_null());
    let uri = vars["MONGODB_URL"].as_str().unwrap();
    assert!(uri.starts_with("mongodb://tanzanite:"));
    assert!(uri.contains("TANZANITE_PARAMETER_DB_PASS_URLENCODED"));
    assert!(uri.ends_with("@mongo:27017/audit?authSource=admin"));
    assert_eq!(vars["MONGODB_URI"], uri.replace("/audit?", "/orders?"));
    assert_eq!(
        services["backend"]["environment"]["ConnectionStrings__orders"],
        vars["MONGODB_URI"]
    );
    Ok(())
}

#[cfg(all(feature = "mongodb", feature = "postgres"))]
#[test]
fn mongodb_and_sql_connections_have_independent_defaults() -> Result<()> {
    let host = Host::new();
    let sql = host.add_postgres("pg").add_database("orders");
    let mongo = host.add_mongodb("mongo");
    let events = mongo.add_database("events");
    let snapshots = mongo.add_database("snapshots");
    host.add_process("writer", "writer")
        .reference(sql)
        .reference(events);
    host.add_process("reader", "reader")
        .reference(events)
        .reference(snapshots);
    let app = host.build()?;
    let model = app.model();
    let writer = model.reference_env(&model.resources[2])?;
    assert_eq!(writer["DATABASE_URL"], writer["ORDERS_DATABASE_URL"]);
    assert_eq!(writer["MONGODB_URL"], writer["EVENTS_MONGODB_URL"]);
    let reader = model.reference_env(&model.resources[3])?;
    assert!(!reader.contains_key("MONGODB_URL"));
    assert_ne!(
        reader["EVENTS_MONGODB_URL"],
        reader["SNAPSHOTS_MONGODB_URL"]
    );
    Ok(())
}

#[cfg(feature = "mysql")]
#[test]
fn mysql_publishes_initialization_and_a_database_url() -> Result<()> {
    let host = Host::new();
    let mysql = host.add_mysql("sql");
    mysql.add_database("orders");
    let archive = mysql.add_database("archive");
    host.add_container("worker", "worker").reference(archive);

    let dir = tempfile::tempdir()?;
    let path = host.build()?.publish(dir.path())?;
    let doc: Value = serde_yaml::from_str(&fs::read_to_string(path)?)?;
    assert_eq!(
        doc["services"]["sql"]["environment"]["MYSQL_DATABASE"],
        "orders"
    );
    assert!(doc["configs"]["sql-init"]["content"]
        .as_str()
        .unwrap()
        .contains("CREATE DATABASE IF NOT EXISTS `archive`"));
    let url = doc["services"]["worker"]["environment"]["DATABASE_URL"]
        .as_str()
        .unwrap();
    assert!(url.starts_with("mysql://root:"));
    assert!(url.ends_with("@sql:3306/archive"));
    Ok(())
}

#[cfg(all(feature = "postgres", feature = "mysql"))]
#[test]
fn database_references_use_the_owner_for_dependencies_and_aliases_for_clients() -> Result<()> {
    let host = Host::new();
    let first = host.add_postgres("pg").add_database("orders");
    let second = host.add_mysql("mysql").add_database("orders");
    host.add_process("web", "serve")
        .wait(first)
        .reference_as(first, "new")
        .wait_start(second)
        .reference_as(second, "legacy");
    let app = host.build()?;
    let model = app.model();
    let web = &model.resources[2];
    assert_eq!(web.wait_for_ready[0].name, "pg");
    assert_eq!(web.wait_for_start[0].name, "mysql");
    let env = model.reference_env(web)?;
    assert_eq!(
        env["NEW_DATABASE_URL"],
        model.resources[0].database_connection("orders").unwrap()
    );
    assert_eq!(
        env["LEGACY_DATABASE_URL"],
        model.resources[1].database_connection("orders").unwrap()
    );
    assert_eq!(env.len(), 2);
    Ok(())
}

#[cfg(feature = "redis")]
#[test]
fn redis_rejects_optional_passwords_and_multiple_writers() {
    let host = Host::new();
    host.add_redis_password("cache", host.add_secret("private").optional());
    assert!(host
        .validate()
        .unwrap_err()
        .to_string()
        .contains("non-optional secret"));
    let host = Host::new();
    host.add_redis("cache").replicas(2);
    assert!(host
        .validate()
        .unwrap_err()
        .to_string()
        .contains("single writer"));
}

#[cfg(feature = "postgres")]
#[test]
fn postgres_rejects_invalid_credentials_and_database_options() {
    let host = Host::new();
    host.add_postgres_password("pg", host.add_parameter("public"));
    assert!(host
        .validate()
        .unwrap_err()
        .to_string()
        .contains("non-optional secret"));
    for name in [
        "",
        "x'y",
        "not.valid",
        "bad/name",
        "has space",
        &"x".repeat(64),
    ] {
        let host = Host::new();
        let pg = host.add_postgres("pg");
        pg.add_database("orders");
        pg.add_database(name);
        assert!(host
            .validate()
            .unwrap_err()
            .to_string()
            .contains("invalid database"));
    }
    let host = Host::new();
    let pg = host.add_postgres("pg");
    pg.add_database("orders");
    pg.add_database("orders");
    assert!(host
        .validate()
        .unwrap_err()
        .to_string()
        .contains("duplicate database"));

    let host = Host::new();
    let pg = host.add_postgres("pg");
    pg.add_database("orders");
    pg.add_database("archive");
    pg.bind_mount(".", "/docker-entrypoint-initdb.d/10-tanzanite.sql");
    assert!(host
        .validate()
        .unwrap_err()
        .to_string()
        .contains("duplicate mount"));
}

#[cfg(feature = "redis")]
#[test]
fn compose_rejects_colliding_uri_companion_keys_before_writing() -> Result<()> {
    let host = Host::new();
    let cache = host.add_redis("cache");
    host.add_container("web", "example/web:1").reference(cache);
    host.add_parameter("cache-password-urlencoded");
    let dir = tempfile::tempdir()?;
    let error = host.build()?.publish(dir.path()).unwrap_err();
    assert!(error.to_string().contains("ambiguous Compose variable"));
    assert!(fs::read_dir(dir.path())?.next().is_none());
    Ok(())
}

#[cfg(all(feature = "redis", feature = "postgres", feature = "mysql"))]
#[test]
fn exact_bindings_and_dotnet_keys_use_the_same_compose_addresses() -> Result<()> {
    let host = Host::new();
    let orders = host.add_postgres("pg").add_database("orders");
    let inventory = host.add_mysql("sql").add_database("inventory");
    let cache = host.add_redis("cache");
    let catalog = host.add_container("catalog", "catalog").http_endpoint(8080);
    host.add_container("client", "client")
        .env("DATABASE_URL", orders)
        .reference(orders)
        .reference(inventory)
        .reference(cache)
        .env("BROKER", cache)
        .env("BACKEND", catalog);
    host.add_process("backend", "dotnet")
        .publish_image("backend")
        .reference(orders)
        .reference(catalog)
        .reference(cache);
    let dir = tempfile::tempdir()?;
    let yaml = host.build()?.publish(dir.path())?;
    let doc: Value = serde_yaml::from_str(&fs::read_to_string(yaml)?)?;
    let client = &doc["services"]["client"]["environment"];
    let backend = &doc["services"]["backend"]["environment"];
    assert_eq!(client["BACKEND"], "http://catalog:8080");
    assert_eq!(client["BACKEND"], backend["services__catalog__http__0"]);
    assert_eq!(client["BROKER"], backend["ConnectionStrings__cache"]);
    assert_eq!(client["BROKER"], client["REDIS_URL"]);
    assert_eq!(client["REDIS_URL"], client["CACHE_REDIS_URL"]);
    assert!(client["REDIS_URL"]
        .as_str()
        .unwrap()
        .ends_with("@cache:6379/0"));
    assert_eq!(client["DATABASE_URL"], client["ORDERS_DATABASE_URL"]);
    assert_eq!(client["DATABASE_URL"], backend["ConnectionStrings__orders"]);
    assert!(client["DATABASE_URL"]
        .as_str()
        .unwrap()
        .ends_with("@pg:5432/orders"));
    assert!(client["INVENTORY_DATABASE_URL"]
        .as_str()
        .unwrap()
        .ends_with("@sql:3306/inventory"));
    assert!(backend.get("DATABASE_URL").is_none());
    Ok(())
}

#[cfg(feature = "rabbitmq")]
#[test]
fn compose_keeps_amqp_credentials_symbolic_and_waits_for_management() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let host = Host::new();
    let secret = host.add_secret("queue-password").default("never-in-yaml");
    let queue = host
        .add_rabbitmq_password("queue", secret)
        .management_plugin()
        .data_volume();
    host.add_container("worker", "example/worker")
        .reference_as(queue, "orders")
        .reference(queue.get_endpoint("management"))
        .wait(queue);
    let text = fs::read_to_string(host.build()?.publish(dir.path())?)?;
    assert!(!text.contains("never-in-yaml"));
    let doc: Value = serde_yaml::from_str(&text)?;
    let service = &doc["services"]["queue"];
    assert!(service["environment"]["RABBITMQ_DEFAULT_PASS"]
        .as_str()
        .unwrap()
        .contains("TANZANITE_PARAMETER_QUEUE_PASSWORD:"));
    assert_eq!(service["volumes"][0]["target"], "/var/lib/rabbitmq");
    let check = service["healthcheck"]["test"][1].as_str().unwrap();
    assert!(check.contains("check_port_listener 5672"));
    assert!(check.contains("check_port_listener 15672"));
    let worker = &doc["services"]["worker"];
    let env = &worker["environment"];
    assert_eq!(env["ORDERS_RABBITMQ_URL"], env["RABBITMQ_URL"]);
    let uri = env["RABBITMQ_URL"].as_str().unwrap();
    assert!(uri.starts_with("amqp://tanzanite:"));
    assert!(uri.contains("TANZANITE_PARAMETER_QUEUE_PASSWORD_URLENCODED"));
    assert!(uri.ends_with("@queue:5672/%2F"));
    assert_eq!(env["QUEUE_MANAGEMENT_URL"], "http://queue:15672");
    assert_eq!(
        worker["depends_on"]["queue"]["condition"],
        "service_healthy"
    );
    Ok(())
}

#[cfg(feature = "kafka")]
#[test]
fn compose_advertises_distinct_loopback_ports_and_internal_bootstrap_addresses() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let host = Host::new();
    let events = host.add_kafka("events").data_volume();
    host.add_kafka("audit");
    host.add_container("worker", "example/worker")
        .reference(events)
        .env("BROKER_PORT", events.get_endpoint("kafka").port())
        .wait(events);
    let text = fs::read_to_string(host.build()?.publish(dir.path())?)?;
    let doc: Value = serde_yaml::from_str(&text)?;
    let services = &doc["services"];
    for (name, binding) in [
        ("events", "${TANZANITE_PORT_EVENTS_KAFKA:-9092}"),
        ("audit", "${TANZANITE_PORT_AUDIT_KAFKA:-9093}"),
    ] {
        let service = &services[name];
        assert_eq!(service["ports"].as_array().unwrap().len(), 1);
        assert_eq!(service["ports"][0]["target"], 9092);
        assert_eq!(service["ports"][0]["host_ip"], "127.0.0.1");
        assert_eq!(service["ports"][0]["published"], binding);
        assert_eq!(
            service["environment"]["KAFKA_ADVERTISED_LISTENERS"],
            format!("INTERNAL://{name}:19092,HOST://127.0.0.1:{binding}")
        );
        assert!(service["healthcheck"]["test"][1]
            .as_str()
            .unwrap()
            .contains("kafka-broker-api-versions"));
    }
    assert_eq!(
        services["events"]["volumes"][0]["target"],
        "/var/lib/kafka/data"
    );
    let worker = &services["worker"];
    let env = &worker["environment"];
    assert_eq!(env["KAFKA_BOOTSTRAP_SERVERS"], "events:19092");
    assert_eq!(env["EVENTS_KAFKA_BOOTSTRAP_SERVERS"], "events:19092");
    assert_eq!(env["BROKER_PORT"], "19092");
    assert_eq!(
        worker["depends_on"]["events"]["condition"],
        "service_healthy"
    );
    Ok(())
}

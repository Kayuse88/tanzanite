use super::*;
use crate::ResourceBuilder;

#[test]
fn whole_service_imports_preserve_names_and_allow_reciprocal_references() {
    let app = ResourceBuilder::new();
    let web = app
        .add_container("web", "web")
        .env_style(EnvStyle::DotNet)
        .endpoint("http", 80);
    let api = app.add_process("catalog-api", "server");
    web.reference(api).reference("catalog-api".to_string());
    api.http_endpoint("PORT")
        .endpoint("db-admin", 5000)
        .reference(web);
    let http = api.get_endpoint("http");
    let admin = api.get_endpoint("db-admin");
    app.validate().unwrap();
    let model = app.model();
    for resource in &model.resources {
        assert_eq!(resource.references.len(), 1);
        assert!(resource.wait_dependencies().next().is_none());
    }
    assert_eq!(
        model.reference_env(&model.resources[0]).unwrap(),
        BTreeMap::from([
            ("services__catalog-api__http__0".into(), http.url()),
            ("services__catalog-api__db-admin__0".into(), admin.url()),
        ])
    );
}

#[test]
fn named_endpoints_and_connection_strings_are_independent() {
    let app = ResourceBuilder::new();
    let db = app.add_container("db", "postgres");
    let sql = db.endpoint("sql", 5432).get_endpoint("sql");
    let metrics = db.endpoint("metrics", 8000).get_endpoint("metrics");
    db.connection_string(sql.address());
    app.add_process("migrate", "migrate")
        .env_style(EnvStyle::DotNet)
        .run_to_completion()
        .reference("db")
        .reference_as("db", "Orders_DB")
        .reference_as(&sql, "data")
        .reference_as(sql.clone(), "data")
        .reference_as(&metrics, "data")
        .reference_as(&metrics, "admin");
    app.validate().unwrap();
    let model = app.model();
    let task = &model.resources[1];
    assert!(!model.is_pre_start_task(task));
    assert_eq!(task.references.len(), 5);
    assert_eq!(
        model.reference_env(task).unwrap(),
        BTreeMap::from([
            ("ConnectionStrings__db".into(), sql.address()),
            ("ConnectionStrings__Orders_DB".into(), sql.address()),
            ("services__data__sql__0".into(), sql.url()),
            ("services__data__metrics__0".into(), metrics.url()),
            ("services__admin__metrics__0".into(), metrics.url()),
        ])
    );
}

#[test]
fn explicit_values_override_generated_variables_in_either_order() {
    let app = ResourceBuilder::new();
    app.add_process("db", "run").connection_string("external");
    app.add_process("api", "run").endpoint("http", 5000);
    app.add_container("client", "client")
        .env_style(EnvStyle::DotNet)
        .env("ConnectionStrings__db", "local")
        .reference("db")
        .reference("api")
        .env("services__api__http__0", "override");
    app.add_process("task", "task")
        .env_style(EnvStyle::DotNet)
        .reference("db")
        .run_to_completion();
    app.validate().unwrap();
    let model = app.model();
    assert!(model.reference_env(&model.resources[2]).unwrap().is_empty());
    let task = &model.resources[3];
    assert!(!model.is_pre_start_task(task));
    assert_eq!(
        model.reference_env(task).unwrap()["ConnectionStrings__db"],
        "external".into()
    );
}

#[test]
fn generated_variables_respect_platform_case_rules_and_port_reservations() {
    let app = ResourceBuilder::new();
    app.add_process("api", "run").endpoint("http", 5000);
    app.add_process("client", "client")
        .env_style(EnvStyle::DotNet)
        .reference("api")
        .env("SERVICES__API__HTTP__0", "manual");
    app.validate().unwrap();
    let model = app.model();
    assert_eq!(
        model.reference_env(&model.resources[1]).unwrap().is_empty(),
        cfg!(windows)
    );

    app.add_process("other", "other")
        .env_style(EnvStyle::DotNet)
        .reference("api")
        .http_endpoint("services__api__http__0");
    let error = app.validate().unwrap_err().to_string();
    assert!(
        error.contains("already assigned") && error.contains("other"),
        "{error}"
    );
}

#[test]
fn validates_aliases_and_rejects_distinct_providers_under_one_alias() {
    for alias in ["", "a__b", "foo-", "_bad", "bad key", "a=b", "a\0b"] {
        let app = ResourceBuilder::new();
        app.add_container("api", "api").endpoint("http", 8080);
        app.add_process("worker", "worker")
            .reference_as("api", alias);
        assert!(app.validate().unwrap_err().to_string().contains("alias"));
    }
    let app = ResourceBuilder::new();
    app.add_process("one", "one").connection_string("secret");
    app.add_process("two", "two").connection_string("secret");
    app.add_process("client", "client")
        .env_style(EnvStyle::DotNet)
        .reference("one")
        .reference_as("two", "one");
    let error = app.validate().unwrap_err().to_string();
    assert!(
        error.contains("conflict") && !error.contains("secret"),
        "{error}"
    );
}

#[test]
fn references_require_a_service_and_an_exported_value() {
    for (target, reason) in [
        ("unknown", "unknown resource"),
        ("build", "startup task"),
        ("worker", "no endpoints"),
    ] {
        let app = ResourceBuilder::new();
        app.add_process("build", "run").run_to_completion();
        app.add_process("worker", "run");
        app.add_process("consumer", "run").reference(target);
        let error = app.validate().unwrap_err().to_string();
        assert!(error.contains(target) && error.contains(reason), "{error}");
    }
    let app = ResourceBuilder::new();
    let missing = app
        .add_container("cache", "redis")
        .connection_string("secret")
        .get_endpoint("missing");
    app.add_process("api", "run").reference(missing);
    let error = app.validate().unwrap_err().to_string();
    assert!(error.contains("cache.missing") && !error.contains("secret"));
}

#[test]
fn connection_strings_can_only_export_the_providers_own_endpoints() {
    for other in [false, true] {
        let app = ResourceBuilder::new();
        let http = app
            .add_process("server", "run")
            .endpoint("http", 8080)
            .get_endpoint("http");
        let db = app.add_container("db", "db");
        let endpoint = if other {
            http
        } else {
            db.get_endpoint("missing")
        };
        db.connection_string(endpoint.url());
        let error = app.validate().unwrap_err().to_string();
        assert!(
            error.contains("connection string") && error.contains("db"),
            "{error}"
        );
    }
    let app = ResourceBuilder::new();
    app.add_process("build", "run")
        .connection_string("secret")
        .run_to_completion();
    let error = app.validate().unwrap_err().to_string();
    assert!(error.contains("startup task") && !error.contains("secret"));
}

#[test]
fn every_endpoint_projection_validates_the_target() {
    let endpoint = EndpointRef {
        resource: "cache".into(),
        endpoint: "missing".into(),
    };
    for value in [
        endpoint.address(),
        endpoint.url(),
        endpoint.host(),
        endpoint.port(),
    ] {
        assert_eq!(value.endpoint(), Some(&endpoint));
        let app = ResourceBuilder::new();
        app.add_process("cache", "run").endpoint("redis", 6379);
        app.add_container("client", "client")
            .env_style(EnvStyle::DotNet)
            .env("VALUE", value);
        assert!(app
            .validate()
            .unwrap_err()
            .to_string()
            .contains("cache.missing"));
    }
    assert_eq!(EnvValue::from("literal").endpoint(), None);
}

#[test]
fn schemes_infer_protocols_and_support_overrides_before_or_after_declaration() {
    let app = ResourceBuilder::new();
    app.add_process("api", "run")
        .endpoint("http", 8080)
        .endpoint("https", 8443)
        .endpoint("other", 7000)
        .endpoint_scheme("admin", "https")
        .listen_tcp("admin", "PORT")
        .endpoint("db", 9000)
        .endpoint_scheme("db", "postgres+custom");
    app.validate().unwrap();
    let endpoints = &app.model().resources[0].endpoints;
    assert_eq!(
        endpoints.iter().map(|e| e.scheme()).collect::<Vec<_>>(),
        ["http", "https", "tcp", "https", "postgres+custom"]
    );

    app.add_container("db", "db")
        .endpoint_scheme("missing", "tcp");
    assert!(app
        .validate()
        .unwrap_err()
        .to_string()
        .contains("db.missing"));
    for scheme in ["", "1http", "http://", "a b", "a_b", "a\n"] {
        let app = ResourceBuilder::new();
        app.add_container("db", "db")
            .endpoint_scheme("sql", scheme)
            .endpoint("sql", 5432);
        assert!(app.validate().unwrap_err().to_string().contains("scheme"));
    }
}

#[test]
fn portable_endpoints_are_grouped_per_alias_and_prefer_https() -> Result<()> {
    let host = ResourceBuilder::new();
    let api = host.add_process("catalog-api", "server");
    host.add_process("worker", "python3")
        .reference(api.get_endpoint("https"))
        .reference(api.get_endpoint("http"))
        .reference_as(api.get_endpoint("admin"), "2nd-app")
        .env("PRIMARY", api);
    api.http_endpoint("PORT")
        .endpoint("admin", 4000)
        .https_endpoint("SECURE_PORT");
    host.validate()?;
    let model = host.model();
    let values = model.reference_env(&model.resources[1])?;
    let secure = api.get_endpoint("https").url();
    assert_eq!(
        values,
        BTreeMap::from([
            ("CATALOG_API_URL".into(), secure.clone()),
            ("CATALOG_API_HTTPS_URL".into(), secure.clone()),
            (
                "CATALOG_API_HTTP_URL".into(),
                api.get_endpoint("http").url()
            ),
            ("_2ND_APP_URL".into(), api.get_endpoint("admin").url()),
            ("_2ND_APP_ADMIN_URL".into(), api.get_endpoint("admin").url()),
            ("PRIMARY".into(), secure),
        ])
    );
    Ok(())
}

#[test]
fn ambiguous_endpoint_requires_explicit_selection_only_for_an_exact_key() -> Result<()> {
    let host = ResourceBuilder::new();
    let server = host
        .add_container("db", "db")
        .endpoint("sql", 5432)
        .endpoint("monitor", 5050);
    let client = host.add_process("client", "worker").reference(server);
    host.validate()?;
    let model = host.model();
    let vars = model.reference_env(&model.resources[1])?;
    assert_eq!(vars.len(), 2);
    assert!(!vars.contains_key("DB_URL"));
    client.env("CONNECTION", server);
    assert!(host
        .validate()
        .unwrap_err()
        .to_string()
        .contains("get_endpoint"));
    client.env("CONNECTION", server.get_endpoint("sql").url());
    host.validate()?;
    Ok(())
}

#[test]
fn multiple_databases_and_redis_aliases_use_unique_providers_for_short_keys() -> Result<()> {
    let host = ResourceBuilder::new();
    let store = |name: &str, kind| {
        host.add_container(name, "store")
            .connection_kind(kind)
            .connection_string(name.to_owned())
    };
    let orders = store("orders", ConnectionKind::Database);
    let other = store("inventory", ConnectionKind::Database);
    let cache = store("cache", ConnectionKind::Redis);
    let second = store("sessions", ConnectionKind::Redis);
    let worker = host
        .add_process("worker", "worker")
        .reference(orders)
        .reference_as(orders, "archive")
        .reference(cache)
        .reference_as(cache, "temp");
    let vars = || {
        let model = host.model();
        model.reference_env(&model.resources[4]).unwrap()
    };
    assert_eq!(vars()["DATABASE_URL"], "orders".into());
    assert_eq!(vars()["REDIS_URL"], "cache".into());
    worker.reference(other).reference(second);
    assert!(!vars().contains_key("DATABASE_URL"));
    assert!(!vars().contains_key("REDIS_URL"));
    worker.env("DATABASE_URL", orders).env("REDIS_URL", second);
    assert_eq!(vars()["DATABASE_URL"], vars()["ARCHIVE_DATABASE_URL"]);
    assert_eq!(vars()["REDIS_URL"], vars()["SESSIONS_REDIS_URL"]);
    assert_eq!(vars()["TEMP_REDIS_URL"], vars()["CACHE_REDIS_URL"]);
    worker
        .env("REDIS_URL", "manual")
        .env("TEMP_REDIS_URL", orders);
    assert!(!vars().contains_key("REDIS_URL"));
    assert_eq!(vars()["TEMP_REDIS_URL"], "orders".into());
    host.validate()?;
    Ok(())
}

#[test]
fn broker_references_keep_symbolic_values_and_use_one_default_per_kind() -> Result<()> {
    let host = ResourceBuilder::new();
    let queue = host.add_container("queue", "rabbit").endpoint("amqp", 5672);
    let amqp = crate::expr!("amqp://", queue.get_endpoint("amqp").address(), "/%2F");
    queue
        .connection_kind(ConnectionKind::RabbitMq)
        .connection_string(amqp.clone());
    let broker = host
        .add_container("events", "kafka")
        .endpoint("kafka", 9092);
    let bootstrap = broker.get_endpoint("kafka").address();
    broker
        .connection_kind(ConnectionKind::Kafka)
        .connection_string(bootstrap.clone());
    host.add_process("client", "worker")
        .reference_as(queue, "order-jobs")
        .reference(broker)
        .reference_as(broker, "audit")
        .env("STREAM", broker);
    host.add_process("net", "dotnet")
        .reference(queue)
        .reference_as(broker, "stream");
    host.validate()?;
    let model = host.model();
    let vars = model.reference_env(&model.resources[2])?;
    assert_eq!(vars["ORDER_JOBS_RABBITMQ_URL"], amqp.into());
    assert_eq!(vars["RABBITMQ_URL"], vars["ORDER_JOBS_RABBITMQ_URL"]);
    for key in [
        "KAFKA_BOOTSTRAP_SERVERS",
        "EVENTS_KAFKA_BOOTSTRAP_SERVERS",
        "AUDIT_KAFKA_BOOTSTRAP_SERVERS",
        "STREAM",
    ] {
        assert_eq!(vars[key], bootstrap);
    }
    assert_eq!(vars.len(), 6);
    assert_eq!(
        model.reference_env(&model.resources[3])?,
        BTreeMap::from([
            (
                "ConnectionStrings__queue".into(),
                vars["RABBITMQ_URL"].clone()
            ),
            ("ConnectionStrings__stream".into(), bootstrap),
        ])
    );
    Ok(())
}

#[test]
fn multiple_brokers_suppress_short_keys_and_respect_explicit_bindings() -> Result<()> {
    for (kind, suffix) in [
        (ConnectionKind::RabbitMq, "RABBITMQ_URL"),
        (ConnectionKind::Kafka, "KAFKA_BOOTSTRAP_SERVERS"),
    ] {
        let host = ResourceBuilder::new();
        let provider = |name: &str| {
            host.add_container(name, "broker")
                .connection_kind(kind)
                .connection_string(name.to_owned())
        };
        let one = provider("one");
        let two = provider("two");
        let client = host
            .add_container("client", "worker")
            .reference(one)
            .reference(two);
        let model = host.model();
        let vars = model.reference_env(&model.resources[2])?;
        assert!(!vars.contains_key(suffix));
        assert_eq!(vars[&format!("ONE_{suffix}")], "one".into());
        assert_eq!(vars[&format!("TWO_{suffix}")], "two".into());
        client
            .env(suffix, two)
            .env(format!("ONE_{suffix}"), "manual");
        host.validate()?;
        let model = host.model();
        let vars = model.reference_env(&model.resources[2])?;
        assert_eq!(vars[suffix], "two".into());
        assert!(!vars.contains_key(&format!("ONE_{suffix}")));
        host.add_process("listener", "worker")
            .reference(one)
            .http_endpoint(suffix);
        assert!(host
            .validate()
            .unwrap_err()
            .to_string()
            .contains("already assigned"));
    }
    Ok(())
}

#[test]
fn dotnet_is_detected_by_executable_and_can_be_overridden_per_consumer() -> Result<()> {
    let host = ResourceBuilder::new();
    let api = host.add_process("api", "api").http_endpoint(80);
    let store = host.add_connection_string("app-db");
    for (name, program) in [
        ("one", "dotnet"),
        ("two", "/usr/local/bin/dotnet"),
        ("three", "dotnet.EXE"),
    ] {
        host.add_process(name, program)
            .reference(api)
            .reference(store);
    }
    host.add_container("four", "backend")
        .reference(api)
        .env_style(EnvStyle::DotNet)
        .reference(store);
    host.add_process("five", "dotnet")
        .env_style(EnvStyle::Portable)
        .reference(api)
        .reference(store);
    host.validate()?;
    let model = host.model();
    for consumer in &model.resources[1..5] {
        assert_eq!(
            model.reference_env(consumer)?,
            BTreeMap::from([
                (
                    "services__api__http__0".into(),
                    api.get_endpoint("http").url()
                ),
                (
                    "ConnectionStrings__app-db".into(),
                    EnvValue::Parameter("app-db".into())
                ),
            ])
        );
    }
    let vars = model.reference_env(&model.resources[5])?;
    assert_eq!(vars["APP_DB_URL"], EnvValue::Parameter("app-db".into()));
    assert_eq!(vars["API_URL"], vars["API_HTTP_URL"]);
    assert_eq!(vars.len(), 3);
    Ok(())
}

#[test]
fn portable_key_collisions_and_invalid_exact_bindings_fail_at_validation() {
    for (key, expected) in [
        ("duplicate", "conflict"),
        ("prefix", "conflict"),
        ("port", "already assigned"),
        ("invalid", "invalid environment"),
        ("reserved", "reserved"),
    ] {
        let host = ResourceBuilder::new();
        let api = host.add_process("api", "api").http_endpoint(3000);
        let other = host
            .add_container("db", "database")
            .connection_string("private");
        let client = host
            .add_process("worker", "node")
            .reference_as(api, "my-api");
        match key {
            "duplicate" => client.reference_as(other, "MY_API"),
            "prefix" => client.reference_as(other, "my-api-http"),
            "port" => client.http_endpoint("MY_API_URL"),
            "invalid" => client.env("bad=key", other),
            _ => client.replicas(2).env("TANZANITE_INSTANCE_NAME", other),
        };
        let error = host.validate().unwrap_err().to_string();
        assert!(
            error.contains(expected) && !error.contains("private"),
            "{key}: {error}"
        );
    }
}

#[test]
fn named_endpoint_does_not_replace_a_portable_connection_string() -> Result<()> {
    let host = ResourceBuilder::new();
    let db = host.add_container("store", "db").endpoint("sql", 5432);
    let sql = db.get_endpoint("sql");
    db.connection_string(sql.address());
    host.add_process("client", "node")
        .reference(&sql)
        .reference(db);
    host.validate()?;
    let model = host.model();
    let vars = model.reference_env(&model.resources[1])?;
    assert_eq!(vars["STORE_URL"], sql.address());
    assert_eq!(vars["STORE_SQL_URL"], sql.url());
    Ok(())
}

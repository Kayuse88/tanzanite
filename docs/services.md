# Service integration guide

## Start a Host

```sh
tanzanite doctor
tanzanite new storefront
cd storefront
tanzanite run --no-open
```

The Host uses Microsoft DCP by default. Run `tanzanite doctor --runtime rust` and `tanzanite run --runtime rust --no-open` to use the built-in runtime. Set the project default with `Host::new().runtime(tanzanite::Runtime::Rust)`. See [Choose a runtime](../README.md#choose-a-runtime).

The default `http` template creates a standalone `host/` and a Rust `web/` service with a Dockerfile. Other options are `--template redis` for an authenticated Redis server with persistent data and `--template minimal` for a single startup task. Use `tanzanite init` in an existing Cargo binary package to register that application without changing its source or manifest. An existing `host/` directory is left alone.

Run `tanzanite add` once for each [integration](../crates/README.md#choose-an-integration). For example, `tanzanite add pnpm` and `tanzanite add turbo` enable the two features used by the [monorepo example](../examples/monorepo). Add `javascript` separately for Node.js apps. Use [`tanzanite add testing`](#write-integration-tests) to enable the testing feature in `[dev-dependencies]`.

Add your resource declaration in `host/src/main.rs`. Use `--manifest-path` to disambiguate multiple Hosts. For local SDK development, pass `--sdk-path /path/to/tanzanite` to `new`, `init` and `add`.

To set breakpoints in the Host and its web service, follow [Debug in Zed or VS Code](debugging.md). Start a Tanzanite launch in the storefront directory. The editor connects to the web service automatically.

## Run a Go service

Install the Go SDK and run `tanzanite add go` in your project. The [Hello Go example](../examples/hello-go/README.md) uses a main package in the module root. For a project with several commands, select the one to build with `GoApp::package`.

```rust
use tanzanite::GoApp;

let catalog = host.add_go_app("catalog", GoApp::new("../backend").package("./cmd/catalog"))?
    .http_endpoint("PORT")
    .http_health_check("/health");
host.add_go_app("web", "../web")?
    .http_endpoint("PORT")
    .reference(catalog)
    .wait(catalog);
```

Both servers read their listening port with `os.Getenv("PORT")`. The web app starts after the catalog passes its health check and reads its address with `os.Getenv("CATALOG_URL")`. See [Go apps](../README.md#go-apps) for project paths and toolchain selection.

## Connect to data services

Enable only the integrations your Host uses. Each command adds one feature to the Host manifest.

| Service | CLI command | Cargo feature | Host method |
| --- | --- | --- | --- |
| Redis | `tanzanite add redis` | `redis` | `add_redis` |
| [Valkey](#valkey) | `tanzanite add valkey` | `valkey` | `add_valkey` |
| PostgreSQL | `tanzanite add postgres` | `postgres` | `add_postgres` |
| MySQL | `tanzanite add mysql` | `mysql` | `add_mysql` |
| [MongoDB](#mongodb) | `tanzanite add mongodb` | `mongodb` | `add_mongodb` |
| [Elasticsearch](#elasticsearch) | `tanzanite add elasticsearch` | `elasticsearch` | `add_elasticsearch` |

The following Host uses Redis, PostgreSQL and MySQL with a Rust API.

```toml
[dependencies]
tanzanite = { version = "0.6", features = ["rust", "redis", "postgres", "mysql"] }
```

```rust
use tanzanite::Host;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let host = Host::new();
    let cache = host.add_redis("cache");
    let postgres = host.add_postgres("pg").data_volume();
    let orders = postgres.add_database("orders");
    let inventory = host.add_mysql("mysql").add_database("inventory");

    host.add_rust_app("api", "../api/Cargo.toml")
        .http_endpoint("PORT")
        .reference(cache).wait(cache)
        .reference(orders).wait(orders)
        .reference(inventory).wait(inventory);
    host.build()?.run().await
}
```

| Integration | Default image | Named port | Data directory | URI user |
| --- | --- | --- | --- | --- |
| Redis | `redis:7` | `redis` on 6379 | `/data` | `default` |
| Valkey | `valkey/valkey:8.1` | `valkey` on 6379 | `/data` | `default` |
| PostgreSQL | `postgres:17` | `postgres` on 5432 | `/var/lib/postgresql/data` | `postgres` |
| MySQL | `mysql:8.4` | `mysql` on 3306 | `/var/lib/mysql` | `root` |
| MongoDB | `mongo:8.0` | `mongodb` on 27017 | `/data/db` | `tanzanite` |
| Elasticsearch | `docker.elastic.co/elasticsearch/elasticsearch:9.6.0` | `http` on 9200 | `/usr/share/elasticsearch/data` | `elastic` |

The API gets `CACHE_REDIS_URL`, `REDIS_URL`, `ORDERS_DATABASE_URL` and `INVENTORY_DATABASE_URL`. Read a URI with `std::env::var("ORDERS_DATABASE_URL")?`. The Host escapes passwords for the URI and uses the address visible to each consumer. Waiting on a logical database waits for the parent server's protocol probe. This verifies that the server is listening. Test application credentials and schema access separately.

For PostgreSQL and MySQL, the first `add_database` sets the server image's database variable. Extra names produce initialization SQL for the image. Both mechanisms run on initial creation of the data directory. Adding another name to an existing volume requires a migration. Each name must be a valid identifier of up to 63 ASCII letters and digits with single hyphen or underscore separators. Use `.reference_as(orders, "store")` for a different consumer key. Use `.data_volume_named("orders-data")` to select an exact volume name.

The default secret for `pg` is `pg-password`. Set `TANZANITE_PARAMETER_PG_PASSWORD` or `Parameters__pg-password` to supply it, or use a dedicated secret.

```rust
let password = host.add_secret("orders-login").from_env("ORDERS_PASSWORD");
let pg = host.add_postgres_password("pg", password).data_volume();
```

`add_mysql_password`, `add_mongodb_password` and `add_redis_password` work the same way. Absent an override, the built-in integrations generate a random password. A writable mount or persistent container enables per-Host reuse of the generated value. The Host stores it in a private file under `TANZANITE_DATA_DIR/credentials`, keyed by the canonical Host directory and parameter name. The default data root is `$XDG_DATA_HOME/tanzanite` or `~/.local/share/tanzanite` on Unix, and `%LOCALAPPDATA%\tanzanite` on Windows. Back up or supply credentials separately before moving a Host or sharing a named volume. Deleting the credential file does not reset a database password.

These images and admin credentials are for local development. For production or a shared database, provision least-privilege credentials separately and use `add_connection_string`.

### Valkey

Enable the `valkey` feature to run a [Valkey container](https://hub.docker.com/r/valkey/valkey). The Host generates `sessions-password` for this example. To provide your own secret, use `host.add_valkey_password("sessions", password)`.

```rust
let sessions = host.add_valkey("sessions").data_volume();
host.add_process("api", "./api").reference(sessions).wait(sessions);
```

The API receives the same `redis://default:…@host:port/0` URI in `SESSIONS_VALKEY_URL` and `VALKEY_URL`. Redis and Valkey can coexist with separate default keys. If an existing application expects `REDIS_URL`, bind it explicitly with `.env("REDIS_URL", sessions)`. Both Redis and Valkey must authenticate and reply to `PING` before a waiting consumer starts.

### Elasticsearch

Enable the `elasticsearch` feature to run a single [Elasticsearch node](https://www.docker.elastic.co/r/elasticsearch/elasticsearch) with a 512 MiB JVM heap. The Host generates `search-password` for this example. Use `host.add_elasticsearch_password("search", password)` to supply a secret before creating the data volume.

```rust
let search = host.add_elasticsearch("search").data_volume();
host.add_process("indexer", "./indexer")
    .reference(search)
    .wait(search);
```

The indexer receives an authenticated HTTP URL in `SEARCH_ELASTICSEARCH_URL` and `ELASTICSEARCH_URL`. For the address alone, use `search.get_endpoint("http").url()`. The node uses HTTP Basic authentication over plain HTTP. Keep this development configuration on a trusted local network.

`.wait(search)` calls the authenticated [cluster health API](https://www.elastic.co/docs/api/elasticsearch/operation/operation-cluster-health) and accepts yellow or green. Yellow means all primary shards are available, while a single node may have unassigned replicas. Reusing an initialized volume requires its original credentials.

### MongoDB

Run `tanzanite add mongodb` to enable the integration on your Host. This example connects two processes to different databases on a standalone MongoDB server.

```rust
let mongo = host.add_mongodb("mongo").data_volume();
let documents = mongo.add_database("documents");
let audit = mongo.add_database("audit");

host.add_process("api", "./api").reference(documents).wait(documents);
host.add_process("logger", "./logger").env("MONGODB_URI", audit).wait(audit);
```

The API can pass `DOCUMENTS_MONGODB_URL` or `MONGODB_URL` to its own MongoDB driver. The logger uses its existing `MONGODB_URI` key. A reference to `mongo` itself exports the server URI without selecting a database. A database URI includes [`authSource=admin`](https://www.mongodb.com/docs/manual/reference/connection-string-options/#std-label-authSource) so the driver authenticates the `tanzanite` user in `admin` while reading and writing application data elsewhere.

- The Host generates `mongo-password` and retains it alongside persistent data. To supply a password, run `tanzanite secret set mongo-password` before the first start, set `TANZANITE_PARAMETER_MONGO_PASSWORD`, or pass a secret to `add_mongodb_password`. Changing the value doesn't rotate an existing user's password.
- The [MongoDB image](https://hub.docker.com/_/mongo) uses the first database name as `MONGO_INITDB_DATABASE` for optional initialization scripts. Each logical database is created on its first write, including databases added to an existing volume.
- `.wait(documents)` waits for the server's MongoDB ping. The check verifies readiness independently of application credentials. Use a driver operation to verify authentication and access.

## Connect to message brokers

Run `tanzanite add rabbitmq` or `tanzanite add kafka` in your project to enable each broker independently. To run both, enable both Cargo features on the Host and add the resources before `host.build()?`.

```rust
let queue = host.add_rabbitmq("queue").management_plugin().data_volume();
let events = host.add_kafka("events").data_volume();

host.add_process("worker", "./worker")
    .reference(queue).wait(queue)
    .reference(events).wait(events);
```

The worker can use its own AMQP and Kafka libraries. The Host checks the AMQP handshake and Kafka broker metadata before launching the worker. Use `.reference()` alone if the worker handles retries.

### RabbitMQ

`add_rabbitmq("queue")` uses `rabbitmq:4-management` and the `amqp` endpoint on port 5672. The worker gets an AMQP URI in `RABBITMQ_URL` and `QUEUE_RABBITMQ_URL`. It includes user `tanzanite`, an escaped password and the [encoded default virtual host](https://www.rabbitmq.com/docs/uri-spec) `/%2F`.

- Use `.management_plugin()` to publish the management UI and HTTP API on the `management` endpoint (target port 15672). The management plugin runs inside the image even when the Host does not publish that port.
- To sign in with a known password, run `tanzanite secret set queue-password` **before the first start** or set `TANZANITE_PARAMETER_QUEUE_PASSWORD`. Alternatively, pass a declared secret to `host.add_rabbitmq_password("queue", secret)`.
- By default the Host generates the password and reuses it with persistent data. The volume stores `/var/lib/rabbitmq`. Changing an input later does not update credentials in an initialized RabbitMQ volume.

### Kafka

`add_kafka("events")` runs `apache/kafka:4.2.0` as a single KRaft broker and controller for local development. It uses plaintext listeners without authentication. Pass `KAFKA_BOOTSTRAP_SERVERS` or `EVENTS_KAFKA_BOOTSTRAP_SERVERS` directly to your client as `host:port`. For a custom key, use `.env("BOOTSTRAP_SERVERS", events)`.

The broker uses [separate listeners](https://github.com/apache/kafka/blob/trunk/docker/examples/docker-compose-files/single-node/plaintext/docker-compose.yml) so clients can reconnect to the address in Kafka metadata. Processes use the Host's allocated loopback port for the `kafka` endpoint (target port 9092). Containers use `events.dev.internal:19092` during a Host run and `events:19092` in [Compose](compose.md). Only the host listener is published.

Use `.data_volume()` to keep `/var/lib/kafka/data` across runs. Each Host session allocates a new advertised port, so the builder rejects `ContainerLifetime::Persistent` and multiple replicas for this broker.

## Environment variables by consumer

The Host resolves references for each process or container. Clients read environment variables with their usual language APIs. They can keep using their own database drivers and HTTP libraries. Enable the `python`, `redis` and `postgres` features on the Host for this example.

```rust
let catalog = host.add_process("catalog", "./catalog").http_endpoint("PORT");
let cache = host.add_redis("cache");
let orders = host.add_postgres("pg").add_database("orders");

host.add_python_app("worker", "../worker", "main.py")?
    .reference(catalog)
    .reference(cache)
    .reference(orders)
    .wait(orders);

host.add_process("backend", "dotnet").arg("Backend.dll")
    .reference(catalog)
    .reference(cache)
    .reference(orders);
```

| Reference | Portable | .NET |
| --- | --- | --- |
| `.reference(catalog)` | `CATALOG_URL`, `CATALOG_HTTP_URL` | `services__catalog__http__0` |
| `.reference(cache)` | `CACHE_REDIS_URL`, `REDIS_URL` | `ConnectionStrings__cache` |
| `.reference(sessions)` | `SESSIONS_VALKEY_URL`, `VALKEY_URL` | `ConnectionStrings__sessions` |
| `.reference(search)` | `SEARCH_ELASTICSEARCH_URL`, `ELASTICSEARCH_URL` | `ConnectionStrings__search` |
| `.reference(orders)` | `ORDERS_DATABASE_URL`, `DATABASE_URL` | `ConnectionStrings__orders` |
| `.reference(documents)` | `DOCUMENTS_MONGODB_URL`, `MONGODB_URL` | `ConnectionStrings__documents` |
| `.reference(queue)` | `QUEUE_RABBITMQ_URL`, `RABBITMQ_URL` | `ConnectionStrings__queue` |
| `.reference(events)` | `EVENTS_KAFKA_BOOTSTRAP_SERVERS`, `KAFKA_BOOTSTRAP_SERVERS` | `ConnectionStrings__events` |
| `.reference_as(orders, "order-store")` | `ORDER_STORE_DATABASE_URL`, `DATABASE_URL` | `ConnectionStrings__order-store` |

The Python worker can use `os.environ["DATABASE_URL"]`. Go services use `os.Getenv("DATABASE_URL")`, Node.js services use `process.env.DATABASE_URL` and Rust services use `std::env::var("DATABASE_URL")?`. A .NET app can look up `configuration.GetConnectionString("orders")`. The provider exports a URI or, for Kafka, a bootstrap address. Use a compatible driver or supply a custom connection string.

- **Style selection.** Rust, Go, Python, JavaScript and their workspace tools use `EnvStyle::Portable`, as do generic processes and containers. Launching `dotnet` or `dotnet.exe` with `add_process` selects `EnvStyle::DotNet`, including when the executable has an absolute path. Set `.env_style(tanzanite::EnvStyle::DotNet)` on a container running .NET, or `.env_style(tanzanite::EnvStyle::Portable)` on a process that expects uppercase names.
- **Names and aliases.** An alias applies to one consumer. Use ASCII letters and digits with optional single `-` or `_` separators. Portable names convert letters to uppercase, replace hyphens with underscores and prefix a leading digit with `_`. Use distinct aliases if two names would generate the same key. Custom and external connection strings use `<NAME>_URL` in portable mode. On a custom provider, pair `.connection_string(...)` with `.connection_kind(tanzanite::ConnectionKind::Database)` or `.connection_kind(tanzanite::ConnectionKind::Redis)` to opt into the built-in naming conventions.
- **Endpoints.** A portable reference to a service exposes one `<NAME>_<ENDPOINT>_URL` per selected endpoint. The short `<NAME>_URL` selects the only endpoint or prefers the endpoint named `https`, then `http`. With several other names the Host omits the short key. An exported connection string takes precedence for references to the whole service. To import a specific endpoint, use `.reference(catalog.get_endpoint("http"))`.
- **Multiple connections.** The Host supplies the short key `DATABASE_URL` for a single PostgreSQL or MySQL connection and `REDIS_URL` for a single Redis connection. The same rule applies independently to `VALKEY_URL`, `ELASTICSEARCH_URL`, `MONGODB_URL`, `RABBITMQ_URL` and `KAFKA_BOOTSTRAP_SERVERS`. When referencing multiple connections of one kind, use the named variables or set a default explicitly. In the [data services example](#connect-to-data-services), both databases have their own named URL. To pick the default, add `.env("DATABASE_URL", orders)` on the API.
- **Exact keys.** Use `.env("APP_REDIS", cache)`, `.env("ORDERS_DSN", orders)` or `.env("BACKEND", catalog)` to match an existing app. Explicit keys take precedence over generated keys. You can omit `.reference()` if the application only needs the explicit values.
- **Startup.** Use `.wait()` separately to delay startup until a dependency is ready. [Compose](compose.md) uses the same variable names and resolves addresses on its own network.

## Control startup and lifetime

```rust
use std::time::Duration;
use tanzanite::{OtlpProtocol, ResourceEvent};

let worker = host.add_process("worker", "./worker")
    .http_endpoint("PORT")
    .replicas(3)
    .explicit_start()
    .http_health_check("/ready")
    .health_interval(Duration::from_secs(5))
    .health_timeout(Duration::from_secs(1))
    .health_retry_interval(Duration::from_millis(300))
    .health_retries(2)
    .otel_protocol(OtlpProtocol::Grpc)
    .on(ResourceEvent::Ready, |ctx| async move {
        println!("{} is ready", ctx.status.name);
        Ok(())
    })
    .command("report", |ctx| async move {
        println!("{} instances", ctx.replicas);
        Ok(())
    });
host.add_process("consumer", "./consumer").reference(worker).wait_start(worker);
```

```sh
tanzanite ps --json
tanzanite start worker
tanzanite logs worker-1 --follow
tanzanite command worker report
tanzanite restart worker
```

- `explicit_start()` leaves a service stopped until a Start request. Dependent resources wait without consuming their startup timeout. Independent services proceed. `wait_start()` requires every instance to be running. `wait()` also checks health and published endpoints.
- Mark a process or session container with `run_to_completion()` to run it once. A dependent with `wait_completion(task)` starts only after the task exits with code 0. See the [container migration example](../README.md#health-checks-and-startup-dependencies).
- The runtime assigns a single published address per endpoint and balances connections across instances. Replicated processes need dynamic port variables. Use `TANZANITE_REPLICA_INDEX` (zero based) or `TANZANITE_INSTANCE_NAME` (e.g. `worker-1`) to identify a replica. The Host runs the health probes against all instances. Group logs label each line with the instance name. Use `tanzanite logs worker-1` for an individual stream. Stop, Start and Restart apply to the group. Built-in data stores, persistent containers and startup tasks cannot be replicated.
- A failed check enters `Checking` for the configured retry count. Only a successful set of checks allows dependent workloads to start.
- Register hooks for `Starting`, `Started`, `Ready`, `Stopping`, `Stopped` or `Completed`. The Host invokes them in declaration order per logical resource. `Completed` follows a successful startup task. Shutdown detaches persistent containers. Callbacks should finish within the resource timeout.
- Commands accept an authenticated request for a registered name and run in the Host. A service accepts one operation at a time. A command has access to its status snapshot. Keep secrets out of diagnostics. Choose a lowercase DNS label distinct from `start`, `stop` and `restart`.
- On Unix, `host.add_process("echo", "cat").interactive()` enables stdin for that one service. Use the console or `tanzanite send echo "hello"` to write one UTF-8 line of at most 511 bytes. This is a line-oriented pipe. Terminal control sequences, interactive containers and PTYs are outside its scope. Enable it only for programs you trust with input from the dashboard and CLI.

## Resolve logical HTTP URLs

For ordinary HTTP requests a consumer can pass `CATALOG_URL` directly to its existing client. For logical URLs in Rust, enable the `http` feature on the consumer and disable the default `host` feature.

```toml
[dependencies]
tanzanite = { version = "0.6", default-features = false, features = ["http"] }
```

```rust
let client = tanzanite::discovery::HttpClient::new()?;
let response = client.get("https+http://catalog/products?limit=10").await?;
```

A consumer that calls `.reference(catalog)` can address it through its logical name. `https+http` permits fallback to HTTP if the HTTPS endpoint is absent or unreachable. A certificate verification failure ends the request. Use `https` alone when encrypted transport is required. The resolver accepts portable names such as `CATALOG_HTTPS_URL` and indexed names such as `services__catalog__https__0` and `services__catalog__https__1`. A portable endpoint takes precedence over indexed entries for the same endpoint. The resolver rotates candidates within each scheme and keeps the path and query. A regular HTTP error response is returned immediately. Use `service_urls`, `resolve` or `resolve_all` to integrate another client. `Resolver::from_pairs` accepts explicit configuration for tests. Replicas share one public address.

To select one endpoint by name, use the [Aspire named endpoint syntax](https://aspire.dev/fundamentals/service-discovery/#named-endpoints). For example, declare `.endpoint("admin", "ADMIN_PORT").endpoint_scheme("admin", "https")` on the `catalog` process and reference `catalog.get_endpoint("admin")` from the consumer. The URI `https://_admin.catalog/health` selects `CATALOG_ADMIN_URL` or `services__catalog__admin__0`. The resolver never substitutes the default HTTPS endpoint for a missing named endpoint.

## Use local HTTPS

```rust
let catalog = host.add_process("catalog", "./catalog")
    .https_endpoint("HTTPS_PORT")
    .dev_certificate()
    .http_health_check("/health");
host.add_process("api", "./api").reference(catalog).wait(catalog);
```

The server must load the PEM paths in `TANZANITE_TLS_CERT` and `TANZANITE_TLS_KEY` and serve HTTPS on the assigned port. The Host generates a local CA and a separate private key for each opted-in server. Only the server gets that key. Consumers referencing a certificate-enabled server receive `TANZANITE_CA_CERT` and a default `NODE_EXTRA_CA_CERTS`. Health checks, `discovery::HttpClient` and `TestApp` use this CA. Other clients must configure their own trust explicitly.

Certificates last at most seven days. Files are scoped to the session, including read-only container mounts. The container receives read-only mounts for its own TLS files under `/run/tanzanite`. The Host keeps the files under a private session directory. A persistent container cannot use a session-only certificate. The Host leaves operating system and browser trust stores unchanged.

## Write integration tests

Use `tanzanite` and `tanzanite-cli` 0.5.1 or later. Run `tanzanite add testing` from the Host project. The CLI enables `testing` on the same `tanzanite` dependency under `[dev-dependencies]`. With Cargo resolver 2 or later, normal builds leave the test helpers disabled. The feature enables `host` even with default features disabled.

To enable the feature manually, use the same SDK version in both dependency sections.

```toml
[dependencies]
tanzanite = "0.6.0"

[dev-dependencies]
tanzanite = { version = "0.6.0", features = ["testing"] }
```

When migrating from `tanzanite-testing`, remove the old dev dependency and replace `use tanzanite_testing::{Host, TestApp};` with the import below. For a local checkout, use the same SDK path in both dependency sections.

Build a fresh Host for each test. The background API starts the selected runtime with isolated controls, skips browser startup and keeps the process's signal handlers intact.

```rust
use tanzanite::{testing::TestApp, Host, Runtime};

#[tokio::test]
async fn health() -> anyhow::Result<()> {
    let host = Host::new().runtime(Runtime::Rust);
    host.add_process("api", "./api")
        .http_endpoint("PORT")
        .http_health_check("/health");
    let app = TestApp::start(host).await?;
    let result = app.get("api", "/health").await;
    app.shutdown().await?;
    assert!(result?.status().is_success());
    Ok(())
}
```

Use `TestApp::launch(application)` for a prebuilt model. The `get` helper selects the `https` endpoint when available and otherwise uses `http`. `status`, `resources`, `endpoint`, `logs`, `command`, `start_resource`, `stop_resource` and `restart_resource` use the live application. `wait("api", Duration::from_secs(10))` waits for readiness after a manual start. The in-process `app.connection_string("orders")?` resolves a service, an external connection string or a uniquely named logical database to a local client URI. For duplicate database names, use `app.database_connection_string("pg", "orders")?`. Keep these values out of test logs because they include credentials. Dropping the fixture requests cancellation. Await `shutdown()` to verify resource cleanup before the Tokio runtime exits.

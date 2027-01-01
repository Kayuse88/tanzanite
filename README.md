# Tanzanite

Tanzanite runs local development services from a Rust program called a *Host*. In the Host, you describe which processes and containers to start, which ports they need, and which services must be ready first. The CLI builds the Host and runs it with the [built-in Rust runtime or Microsoft Developer Control Plane (DCP)](#choose-a-runtime). From a second terminal, you can inspect the assigned addresses and stream each service's logs.

For example, a Rust API can wait for Redis and receive its connection address through an environment variable. A process-only Host can also run a single HTTP server, as in the walkthrough below.

## Install from crates.io

```sh
cargo install tanzanite-cli --locked
tanzanite --version
```

From a checkout, run the HTTP example from the workspace root. The Host starts the service and opens the local dashboard in your default browser.

```sh
cargo run -p hello-http
```

With the CLI installed, you can also use `tanzanite run --manifest-path examples/hello-http/Cargo.toml`. See the [standalone Host walkthrough](crates/README.md#run-your-first-host) for a new project.

## Choose a runtime

The default `host` feature of `tanzanite` includes both runtime adapters. Keep the same resource declarations, dashboard, health checks and CLI commands when you switch. Choose a runtime for one launch from the workspace root.

```sh
tanzanite run --runtime rust --manifest-path examples/hello-http/Cargo.toml
tanzanite run --runtime microsoft --manifest-path examples/hello-http/Cargo.toml
```

To set a project default, select the runtime when creating the Host.

```rust
use tanzanite::{Host, Runtime};

let host = Host::new().runtime(Runtime::Rust);
```

The CLI flag takes priority over `TANZANITE_RUNTIME`, followed by the Host setting. Both accept `rust` (alias `native`) and `microsoft` (aliases `go`, `dcp`). Without a selection, the Host uses `Runtime::Microsoft`. An invalid setting or a startup error stops the run. The Host never switches runtimes on failure. Direct launches and test fixtures also honor the environment variable. For example, run `TANZANITE_RUNTIME=rust cargo run -p hello-http` in a POSIX shell.

**Rust** runs the control plane inside the Host. For process-only applications it requires no DCP executable, NuGet download or container engine. A packaged CLI skips DCP extraction as well. The runtime exposes Tanzanite's existing controls and dashboard without starting a Microsoft DCP API server. It retains the most recent 1 MiB each of stdout and stderr per instance in memory. Restarting a workload starts a new log history.

For containers with the Rust runtime, install and start a local Docker or Podman engine with its CLI on `PATH`. Tanzanite looks for Docker first, then Podman. Set `TANZANITE_CONTAINER_RUNTIME=docker` or `TANZANITE_CONTAINER_RUNTIME=podman` to select one explicitly. The `rust` Cargo feature enables `add_rust_app()` to build Cargo projects and is independent of the runtime choice.

**Microsoft** starts Microsoft's Go-based Developer Control Plane (DCP) **0.27.3**. An explicit `TANZANITE_DCP_PATH` takes priority, followed by the copy in a [packaged CLI](#run-a-packaged-release), then `dcp` on `PATH`. If none is available, the Host downloads the official package from NuGet on the first run for a [supported platform](#build-a-release-package). It verifies the pinned SHA-256, version and commit before use and reuses the verified package offline. Set `TANZANITE_DCP_AUTO_INSTALL=0` to prevent downloads. A configured or installed DCP with the wrong version produces an error.

Use `tanzanite doctor --runtime rust` or `tanzanite doctor --runtime microsoft` to check the local tools. Without a flag, `doctor` uses `TANZANITE_RUNTIME` or the Microsoft default. It does not run your Host to inspect its builder settings.

For existing projects, see [Upgrade from 0.4](crates/README.md#upgrade-from-04). The CLI recognizes both `host/Cargo.toml` and `apphost/Cargo.toml`. Use `--manifest-path` to select a specific Host in a workspace with multiple candidates.

## Create a project

```sh
tanzanite doctor
tanzanite new storefront
cd storefront
tanzanite run
```

Run `tanzanite init` inside an existing Cargo binary package to add a Host. `tanzanite add postgres` enables the `postgres` feature on the Host’s `tanzanite` dependency. See the [service integration guide](docs/services.md) for the HTTP, Redis and minimal templates, local SDK paths and test fixtures.

## Run a packaged release

The Hello HTTP example needs stable Rust and Cargo. Each platform package includes the CLI and DCP **0.27.3**. Download the archive and matching `.sha256` file for your [platform](#build-a-release-package) from [GitHub Releases](https://github.com/Kayuse88/tanzanite/releases). Verify the checksum before extracting the archive and running `tanzanite` (`tanzanite.exe` on Windows). For example, on Apple Silicon, run `shasum -a 256 -c tanzanite-aarch64-apple-darwin.tar.gz.sha256` in the download directory.

To build the package from a checkout, use Python 3 and the Rust toolchain for your platform. The following commands run from the repository root on Apple Silicon. For other platforms, choose a target from the [release target table](#build-a-release-package).

```sh
python3 scripts/package_cli.py --target aarch64-apple-darwin
mkdir -p target/tanzanite-bin
tar -xzf dist/tanzanite-aarch64-apple-darwin.tar.gz -C target/tanzanite-bin
./target/tanzanite-bin/tanzanite run --manifest-path examples/hello-http/Cargo.toml
```

Leave the Host running. In a second terminal at the repository root, list the resources.

```sh
./target/tanzanite-bin/tanzanite ps
```

Find the `http` endpoint in the `web` row. If it reads `http=127.0.0.1:51342`, use the commands below, replacing the example port with the one from your session.

```sh
curl http://127.0.0.1:51342/
./target/tanzanite-bin/tanzanite logs web
```

The response is `Hello from Tanzanite!`, and the server logs show `GET /`. Use `logs web --follow` to stream new output. If you have several runs in the workspace, pass `--run <id>` to `ps` or `logs`. Press Ctrl+C in the first terminal to stop the session. Containers explicitly configured as persistent can keep running.

## Control one resource

Once the Host prints `Application ready`, open **Resources** in the dashboard or use a second terminal. For the HTTP example, these commands control just `web`.

```sh
tanzanite stop web
tanzanite ps
tanzanite start web
tanzanite restart web
```

Use **Stop** or **Restart** for a running service and **Start** for a stopped or exited service. The CLI also works with `--no-dashboard`. Select a specific Host with `--manifest-path <path>` or a specific run with `--run <id>`.

The Host keeps the published endpoint addresses and leaves other resources running. Clients may see connection failures while a dependency is down. Start any stopped dependencies first. If you configure a resource with `.wait(service)`, the service must also be healthy before you can start or restart that resource. A restart uses the prepared executable and checks readiness again. It skips project builds and one-off startup tasks. Stopping a service keeps its last console output available until the next start.

Starting or restarting a container may recreate it. Use a [named volume or bind mount](#container-storage-and-lifetime) for files that must survive replacement.

## Use with coding agents

Install the bundled [Tanzanite skill](docs/agents.md) for Codex with `tanzanite skill install` or for Claude Code with `tanzanite skill install --agent claude`. Add `--global` for a user installation. Preview it with `tanzanite skill show`.

```sh
tanzanite sessions --json
tanzanite run --detach --runtime rust --no-dashboard --json
```

Use the returned run ID with `tanzanite wait web --run <id> --json`, `tanzanite logs web --tail 20 --run <id> --json` and `tanzanite shutdown --run <id> --json`. See the [JSON command reference](docs/agents.md#read-results) for streaming output and failure handling.

## Debug in Zed or VS Code

Start one **Tanzanite** launch in either [editor extension](extensions/README.md) to debug the Host and its local Rust, Go, Node.js and Python services together. Both Rust DCP and Microsoft DCP use the same resource declarations. Each replica gets a child session that reconnects when you restart the resource. No `.debug()` calls or Tanzanite CLI installation are needed.

- In **VS Code**, install the [TypeScript extension](extensions/vscode/README.md). Choose **Tanzanite** in Run and Debug or run **Tanzanite: Attach to Running Target**.
- In **Zed**, install the [Rust extension](extensions/zed/README.md). Use the **Tanzanite** adapter in [debug.json](extensions/zed/examples/debug.json) and run **debugger: start**.

For Go services, install Delve (`dlv`) and use a Host and editor extension with Go support. See the [debugging guide](docs/debugging.md) for language debugger requirements, the Hello HTTP walkthrough, manual native attach and the optional CLI adapter.

## Local dashboard

The Host serves a [local dashboard](dashboard/README.md) on a dynamically assigned loopback port. Local service runs open a browser automatically. CI, SSH, Linux sessions without a display and runs containing only startup tasks skip the browser by default. The full **Dashboard** URL printed at startup includes a token for inspecting the session, controlling resources and stopping the Host. Keep it private. The dashboard shuts down with the Host.

| Command | Behavior |
| --- | --- |
| `tanzanite run` | Start the Host with the defaults above |
| `tanzanite run --no-open` | Keep the dashboard available without opening a browser |
| `tanzanite run --open` | Enable the dashboard and force the browser to open |
| `tanzanite run --no-dashboard` | Disable the dashboard and keep collecting OpenTelemetry |

The default `host` feature of `tanzanite` includes the compiled SvelteKit UI and the HTTP server. No Node.js installation is required to run them.

### Direct launches and process environment

Running `host.run().await` directly uses the same dashboard and runtime defaults. Cargo supplies the package directory for `cargo run -p <package>`. When launching a binary directly in a debugger, use the Host project directory as the working directory or set `TANZANITE_HOST_DIR`. The Host discovers its Cargo workspace so the CLI can find the session for `ps` and `logs`.

The Host supplies local processes with `TANZANITE_RUN_ID`, `TANZANITE_RESOURCE_NAME`, `TANZANITE_HOST_DIR`, its compatibility alias `TANZANITE_APPHOST_DIR`, and `TANZANITE_WORKSPACE`. Microsoft DCP also supplies the selected `TANZANITE_DCP_PATH`. The Host sets `OTEL_SERVICE_NAME` and OTLP/HTTP exporter defaults using a dedicated loopback port. Only runs with the dashboard enabled supply the token-free `TANZANITE_DASHBOARD_URL`. Explicit resource settings, listening-port variables and existing exporter settings take precedence. Use `.otel_protocol(OtlpProtocol::Grpc)` for the local gRPC receiver. Dockerfile workloads also get a dedicated telemetry tunnel by default. Opt in to that tunnel on an image-based container with `.otel()`.

## Query OpenTelemetry

Enable instrumentation and an OTLP exporter in each service. The Host collects telemetry even with `--no-dashboard` or `TANZANITE_DASHBOARD=0`. Telemetry queries require the CLI and Host SDK version 0.6.0 or later.

```sh
tanzanite otel logs api --severity error --since 5m
tanzanite otel traces api --errors-only --limit 10 --json
tanzanite otel spans --trace-id 1234567890abcdef1234567890abcdef
tanzanite otel metrics api --name http.server.request.duration.mean
```

The optional service argument matches the exported `service.name`, which defaults to the resource name. Omit it to query all services. A trace includes spans from every participating service in the selected window. Copy the `traceId` from a trace summary into `otel spans --trace-id` or `otel logs --trace-id` to follow one request. Use `tanzanite logs api` for console output.

Use `--name` to match an exact metric series. Histograms expose `.count` and, when a mean is available, `.mean`. The count point includes any distribution buckets in JSON output.

All four commands support `--run <id>`, `--manifest-path <path>`, `--json`, `--since` (such as `30s`, `5m` or `1h`) and `--limit` (1–2,000). They show the latest 100 matches in chronological order by default. A span query by trace ID defaults to 2,000. The Host writes redacted records to a private SQLite database per run. Set `TANZANITE_HISTORY=0` to keep only the live, in-memory database. See [OpenTelemetry configuration and limits](dashboard/README.md#send-opentelemetry).

### Run history

Open [Run history](dashboard/README.md#review-earlier-runs) in the current dashboard to inspect a previous run in read-only mode. Choose **Back to live** to return to the running application.

To share a time window, open **Session actions** or **Run details** and choose [Export telemetry](dashboard/README.md#share-telemetry). Use **Import telemetry** to inspect a Tanzanite ZIP or JSON file locally. The imported view preserves span events, links and metric exemplars without writing to the Host's history.

Use `tanzanite history` in the Host project, or pass `--manifest-path path/to/host/Cargo.toml`. Copy a run ID from the list to inspect it even after the Host stops. No dashboard or running application is required.

```sh
tanzanite history --json
tanzanite history pin "$id"
tanzanite ps --run "$id"
tanzanite logs api --run "$id" --source stderr --tail 50
tanzanite otel traces --run "$id" --since 10m --errors-only --json
```

For a historical run, `--since` counts back from the end of that run. Saved records support the same filters as live sessions. Without `--run`, commands continue to select live sessions only. Resource control, stdin and `logs --follow` require a live session. Use `tanzanite sessions` to find active Hosts.

By default the Host records runs even with `--no-dashboard`. Each canonical Host package directory has its own history in `TANZANITE_DATA_DIR/runs/<host-id>/<run-id>/run.sqlite3`. An interrupted run retains the last committed telemetry and resource snapshot. Its approximate end time comes from the database modification time.

At shutdown the Host keeps pinned runs and the ten most recent unpinned finished runs, including failures. Cleanup skips active sessions and open recordings. Pin a finished run in **Run history** or with `tanzanite history pin "$id"`. Use `tanzanite history unpin "$id"` to make it eligible for cleanup at the next shutdown. Both commands work offline.

The snapshot records the last observed resource state before teardown. It omits resource actions, interactive input, credentials, process arguments and environment variables. At shutdown the Host also captures up to 1 MiB per instance for each of stdout and stderr from the latest launch. Console capture is best effort and may be incomplete if the runtime exits abruptly or its streams time out.

Records are local and unencrypted. The Host masks declared secrets before storage, but application output can contain other sensitive data. Keep the data directory private. Set `TANZANITE_HISTORY=0` before starting the Host to disable disk recording for that run.

## Define a Host

A Host is a Rust binary that depends on `tanzanite`. The default `host` feature includes `add_process()` for executables and `add_container()` for container images. Enable the `rust` feature to register Cargo projects.

```toml
[dependencies]
anyhow = "1"
tanzanite = { version = "0.6", features = ["rust"] }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

This Host starts Redis and waits for it to accept connections before launching the API. The API reads the Redis address from `CACHE_URL` using `std::env::var("CACHE_URL")?`.

```rust
use anyhow::Result;
use tanzanite::Host;

#[tokio::main]
async fn main() -> Result<()> {
    let host = Host::new();
    let cache = host
        .add_container("cache", "redis:7")
        .endpoint("redis", 6379)
        .tcp_health_check("redis");
    cache.connection_string(cache.get_endpoint("redis").address());

    host.add_rust_app("api", "../api/Cargo.toml")
        .http_endpoint("PORT")
        .reference(cache)
        .wait(cache)
        .http_health_check("/ping");

    host.build()?.run().await
}
```

With Docker or Podman running, launch this example using `tanzanite run --manifest-path examples/redis-api/host/Cargo.toml` from the repository root. Run `tanzanite ps` to find the API's `http` address. A request to `/ping` at that address returns `PONG` from Redis. [Redis API example](examples/redis-api)

`add_process()` and `add_container()` return copyable resource handles. You can keep several handles, configure them in any order and pass the same handle to multiple consumers. Both `reference(cache)` and `wait(cache)` above refer to a single container.

### Build and run

Use `host.run().await` as a shortcut for `host.build()?.run().await`. To inspect the validated model before starting services, split the last line of the example into two steps.

```rust
let app = host.build()?;
assert_eq!(app.model().resources.len(), 2);
app.run().await
```

`build()` consumes the Host, validates the declarations and returns an `Application`. Its `model()` method borrows the finalized declarations. During configuration, `host.model()` returns an owned snapshot that stays unchanged as you add resources. Compiling registered Rust and Go projects, opening the dashboard and starting the runtime all wait until `run()`.

`tanzanite run` builds and launches the Host. The Host builds the projects registered with `add_rust_app()` before starting the runtime. The runtime launches the executable reported by Cargo directly, so `tanzanite ps` shows the service process PID. The Host resolves manifest paths relative to its working directory. By default, each service runs in the directory containing its manifest. To select a workspace member or binary, use an expression such as `host.add_rust_app("jobs", tanzanite::RustApp::new("../Cargo.toml").package("backend").bin("worker"))`.

### Built-in data services

Choose each data service independently. This example uses Redis and PostgreSQL with a Rust API. For MySQL, enable `mysql` and call `host.add_mysql("sql")`. See the [feature list](crates/README.md#choose-an-integration) for all integrations.

```toml
[dependencies]
tanzanite = { version = "0.6", features = ["rust", "redis", "postgres"] }
```

```rust
use tanzanite::Host;

let host = Host::new();
let cache = host.add_redis("cache");
let server = host.add_postgres("postgres").data_volume();
let database = server.add_database("appdb");
host.add_rust_app("api", "../api/Cargo.toml")
    .reference(cache).wait(cache)
    .reference(database).wait(database);
host.build()?.run().await
```

The API receives `CACHE_REDIS_URL` and `APPDB_DATABASE_URL`. Since it references one Redis server and one database, it also receives `REDIS_URL` and `DATABASE_URL`. The PostgreSQL and MySQL integrations create logical databases when their data directories are first initialized. These integrations register protocol checks and generated secret inputs. See [Connect to data services](docs/services.md#connect-to-data-services) for password overrides and storage locations.

For [MongoDB](docs/services.md#mongodb), enable the `mongodb` feature with `tanzanite add mongodb`. The worker gets `DOCUMENTS_MONGODB_URL` and `MONGODB_URL`. MongoDB creates the database on the first write.

```rust
let mongo = host.add_mongodb("mongo").data_volume();
let documents = mongo.add_database("documents");
host.add_process("worker", "./worker")
    .reference(documents)
    .wait(documents);
```

For [Elasticsearch](docs/services.md#elasticsearch) and [Valkey](docs/services.md#valkey), enable the `elasticsearch` and `valkey` features independently. The worker receives `ELASTICSEARCH_URL` and `VALKEY_URL`. Use a Redis-compatible client for the Valkey URI.

```rust
let search = host.add_elasticsearch("search").data_volume();
let sessions = host.add_valkey("sessions");
host.add_process("worker", "./worker")
    .reference(search).wait(search)
    .reference(sessions).wait(sessions);
```

### Message brokers

Enable `rabbitmq` and `kafka` independently with `tanzanite add rabbitmq` and `tanzanite add kafka`.

```rust
let queue = host.add_rabbitmq("queue").management_plugin();
let events = host.add_kafka("events").data_volume();
host.add_process("worker", "./worker")
    .reference(queue).wait(queue)
    .reference(events).wait(events);
```

The worker receives an authenticated AMQP URI in `RABBITMQ_URL` and a Kafka bootstrap address in `KAFKA_BOOTSTRAP_SERVERS`. See [Connect to message brokers](docs/services.md#connect-to-message-brokers) for management credentials, volumes and listener addresses.

### Container storage and lifetime

This Host uses a named volume for Redis data and reads an existing `redis.conf` file from the Host package directory. It leaves Redis running when the Host exits.

```rust
use tanzanite::{ContainerLifetime, Host};

let host = Host::new();
let cache = host.add_container("cache", "redis:7")
    .volume("myapp-redis-data", "/data")
    .bind_mount_read_only("redis.conf", "/etc/redis/redis.conf")
    .lifetime(ContainerLifetime::Persistent)
    .entrypoint("redis-server")
    .args(["/etc/redis/redis.conf", "--appendonly", "yes"])
    .endpoint("redis", 6379)
    .tcp_health_check("redis");
```

| Method | Behavior |
|---|---|
| `.volume(name, target)` | Create or reuse an engine volume under the exact name supplied. Use a project-specific name to avoid sharing data across projects. |
| `.bind_mount(source, target)` | Mount an existing file or directory. Relative sources resolve from the Host package directory at launch. Writes affect the host filesystem. |
| `.volume_read_only(name, target)` and `.bind_mount_read_only(source, target)` | Prevent writes through this mount. |
| `.entrypoint(executable)` | Override the image entrypoint with a single executable. |
| `.arg(value)` and `.args(values)` | Append literal arguments in order, preserving spaces. Supplying arguments replaces the image's default command. These methods also work on processes. |

Each mount needs a unique absolute container path below `/`. The builder validates mount targets, volume names and commands during `build()`. The Host checks bind sources before launching or replacing a container.

**Session** is the default lifetime. The container is removed when the Host exits. Named volumes and bind-mounted files survive with either lifetime.

**Persistent** keeps a running container available for reuse across Host sessions. The engine name is `tanzanite-<resource>-<host-id>`, where the ID comes from the canonical Host directory. A shared discovery network with a persistent member is also retained. Microsoft DCP can recreate the container if its configuration changes. The Rust runtime reuses only containers it owns with matching settings. If the configuration or runtime changes, check the existing container and preserve any required data before removing or replacing it. Published service addresses belong to the current Host session, so use `.reference()` or check `tanzanite ps` on each run.

Use `tanzanite stop cache` while the Host is running to stop Redis explicitly. After the Host exits, use Docker or Podman to manage leftover containers, networks and volumes.

### Build images, scale and control services

```rust
use tanzanite::ResourceEvent;

let api = host.add_dockerfile("api", "../api")
    .dockerfile("Dockerfile.dev")
    .build_arg("PROFILE", "dev")
    .http_endpoint(8080)
    .replicas(3)
    .explicit_start()
    .on(ResourceEvent::Ready, |ctx| async move {
        println!("{} is ready", ctx.status.name);
        Ok(())
    })
    .command("report", |ctx| async move {
        println!("{} replicas", ctx.replicas);
        Ok(())
    });
host.add_process("worker", "./worker").reference(api).wait_start(api);
```

Use `tanzanite start api` to launch all replicas. The runtime balances connections through a shared address. Run `tanzanite ps --json` for replica states and commands, `tanzanite logs api-1` for one stream and `tanzanite command api report` to run the registered callback. For input on Unix, mark a single process `.interactive()` and use `tanzanite send <name> <line>` or the console. See [Control startup and lifetime](docs/services.md#control-startup-and-lifetime).

### Declare and retrieve endpoints

Use `.endpoint("redis", 6379)` to declare a named endpoint and `.get_endpoint("redis")` to get a reference to it. The number is the **target port** on which the service listens. The runtime assigns a separate loopback address and host port for local clients.

| Endpoint name | Fixed target port for a process or container | Dynamic target port for a local process |
| --- | --- | --- |
| `http` | `.http_endpoint(8080)` | `.http_endpoint("PORT")` |
| `https` | `.https_endpoint(8443)` | `.https_endpoint("HTTPS_PORT")` |
| `sql` | `.endpoint("sql", 5432)` | `.endpoint("sql", "SQL_PORT")` |

A string target names the environment variable that receives the assigned port. The process must read that variable and listen on the supplied port. Existing calls to `.listen_tcp("sql", "SQL_PORT")` also work.

The HTTP and HTTPS helpers set the endpoint name to `http` or `https`, which determines the URL scheme. Other names default to `tcp`. For a custom name, use `.endpoint("admin", 8443).endpoint_scheme("admin", "https")`. The scheme controls discovery URLs and dashboard links. Use [`.dev_certificate()`](docs/services.md#use-local-https) to supply a session-local certificate and key. The service must load them and serve TLS itself.

### Service discovery and references

Use `.reference()` to pass connection details to a process, container or startup task. Use a separate [wait](#health-checks-and-startup-dependencies) when the consumer needs the service to be ready at launch. Services can reference each other without introducing a startup cycle.

```rust
let api = host.add_process("api", "./api")
    .http_endpoint("PORT")
    .http_health_check("/ready");

host.add_process("web", "./web")
    .reference(api)
    .wait(api);
```

The Host sets `API_URL` and `API_HTTP_URL` on `web` to a URL such as `http://127.0.0.1:50123`. The published address stays the same across restarts within the run. Each application can read the environment directly, without a Tanzanite dependency.

| Client | Read the URL |
| --- | --- |
| Rust | `std::env::var("API_URL")?` |
| Go | `os.Getenv("API_URL")` |
| JavaScript or TypeScript | `process.env.API_URL` |
| Python | `os.environ["API_URL"]` |
| .NET launched with `dotnet` | `configuration["services:api:http:0"]` |

Rust, Go, JavaScript, Python and generic workloads use `EnvStyle::Portable`. For `add_process` with a `dotnet` or `dotnet.exe` executable, the Host selects `EnvStyle::DotNet` and supplies `services__api__http__0`. Choose a style explicitly on the consumer with `.env_style(tanzanite::EnvStyle::DotNet)`, for example when .NET runs inside a container. See [environment variables by consumer](docs/services.md#environment-variables-by-consumer) for multiple databases, aliases and overrides.

| Consumer configuration | Environment supplied by the Host in portable mode |
| --- | --- |
| `.reference(api)` or `.reference("api")` | `API_HTTP_URL` and `API_URL` for the HTTP service above. |
| `.reference(cache)` in the Redis API example | `CACHE_URL` contains the custom connection string exported with `.connection_string(...)`. The built-in `add_redis` integration supplies a Redis URI instead. |
| `.reference(cache.get_endpoint("redis"))` | `CACHE_REDIS_URL` and `CACHE_URL` contain the selected endpoint URL even when the provider exports a connection string. |
| `.reference_as(cache.get_endpoint("redis"), "store")` | `STORE_REDIS_URL` and `STORE_URL` select the same endpoint under a consumer-local alias. |
| `.env("DB_ADDR", cache.get_endpoint("redis").address())` | `DB_ADDR` contains `host:port`. Endpoint references also provide `.host()`, `.port()` and `.url()`. Explicit `.env()` settings take precedence over generated variables. |

Local processes receive a published loopback address. Containers reach other containers at `<resource>.dev.internal:<target-port>` and local processes through `host.tanzanite.internal:<assigned-port>`. The Host creates a shared network for the participating containers only when a container consumes an endpoint. Treat those containers as peers on the same network. Microsoft DCP may download and build an image for its first tunnel. The Rust runtime routes connections through the local container network gateway.

The optional [Rust URI resolver](docs/services.md#resolve-logical-http-urls) reads portable and indexed addresses and rotates requests within a scheme. Enable `tanzanite`'s `http` feature for `discovery::HttpClient::new()?.get("https+http://api/products").await?`. Use `https` alone to require TLS.

### Parameters, secrets and reference expressions

Declare inputs once in the Host. Pass their handles to `.env()` or combine them with endpoint values using `expr!()`. This example reads `DB_PASSWORD` from the Host environment and gives both the database and the API the same password.

```rust
use tanzanite::{expr, Host};

let host = Host::new();
let user = host.add_parameter("db-user").default("app");
let password = host.add_secret("db-password").from_env("DB_PASSWORD");
let db = host.add_container("db", "postgres:17")
    .env("POSTGRES_USER", user)
    .env("POSTGRES_PASSWORD", password)
    .endpoint("sql", 5432)
    .tcp_health_check("sql");

let sql = db.get_endpoint("sql");
db.connection_string(expr!(
    "Host=", sql.host(), ";Port=", sql.port(),
    ";Username=", user, ";Password=", password,
));

host.add_process("api", "./api").reference(db).wait(db);
```

The API receives the custom connection string in `DB_URL`. A local process gets the published loopback address. A container on the discovery network gets `db.dev.internal` and port `5432`. Expressions may contain other expressions. They concatenate their parts literally. Choose values compatible with the target format or handle quoting and escaping for that format. For incremental assembly, use `ReferenceExpression::new().append("server=").append(sql.address())`.

| Declaration | First environment key | Fallback key |
|---|---|---|
| `host.add_parameter("db-user")` | `TANZANITE_PARAMETER_DB_USER` | `Parameters__db-user` |
| `host.add_secret("db-password")` | `TANZANITE_PARAMETER_DB_PASSWORD` | `Parameters__db-password` |
| `host.add_connection_string("orders")` | `TANZANITE_CONNECTION_STRING_ORDERS` | `ConnectionStrings__orders` |

`.from_env("KEY")` replaces both lookup keys. The Host validates names and references at `build()`, then reads every declared input once at the beginning of `run()`, before preparing projects or starting the runtime. For local secrets and external connection strings, the Host checks the [local secret store](#manage-local-secrets) after the environment and before the declared fallback. Ordinary parameters only use the environment and declared fallback. A missing required input fails startup.

- `.default("app")` supplies a literal if the source is absent. Keep credentials out of source code.
- `.optional()` supplies an empty string for an absent value. Secrets and external connection strings otherwise reject empty values.
- `.generate()` on a secret creates a URL-safe value from 32 random bytes if the source is absent. All consumers and restarts share it for that run. Ordinary generated parameters change on the next run. The built-in data integrations reuse generated credentials for persistent data. See [storage and credential scope](docs/services.md#connect-to-data-services).

To connect to an existing service, declare its connection string without starting another process or container.

```rust
let orders = host.add_connection_string("orders").from_env("ORDERS_DSN");
host.add_process("worker", "./worker")
    .reference_as(orders, "store");
```

The worker receives `STORE_URL`. An external connection has no workload to wait for. Use `.env("DATABASE_URL", orders)` to choose a different variable name.

**Secret handling.** The Host removes declared source keys from the environment inherited by workloads and maps values to consumers explicitly. Tanzanite masks exact and URI-encoded secret and external connection string values as `***` in console output, startup task logs, status messages and telemetry text. This cannot cover fragments or application-specific encodings. The Host, build tools, container engine and workloads that receive the values can access plaintext. Avoid logging credentials and treat engine diagnostics as private.

### Manage local secrets

Local secret storage requires the CLI and Host SDK version 0.6.0 or later. From your project directory, use the exact, case-sensitive name passed to `add_secret` or `add_connection_string`. For `host.add_secret("db-password").from_env("DB_PASSWORD")`, save `db-password`. If `DB_PASSWORD` is set at startup, it takes precedence.

```sh
tanzanite secret set db-password
tanzanite secret set orders --from-env ORDERS_DSN
tanzanite secret generate signing-key
tanzanite secret list --json
tanzanite secret get db-password
tanzanite secret remove signing-key
```

- `set` saves or replaces a value through a hidden terminal prompt. Use `--stdin` with a pipe or `--from-env VARIABLE` to copy an environment variable. With `--json`, use one of these noninteractive inputs. Standard input strips one trailing LF or CRLF. Values must be nonempty UTF-8 without NUL and at most 64 KiB. The CLI rejects positional values.
- `generate` saves a persistent URL-safe value from 32 random bytes. Use `--force` to replace an existing value. Changing a stored password does not change an initialized database's password.
- `list` returns names and `get` checks whether a local entry exists. Neither prints values. These commands inspect the local store independently of the running Host, environment variables and generated database credentials.
- Use `--manifest-path path/to/host/Cargo.toml` to select a Host. All commands support `--json` and the alias `secrets`. Changes apply at the next Host launch, including `cargo run`. Restarting an individual resource keeps the current session's values.

**Storage.** The CLI stores development values in a plaintext file under `TANZANITE_DATA_DIR/secrets/<host-id>/secrets.json`. The ID comes from the canonical Host package directory, so moving the Host selects a different store. The data directory defaults to `$XDG_DATA_HOME/tanzanite` or `$HOME/.local/share/tanzanite` on Unix and `%LOCALAPPDATA%\tanzanite` on Windows. On Unix the secret directories use mode `0700` and files use `0600`. Keep this directory private and outside source control. Use separate credentials for deployment. The [Compose commands](docs/compose.md#supply-inputs) skip this development store.

### Health checks and startup dependencies

The [Redis example](examples/redis-api/host/src/main.rs) checks the Redis port and the API's `/ping` response. Run `tanzanite stop cache` to see the API stay **Running** while its health changes to **Unhealthy**. Run `tanzanite start cache` to restore it. The Resources page and `tanzanite ps` show the latest result and failure reason. The Host keeps checking after startup and leaves running dependents alone when a check fails.

| Host API | When the dependent can start |
| --- | --- |
| `.wait_tcp(endpoint)` | The named backend port accepts a TCP connection. This is a one-time check on each launch. |
| `.wait_start(service)` | Every instance is running, regardless of health. |
| `.wait(service)` | The runtime reports the service running, its endpoints are published and every configured check is healthy. Without checks, only the running state and published endpoints are required. |
| `.wait_completion(task)` | A process or container marked with `.run_to_completion()` has exited with code 0. Failure stops startup and the Host cleans up the session. |

Pass a resource handle directly to `.wait()` or `.wait_completion()`. Resource names and owned references from `.resource_ref()` also work. Passing an endpoint to `.wait()` selects the owning service. Use `.wait_tcp()` to check only that endpoint. The Host validates wait targets and rejects cycles before building any registered projects.

For example, a migration container and a local API both read the database address from `DB_ADDR`. The Host resolves the address separately for each network. The migration waits for the database's HTTP readiness check, and the API starts only after the migration succeeds.

```rust
let db = host.add_process("db", "./database")
    .endpoint("sql", 5432)
    .endpoint("admin", 8081)
    .endpoint_scheme("admin", "http")
    .http_health_check_on("admin", "/ready");
let sql = db.get_endpoint("sql");

let migration = host.add_container("migrate", "example/migrate:1")
    .env("DB_ADDR", sql.address())
    .wait(db)
    .run_to_completion();

host.add_process("api", "./api")
    .env("DB_ADDR", sql.address())
    .http_endpoint("PORT")
    .http_health_check("/health")
    .wait(db)
    .wait_completion(migration);
```

Standalone tasks such as builds run in declaration order before services. A task that waits on a resource, consumes an endpoint address or is the target of `.wait_completion()` runs alongside the services according to its dependencies. Only explicit waits delay a dependent. An address reference by itself supplies configuration as soon as the runtime allocates the address.

Both `add_container` and `add_dockerfile` support tasks. Keep the default `ContainerLifetime::Session` so each Host session runs its own container. Tasks use one instance and cannot expose ports or declare health checks. Restarting a dependent service reuses successful task results for the current session.

#### Configure a check

- `http_health_check("/health")` sends a GET to the endpoint named `http`, or to the only endpoint on the service. Use `http_health_check_on("admin", "/ready")` for another endpoint. HTTP 2xx responses pass. The Host skips redirects and proxies.
- `tcp_health_check("sql")` periodically opens a connection to the named backend port.
- `health_check(name, callback)` accepts an async callback returning `tanzanite::HealthStatus` or `tanzanite::HealthReport`. It receives the resource name and a map of backend socket addresses. Use nonblocking operations and keep credentials out of report messages.

```rust
use tanzanite::HealthReport;

host.add_process("worker", "./worker")
    .health_check("index", |_| async {
        if tokio::fs::try_exists("data/index.ready").await.unwrap_or(false) {
            HealthReport::healthy()
        } else {
            HealthReport::degraded("Waiting for the local index")
        }
    });
```

Checks run in parallel with a two-second timeout per check. Customize the policy per resource with `.health_interval(duration)`, `.health_timeout(duration)`, `.health_retry_interval(duration)` and `.health_retries(count)`. The Host repeats them two seconds after a healthy result and retries after 500 ms otherwise. **Checking**, **Degraded** and **Unhealthy** all block readiness. The Host prints `Application ready` after automatically started services reach readiness and their startup tasks succeed. Explicit-start services and their dependents can be brought up later. Checks run even with `--no-dashboard`.

### Go apps

Run `tanzanite add go` or enable the `go` feature on the Host. Install the Go SDK and make `go` available on `PATH`. To try the [Hello Go example](examples/hello-go/README.md), run `cargo run -p hello-go` from the repository root with Go 1.22 or later.

```rust
use tanzanite::GoApp;

let api = host.add_go_app("api", "../api")?
    .http_endpoint("PORT")
    .http_health_check("/health");
host.add_go_app("worker", GoApp::new("../jobs").package("./cmd/worker"))?
    .reference(api)
    .wait(api);
```

Pass a project directory, `go.mod`, `go.work` or a single `.go` file. The Host resolves paths from its working directory. For a module or workspace, use `.package(...)` to select one main package relative to the project directory. The default is `.`. Use `GoApp::executable` to select a different Go toolchain.

At local startup the Host runs `go build` once per resource. Replicas and resource restarts reuse that executable until the Host exits. Restart the Host to rebuild after editing Go code. The app runs in the project directory by default. Use `.cwd(...)` to change its working directory and `.arg(...)` to pass application arguments.

### JavaScript apps

Enable the `javascript` feature to run a Node.js file directly or run a script from a project's `package.json`. The `bun`, `pnpm`, `yarn` and `turbo` features are independent of `javascript` and of each other.

Project paths are relative to the Host working directory. Both methods support `.http_endpoint()`, `.https_endpoint()`, `.env()`, `.arg()`, and `.wait_tcp()`.

```rust
host.add_node_app("api", "../api", "server.mjs")?
    .http_endpoint("PORT");
host.add_javascript_app("frontend", "../frontend", "dev")?
    .http_endpoint("PORT");
```

Both methods use `node` from `PATH`. When you run a Node.js file directly, `tanzanite ps` shows the app's PID. Package scripts use `node --run` from Node.js 22 or later, and `ps` shows the script runner's PID. If you rely on work performed by npm's `prestart` or `poststart` hooks, include it explicitly in the target script. For projects with external dependencies, install them first with the project's package manager. [Node.js script execution rules](https://nodejs.org/api/cli.html#--run)

#### Bun and Yarn

Enable the `bun` or `yarn` feature to run package scripts with the project's package manager. Pass a directory containing `package.json` to run a script there, or select a workspace member as shown below. Install the project's dependencies before starting the Host.

```rust
use tanzanite::{BunWorkspace, YarnWorkspace};

let web = BunWorkspace::new("../frontend").filter("@acme/web");
host.add_bun_script("web", web, "dev")?.http_endpoint("PORT");

let api = YarnWorkspace::new("../backend").package("@acme/api");
host.add_yarn_script("api", api, "start")?.http_endpoint("PORT");
```

- With **Bun**, chain `.filter()` calls to select packages by pattern. To run an installed binary, pass the package directory to `host.add_bun_exec("lint", "../frontend/packages/web", "eslint")?.arg(".")`. It uses `bun x --no-install`. [Bun workspace filters](https://bun.com/docs/pm/filter), [Bun executable options](https://bun.com/docs/pm/bunx)
- With **Yarn**, `.package()` selects one workspace by its exact package name for both `add_yarn_script()` and `add_yarn_exec()`. To run a project-pinned Yarn CLI, pass its path to `.executable()`, for example `.executable(".yarn/releases/yarn-4.10.3.cjs")`. [Yarn workspace commands](https://yarnpkg.com/cli/workspace)

### Python apps

Enable the `python` feature on the Host’s `tanzanite` dependency. Use `add_python_app()` to run a file or `add_python_module()` to run a module with `python -m`. Both methods run in the project directory and accept ports, environment variables, and arguments in the same way as other process resources.

```rust
host.add_python_app("api", "../api", "server.py")?
    .http_endpoint("PORT");
host.add_python_module("jobs", "../backend", "workers.jobs")?
    .arg("--once");
```

By default, Tanzanite uses the interpreter in the project's `.venv`. If no virtual environment exists, it uses `python3` on Unix or `python.exe` on Windows from `PATH`. An explicitly configured interpreter takes precedence. On Unix, for example, you can pass `tanzanite::PythonProject::new("../api").interpreter("env/bin/python")` in place of the project directory. Relative interpreter paths resolve from that project directory. Install any package dependencies in the selected environment before running the app. [Python virtual environments and interpreters](https://docs.python.org/3/library/venv.html#how-venvs-work)

### Use pnpm and Turborepo in a monorepo

Enable `turbo` to register a workspace and run each app as its own Host resource. Each app gets independent ports, logs, restarts and a debugger session. The Host resolves the workspace directory relative to its own working directory.

```rust
let frontend = host.add_turbo_workspace("frontend", "../frontend")?.install();
let api = frontend.add_app("api", "@demo/api")?.http_endpoint("PORT");
frontend.add_app("web", "@demo/web")?
    .http_endpoint("PORT")
    .reference(api)
    .wait_tcp(api.get_endpoint("http"));
```

`add_app` selects the package's `dev` task. Use `frontend.add_task("web", "@demo/web", "start")?` for another task. Keep one server per call. In `turbo.json`, include `PORT` and `API_URL` in the web task's `passThroughEnv`. A shared `^build` prerequisite can stay in Turbo's task graph. The [Node debugger](docs/debugging.md#debug-workspace-apps) waits for the requested package script.

To run package scripts directly, use `add_workspace` with the matching feature. For example, enable `pnpm` and select pnpm explicitly as follows.

```rust
use tanzanite::PackageManager::Pnpm;

let packages = host.add_workspace("packages", "../frontend")?
    .package_manager(Pnpm)
    .install();
packages.add_app("admin", "@demo/admin")?.http_endpoint("PORT");
```

The same `.package_manager(Pnpm)` override works on a Turbo workspace. It selects the installer while Turbo continues to run the task graph using the repository's Turbo configuration. For direct scripts, `add_pnpm_workspace(name, root)` is shorthand for `add_workspace(name, root)?.package_manager(Pnpm)`.

| Package manager | Detection when the root `package.json` omits `packageManager` | Feature for direct scripts |
| --- | --- | --- |
| `Pnpm` | `pnpm-workspace.yaml` or `pnpm-lock.yaml` | `pnpm` |
| `Yarn` | `yarn.lock` | `yarn` |
| `Bun` | `bun.lock` or `bun.lockb` | `bun` |
| `Npm` | `package-lock.json` or `npm-shrinkwrap.json` | `javascript` |

An explicit selection takes precedence over the root `packageManager` field (for example, `"pnpm@12.18.0"`). When that field is absent, conflicting markers require an explicit selection. With no markers the default is npm. The Host uses the package manager on `PATH`. On Windows the installer expects a native `.exe`. A Turbo workspace needs only the `turbo` feature.

#### Install dependencies once at the workspace root

`.install()` opts into running the selected manager's `install` command before local startup. Only workspaces with registered apps or tasks participate. The first managed run installs dependencies, including a local Turbo executable on a fresh checkout. Declaring, building or publishing the Host model never runs the installer.

Apps using the same canonical root share one installation. Concurrent Hosts sharing the Tanzanite cache also share a per-root lock. Subsequent starts reuse a successful install until the package manager, package manifests, lockfiles, tracked package manager settings or presence of dependency directories changes. A failed or interrupted install stops startup and is retried on the next run. Changes are checked at Host startup. To manage installation yourself, omit `.install()` and run a command such as `pnpm install --frozen-lockfile` at the root.

#### Run individual pnpm commands and Turbo tasks

Enable the `pnpm` and `turbo` features for this example. pnpm selects a package in a workspace and runs a command in it. For example, you can select a Python service and run it with `pnpm exec python3 server.py`. Turborepo uses the repository's task graph and cache. [pnpm filtering](https://pnpm.io/filtering), [Turborepo task configuration](https://turborepo.dev/docs/reference/configuration)

| Host API | Purpose |
| --- | --- |
| `add_pnpm_script(name, workspace, script)` | Run a script in the selected package with `pnpm run` |
| `add_pnpm_exec(name, workspace, command)` | Invoke an executable in the selected package with `pnpm exec` |
| `add_turbo_build(name, workspace, task)` | Register a one-off Turbo task and return its handle for `wait_completion()` |
| `add_turbo_task(name, workspace, task)` | Register a long-running Turbo task, such as a dev server, as a process |

```rust
use tanzanite::{PnpmWorkspace, TurboWorkspace};

let web = TurboWorkspace::new("..").filter("@tanzanite/web");
host.add_turbo_build("build-web", web.clone(), "build")?;

let package = PnpmWorkspace::new("..").filter("@tanzanite/api");
let python = if cfg!(windows) { "python.exe" } else { "python3" };
let api = host.add_pnpm_exec("api", package, python)?
    .arg("server.py")
    .http_endpoint("PORT");
host.add_turbo_task("web", web, "dev")?
    .http_endpoint("PORT")
    .reference(api)
    .wait_tcp(api.get_endpoint("http"));
```

The standalone `build-web` task runs before both services. To let the API start during the build, save the handle returned by `add_turbo_build(...)?` as `assets` and add `.wait_completion(assets)` to the web service.

Workspace paths are relative to the Host working directory. Both integrations support multiple calls to `.filter()` and pass the selectors to the respective tool unchanged. pnpm requires `pnpm-workspace.yaml`, and Turbo requires `turbo.json` or `turbo.jsonc`. Add `PORT` and `API_URL` to the dev task's `passThroughEnv` so the web server receives its port and the API URL. Register each server that needs a port as its own Host resource with a package filter so you can inspect it individually with `ps` and `logs`. The PID belongs to the command the runtime launches.

To register a one-off pnpm script, use `host.add_pnpm_script("lint", workspace, "lint")?.run_to_completion();`. This standalone task runs before services start. Use [startup dependencies](#health-checks-and-startup-dependencies) to run a task after a service becomes ready. If the Host defines only one-off tasks, it cleans up the session and exits after the last task finishes. [Example with a Python API and a Node.js web app](examples/monorepo/README.md)

Tanzanite disables pnpm's `verifyDepsBeforeRun` for direct `pnpm run` and `pnpm exec` calls and passes the setting to Turbo builds and dev servers. This skips per-package dependency checks and prevents automatic install attempts when dependencies are out of date. If a dependency is missing, the command may fail when it tries to find a module or executable. A `pnpm install` explicitly called by a package script still runs. [pnpm dependency checks before running scripts](https://pnpm.io/settings/build#verifydepsbeforerun)

Turbo 2.10 and later pass through `pnpm_config_verify_deps_before_run` by default, including in strict mode. For repositories using an earlier version, add this variable to `globalPassThroughEnv` in `turbo.json`. [Example configuration](examples/monorepo/turbo.json), [Turbo 2.10.0 default passthrough list](https://github.com/vercel/turborepo/blob/v2.10.0/crates/turborepo-env/src/lib.rs)

## Test and publish an application

- Run [`tanzanite add testing`](docs/services.md#write-integration-tests) to enable the `testing` feature in dev-dependencies. Use `tanzanite::testing::TestApp` for an isolated Host with status, logs, an HTTP client, resource controls and explicit teardown.
- Run `tanzanite publish` to generate `artifacts/compose/compose.yaml` and `.env.example` without launching the application or resolving credentials. Processes require `.publish_image(...)` or `.publish_dockerfile(...)`. To use different arguments in the container, set [`.publish_args(...)`](docs/compose.md#choose-process-arguments).
- Check the generated configuration with `tanzanite deploy --dry-run`. Run `tanzanite deploy` to build and start the project in the selected Docker context. Use `tanzanite down` to remove the deployment and keep its data volumes. See the [Compose guide](docs/compose.md) for inputs, readiness and cleanup.

## Workspace

| Path | Purpose |
| --- | --- |
| `crates/tanzanite` | Host, application model, Rust runtime, Microsoft DCP adapter, telemetry, embedded dashboard, Compose, [integration tests](docs/services.md#write-integration-tests) and optional [integrations](crates/README.md#choose-an-integration) |
| `crates/tanzanite-cli` | Project creation, diagnostics, debugging, resource control, Compose publication and deployment |
| [`dashboard`](dashboard/README.md) | SvelteKit source and build tooling for the embedded dashboard |
| [`examples/hello-http`](examples/hello-http/README.md) | Run an HTTP server without Docker and inspect its assigned address and request logs |
| [`examples/hello-go`](examples/hello-go/README.md) | Build a Go HTTP service and check readiness at `/health` |
| [`examples/hello-javascript`](examples/hello-javascript/README.md) | Run a server using Node.js's built-in HTTP module through a package script |
| [`examples/hello-python`](examples/hello-python/README.md) | Run an HTTP server built with the Python standard library |
| [`examples/monorepo`](examples/monorepo/README.md) | Run a Python API with pnpm, then build the shared and web packages and start the dev server with Turbo |
| `examples/redis-api` | Run a Redis container and a Rust HTTP API |

## Build a release package

To build a release package on an Apple Silicon machine, run the command below from the repository root. You need Python 3, Cargo, and the corresponding Rust target and linker.

```sh
python3 scripts/package_cli.py --target aarch64-apple-darwin
```

The packaging script downloads version 17.0.0 of the Microsoft NuGet package for the target, as pinned in the lockfile. It verifies the package's SHA-256 checksum and checks the DCP version and commit listed in the SBOM. It embeds the platform-specific DCP binaries, helper executables, licenses, and notices in the CLI. The script produces `dist/tanzanite-<target>.tar.gz` and its corresponding `.sha256` file. The archive also includes the notices under `licenses/dcp/`. [DCP package lockfile](crates/tanzanite/dcp-packages.lock.json)

| Platform | Release targets |
| --- | --- |
| macOS | `aarch64-apple-darwin`, `x86_64-apple-darwin` |
| Linux (glibc) | `aarch64-unknown-linux-gnu`, `x86_64-unknown-linux-gnu` |
| Linux (musl) | `x86_64-unknown-linux-musl` |
| Windows | `aarch64-pc-windows-msvc`, `x86_64-pc-windows-msvc` |

Windows cross-compilation also supports the corresponding `*-pc-windows-gnullvm` targets.

## Publish a release

| Trigger | Workflow | What runs |
| --- | --- | --- |
| Pull request or push to `main` | [CI](.github/workflows/ci.yml) | Rust formatting, individual feature checks, Clippy, workspace tests with all features, packaging tests and release notes tests. The dashboard runs its checks, tests and build in parallel. |
| **Actions → Package and release Tanzanite → Run workflow** | [Package and release](.github/workflows/package.yml) | Release notes preview, workspace and packaging tests, a crates.io dry run, and a Host smoke test for each of the seven CLI archives. Nothing is published. |
| Push a stable version tag such as `v0.6.0` | [Package and release](.github/workflows/package.yml) | The same package checks, followed by publication to crates.io and GitHub Releases. |

### One-time setup

GitHub issues a [job token](https://docs.github.com/en/actions/concepts/security/github_token) for the release. The crates.io job uses [Trusted Publishing](https://crates.io/docs/trusted-publishing) to obtain a short-lived token. Leave repository and environment secrets empty for this workflow.

1. In [GitHub environments](https://github.com/Kayuse88/tanzanite/settings/environments), create `crates-io`. Under **Deployment branches and tags**, choose **Selected branches and tags**, add a **Tag** rule for `v*.*.*` and save it. To approve each release manually, enable **Required reviewers**. Limit who can create, move or delete release tags with a [tag ruleset](https://github.com/Kayuse88/tanzanite/settings/rules).
2. As a crate owner, open **Settings → Trusted Publishing** for each crate below. Add a publisher with these values. The environment field binds the publisher to the GitHub protection rules, so fill it in even though the form marks it optional.

| crates.io field | Value |
| --- | --- |
| Publisher | GitHub |
| Repository owner | `Kayuse88` |
| Repository name | `tanzanite` |
| Workflow filename | `package.yml` |
| Environment name | `crates-io` |

Configure both packages on the settings pages for [tanzanite](https://crates.io/crates/tanzanite/settings) and [tanzanite-cli](https://crates.io/crates/tanzanite-cli/settings). New crates need a first manual publication before registration.

### Write and preview release notes

Use [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/) for direct commits and PR titles. Write a short description for users, such as `feat(cli): show resource ports` or `fix(dashboard): keep the selected resource after a refresh`. The [release notes generator](scripts/release_notes.cjs) turns these into plain bullet points grouped by scope.

To open with a short overview, add a one-line `Release-summary:` footer to the `chore(release)` commit. Otherwise the notes open with a count of the published entries by type.

```text
chore(release): bump workspace to 0.6.0

Release-summary: Debug Rust, Node.js and Python services in VS Code or Zed and query telemetry from the CLI.
```

- The [release workflow](.github/workflows/package.yml) includes `feat`, `fix`, `perf`, `docs` and `revert`. Unscoped entries appear under **General**. A `refactor` appears only when breaking. Other types and plain subjects are omitted.
- Mark **Breaking changes** with `!` or a `BREAKING CHANGE:` footer. They appear first. The footer text follows the title, so use it to explain how to upgrade, for example `BREAKING CHANGE: Replace wait_for with wait.` Indent continuation lines.
- The workflow reads first-parent history since the preceding stable `vMAJOR.MINOR.PATCH` tag, or the full first-parent history for the first release. For a regular merge, keep the conventional PR title in the default merge message. For a squash merge, use it as the commit subject. For a rebase, use conventional commit subjects. Only the first qualifying entry per PR in the rendered order appears.
- Each entry links to the merged PR and its author, or to the original commit for direct pushes. No per-release files or extra secrets are required.

Run the packaging workflow manually to preview the result in the **Generate release notes** job summary.

### Release a version

Update the workspace version, internal dependency versions and `Cargo.lock` together. Include any [rebuilt dashboard assets](dashboard/README.md#verify-and-update-the-embedded-ui). From the reviewed commit on `main`, push a stable `vMAJOR.MINOR.PATCH` tag matching every publishable crate. For example, for version `0.6.0`, run

```sh
git tag -a v0.6.0 -m "Tanzanite v0.6.0"
git push origin refs/tags/v0.6.0
```

After all archives and checksums pass verification, the workflow publishes registered crates in dependency order. The final job creates a GitHub Release with generated notes, seven CLI archives and seven checksums once both crates are on crates.io and match the packaged checksums.

When a release adds new crates, the **Publish to crates.io** job lists the unregistered names and waits up to 15 minutes after publishing their existing dependencies. For the [first publication](https://crates.io/docs/trusted-publishing), use an authenticated Cargo client from a clean checkout of the exact tagged commit with the workflow's Rust version. Run `cargo publish --locked --registry crates-io -p <new-crate>` for each listed crate in dependency order. Keep the local credential out of repository secrets and configure Trusted Publishing for subsequent versions.

If an upload fails or first registration takes longer, use **Re-run failed jobs** on the original run. The crates.io job skips versions with identical checksums and stops on a yanked version or a checksum mismatch. Keep the original tag in place.

## Development settings and tests

Packaged releases work with the default settings. You can use the following settings for troubleshooting or building from source.

| Setting | Purpose |
| --- | --- |
| `TANZANITE_RUNTIME` | Selects `rust` or `microsoft` for local runs and integration tests. See [Choose a runtime](#choose-a-runtime). |
| `TANZANITE_CONTAINER_RUNTIME` | Selects `docker` or `podman` for containers in the Rust runtime. |
| `TANZANITE_DCP_PATH` | Sets an explicit executable path for Microsoft DCP. |
| `TANZANITE_DCP_AUTO_INSTALL` | Set to `0` to prevent downloading DCP on a cache miss. Defaults to `1`. |
| `TANZANITE_DLV_PATH` | Select the Delve executable for Go debugging. Defaults to `dlv` on `PATH`. |
| `TANZANITE_CACHE_DIR` | Overrides the user-specific cache directory for the bundled DCP and the Host’s verified NuGet package. Defaults to `~/Library/Caches/tanzanite` on macOS, `$XDG_CACHE_HOME/tanzanite` or `~/.cache/tanzanite` on Linux, and `%LOCALAPPDATA%\tanzanite` on Windows. |
| `TANZANITE_DATA_DIR` | Sets the private, absolute data directory for [local secrets](#manage-local-secrets), persistent generated integration credentials and initialization SQL for persistent containers. |
| `TANZANITE_RUNTIME_DIR` | Sets the user-specific absolute path for session registration files for running Hosts. |
| `TANZANITE_RESOURCE_TIMEOUT_SECS` | Sets the timeout for network setup, each service or dependency-linked task including waits, and each resource command. Defaults to 120 seconds per operation. Standalone pre-start tasks have no time limit. |
| `TANZANITE_TUNNEL_BASE_IMAGE` | Overrides the base image DCP uses to build its container-to-host tunnel client. Leave unset to use the DCP default. |
| `TANZANITE_HISTORY` | Set to `0` to disable persistent run history. Live telemetry remains available. Defaults to `1`. |
| `TANZANITE_DASHBOARD` | Set to `0` to disable the dashboard. The Host continues to collect telemetry. Defaults to `1`. |
| `TANZANITE_DASHBOARD_OPEN` | Set to `0` to suppress the browser or `1` to force it open. Unset uses [local dashboard defaults](#local-dashboard). CLI flags override environment settings. |

```sh
cargo test --workspace --all-features --locked
python3 -m unittest discover -s scripts
TANZANITE_TEST_ARCHIVE="$PWD/dist/tanzanite-aarch64-apple-darwin.tar.gz" \
  cargo test --locked -p tanzanite-cli --test bundle_smoke -- --ignored
```

The package smoke test first checks that a Host configured for Rust starts without extracting DCP. It exercises both runtimes with a process-only Host, checking startup, JSON status, custom commands, logs, stdin on Unix and shutdown. It also moves the CLI to another directory and runs it again to verify that it reuses the DCP cache.

With Go 1.22 or later, test service discovery across a restart using two main packages in one module. Set `TANZANITE_RUNTIME=rust` to run the same test with the built-in runtime.

```sh
cargo test --locked -p tanzanite --features testing,go --test go -- --ignored
```

With pnpm 12 and Turbo 2.10 or later, you can verify how many times dependencies are installed. The tests count installation hooks for direct and nested pnpm commands, Turbo builds, Host restarts and a changed package manifest. They cover both manual installation and shared `.install()` workspaces. The pnpm and Redis tests use the debug CLI built by Cargo by default. Set `TANZANITE_DCP_PATH` to use an installed DCP, or `TANZANITE_TEST_CLI` to test a packaged CLI instead. Turbo is resolved from `PATH` unless you supply `TANZANITE_TEST_TURBO`.

```sh
TANZANITE_DCP_PATH=/absolute/path/to/dcp TANZANITE_TEST_TURBO=/absolute/path/to/turbo \
  cargo test --locked -p tanzanite-cli --test pnpm_install -- --ignored
```

The Redis, container options and container discovery tests need a running container engine with `redis:7` already pulled. Set `TANZANITE_TEST_ENGINE` to the engine the runtime is using so the tests can inspect the containers. With Microsoft DCP the discovery test also builds a tunnel client. For an offline build set `TANZANITE_TUNNEL_BASE_IMAGE=redis:7` to reuse the local image. For Docker Desktop, run the following commands.

```sh
docker pull redis:7
TANZANITE_TEST_CLI="$PWD/target/tanzanite-bin/tanzanite" TANZANITE_TEST_ENGINE=docker \
  cargo test --locked -p tanzanite-cli --test redis_e2e -- --ignored
TANZANITE_TEST_ENGINE=docker cargo test --locked -p tanzanite --all-features --test container_options -- --ignored
TANZANITE_TEST_ENGINE=docker cargo test --locked -p tanzanite --all-features --test container_discovery -- --ignored
```

Run the process integration tests for cleanup, startup tasks, environment injection, secret masking and dashboard lifecycle. The pinned DCP test specifically exercises Microsoft DCP. Prefix the Host and CLI tests with `TANZANITE_RUNTIME=rust` to exercise the built-in runtime.

```sh
cargo test --locked -p tanzanite --all-features --lib dcp::pinned_dcp -- --ignored
cargo test --locked -p tanzanite --all-features --test startup_tasks --test environment --test health_dependencies -- --ignored
cargo test --locked -p tanzanite --all-features --test discovery -- --ignored
cargo test --locked -p tanzanite-cli --test dashboard --test otel --test secret -- --ignored --test-threads=1
```

The `testing` feature's integration tests exercise replica traffic, interactive stdin on Unix, manual startup, TLS verification, Dockerfile builds and multiple logical databases. Run a single data service test with the corresponding feature and [container image](docs/services.md#connect-to-data-services). The broker tests use `rabbitmq:4-management` and `apache/kafka:4.2.0`. The separate HTTPS test uses `caddy:2-alpine`.

```sh
cargo test --locked -p tanzanite --features testing,http --test session -- --ignored --skip http_worker --skip tls_worker
cargo test --locked -p tanzanite --features testing --test containers -- --ignored container_task
cargo test --locked -p tanzanite --features testing,redis --test containers -- --ignored data_services
cargo test --locked -p tanzanite --features testing,valkey --test valkey -- --ignored
cargo test --locked -p tanzanite --features testing,elasticsearch --test elasticsearch -- --ignored
cargo test --locked -p tanzanite --features testing,postgres --test containers -- --ignored data_services
cargo test --locked -p tanzanite --features testing,mysql --test containers -- --ignored data_services
cargo test --locked -p tanzanite --features testing,mongodb --test mongodb -- --ignored
cargo test --locked -p tanzanite --features testing,rabbitmq --test rabbitmq -- --ignored
cargo test --locked -p tanzanite --features testing,kafka --test kafka -- --ignored
cargo test --locked -p tanzanite --features testing --test containers -- --ignored non_root_https
cargo test --locked -p tanzanite --all-features --lib all_grpc_services -- --ignored
```

### Debug a CLI integration test

Build the test harness with debug symbols and copy the executable path printed by Cargo.

```sh
cargo test --locked -p tanzanite-cli --test pnpm_install --no-run
```

Launch that executable in your Rust debugger with arguments `--ignored --exact pnpm_and_turbo_reuse_one_workspace_install`. Set the same DCP and Turbo environment variables as in the Cargo command above. In LLDB, set a breakpoint where the test reads the installation log.

```text
rust-lldb -- /path/to/pnpm_install-test-binary --ignored --exact pnpm_and_turbo_reuse_one_workspace_install
(lldb) breakpoint set --name pnpm_install::log_lines
(lldb) run
(lldb) frame variable root name
```

The breakpoint shows the workspace path and the name of the log being checked. The CLI and Host are child processes. To step through their code, attach the debugger to the corresponding debug build. [pnpm test](crates/tanzanite-cli/tests/pnpm_install.rs) · [Host fixture](crates/tanzanite-cli/tests/fixtures/pnpm_host.rs)

## License

Tanzanite is licensed under the [MIT License](LICENSE). Packaged distributions include Microsoft's DCP license and third-party notices under `licenses/dcp/`.

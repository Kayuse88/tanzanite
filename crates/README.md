# Tanzanite

Tanzanite runs local services from a Rust program called a *Host*. Define processes, containers, ports, and startup dependencies in Rust. Use the `tanzanite` CLI to run the Host, inspect assigned addresses, and stream logs.

## Install the CLI

```sh
cargo install tanzanite-cli --locked
tanzanite --version
```

The Host includes a Rust runtime and a Microsoft Developer Control Plane (DCP) adapter. Run `tanzanite run --runtime rust` to manage local processes without installing, extracting or downloading DCP. Container resources need a local Docker or Podman CLI and running engine. The `rust` Cargo feature enables Cargo project integration independently of runtime selection.

The default Microsoft runtime uses DCP **0.27.3**. To use an installed copy, set `TANZANITE_DCP_PATH` or put `dcp` on your `PATH`. On supported platforms, the Host can download the pinned package from NuGet, verify it and cache it for offline use. Set `TANZANITE_DCP_AUTO_INSTALL=0` to prevent downloads. The [platform packages](https://github.com/Kayuse88/tanzanite#build-a-release-package) include DCP and its helpers.

To debug the Host and its Rust, Go, Node.js and Python services in a single launch, see [Debug in Zed or VS Code](https://github.com/Kayuse88/tanzanite/blob/main/docs/debugging.md). The extensions discover local resources through the Host API with either DCP runtime. The CLI is optional.

For coding agents, use `tanzanite skill install` to install the bundled Codex skill or add `--agent claude` for Claude Code. The [agent guide](https://github.com/Kayuse88/tanzanite/blob/main/docs/agents.md) covers JSON output, session discovery and detached runs.

## Run your first Host

With stable Rust installed, create a new project.

```sh
cargo new host
cd host
cargo add tanzanite@0.6 anyhow
cargo add tokio@1 --features macros,rt-multi-thread
```

Replace `src/main.rs` with this one-off task. It runs the Rust compiler's version check and exits when the command finishes.

```rust
use tanzanite::Host;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let host = Host::new();
    host.add_process("rust-version", "rustc")
        .arg("--version")
        .run_to_completion();
    host.run().await
}
```

Run `tanzanite run` in the project directory. For a long-running service, try [Hello HTTP](https://github.com/Kayuse88/tanzanite/tree/main/examples/hello-http) and use `tanzanite ps` and `tanzanite logs web` from another terminal.

`host.run().await` is shorthand for `host.build()?.run().await`. To inspect the configuration first, use `let app = host.build()?;` and read `app.model()`. Building consumes the Host and returns a validated `Application`. The application prepares executables and starts the selected runtime when you call `app.run().await`.

Set the default with `Host::new().runtime(tanzanite::Runtime::Rust)` or `tanzanite::Runtime::Microsoft`. The `--runtime rust` or `--runtime microsoft` CLI option overrides `TANZANITE_RUNTIME`, which overrides the builder setting. Test fixtures and direct launches also read the environment variable. See [Choose a runtime](https://github.com/Kayuse88/tanzanite#choose-a-runtime).

The dashboard opens automatically for local services. Use `tanzanite run --no-open` to skip the browser or `--no-dashboard` to disable the dashboard. The Host continues to collect OpenTelemetry. Query instrumented services with `tanzanite otel logs`, `tanzanite otel traces`, `tanzanite otel spans` or `tanzanite otel metrics`. Add a service name and `--json` to filter the [results](https://github.com/Kayuse88/tanzanite#query-opentelemetry) for automation.

After startup, use the dashboard’s **Resources** list or run `tanzanite stop web`, `tanzanite start web` or `tanzanite restart web` to control one service. Other services keep running and published addresses stay the same. One-off tasks are excluded. Starting or restarting a container can recreate it. Use a named volume or bind mount to keep data.

## Configure a container

```rust
host.add_container("cache", "redis:7")
    .volume("myapp-redis-data", "/data")
    .entrypoint("redis-server")
    .args(["--appendonly", "yes"])
    .endpoint("redis", 6379);
```

The default `Session` lifetime removes the container when the Host exits and keeps the named volume. Add `.lifetime(tanzanite::ContainerLifetime::Persistent)` to leave the container running for reuse. Use `.bind_mount()` or `.bind_mount_read_only()` to mount an existing file or directory from the Host. See [container storage and lifetime](https://github.com/Kayuse88/tanzanite#container-storage-and-lifetime).

## Discover a service

`add_process` returns a copyable resource handle. Use `.reference(api)` to pass the API's URL to the consumer. Add `.wait(api)` if the consumer needs the API to be ready at startup.

```rust
let api = host.add_process("api", "./api")
    .http_endpoint("PORT")
    .http_health_check("/ready");
host.add_process("web", "./web")
    .reference(api)
    .wait(api);
```

`http_endpoint("PORT")` passes a dynamically assigned listening port to the local API in `PORT`. For fixed ports, use `http_endpoint(8080)` or `https_endpoint(8443)` on a process or container. HTTPS requires the service to configure TLS. Use `api.get_endpoint("http")` to reference just the HTTP endpoint.

The Host supplies `API_URL` and `API_HTTP_URL` to `web`. Clients need no Tanzanite dependency. Read `std::env::var("API_URL")?` in Rust, `os.Getenv("API_URL")` in Go, `process.env.API_URL` in Node.js or `os.environ["API_URL"]` in Python. A process launched with `dotnet` receives `services__api__http__0` automatically. Add `.env_style(tanzanite::EnvStyle::DotNet)` to select that convention for a container. See [service discovery and references](https://github.com/Kayuse88/tanzanite#service-discovery-and-references) for connection strings, aliases and container networking.

## Parameters and secrets

```rust
use tanzanite::expr;

let user = host.add_parameter("db-user").default("app");
let password = host.add_secret("db-password").from_env("DB_PASSWORD");
let db = host.add_container("db", "postgres:17")
    .env("POSTGRES_USER", user)
    .env("POSTGRES_PASSWORD", password)
    .endpoint("sql", 5432);
let sql = db.get_endpoint("sql");
db.connection_string(expr!(
    "Host=", sql.host(), ";Port=", sql.port(),
    ";Username=", user, ";Password=", password,
));
host.add_process("worker", "./worker").reference(db);
```

Supply `DB_PASSWORD` to the Host or save a developer value with `tanzanite secret set db-password`. The CLI prompts without echo and stores the value in a per-Host plaintext file under the user data directory. The environment takes precedence. Use `tanzanite secret list` to check stored names. See [Manage local secrets](https://github.com/Kayuse88/tanzanite#manage-local-secrets). It resolves inputs at startup and builds `DB_URL` for the worker's network. Expressions join values literally. Use `host.add_connection_string("orders")` for an existing database or `host.add_secret("key").generate()` for a per-run secret. See [parameters, secrets and reference expressions](https://github.com/Kayuse88/tanzanite#parameters-secrets-and-reference-expressions) for lookup rules and masking limits.

## Wait for services and tasks

The Host checks service health during startup and throughout the session. In this example the migration receives the database address and waits for its TCP check. Only a successful migration allows the API to start. The API exposes its own HTTP check.

```rust
let db = host.add_process("db", "./database")
    .endpoint("sql", 5432)
    .tcp_health_check("sql");
let sql = db.get_endpoint("sql");
let migration = host.add_process("migrate", "./migrate")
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

Use the Resources page or `tanzanite ps` to see health separately from process state. See [health checks and startup dependencies](https://github.com/Kayuse88/tanzanite#health-checks-and-startup-dependencies) for custom checks, timeouts and task ordering.

## Choose an integration

The default `host` feature includes the runtime. Each integration has its own Cargo feature. For PostgreSQL alone, run `tanzanite add postgres` or set `features = ["postgres"]` on the Host's `tanzanite` dependency. This example uses Redis and PostgreSQL with a Rust API.

```toml
[dependencies]
tanzanite = { version = "0.6", features = ["rust", "redis", "postgres"] }
```

```rust
let cache = host.add_redis("cache");
let orders = host.add_postgres("pg").add_database("orders");
host.add_rust_app("api", "../api/Cargo.toml")
    .reference(cache).wait(cache)
    .reference(orders).wait(orders);
```

The API receives the connection URIs in `REDIS_URL` and `DATABASE_URL` as well as `CACHE_REDIS_URL` and `ORDERS_DATABASE_URL`. With multiple databases, use the named variables or pick one with `.env("DATABASE_URL", orders)`. See [environment variables by consumer](https://github.com/Kayuse88/tanzanite/blob/main/docs/services.md#environment-variables-by-consumer).

| Cargo feature | What it enables |
| --- | --- |
| `host` (default) | Processes, containers, both runtimes, dashboard, telemetry and Compose |
| `rust` | Binaries built from Cargo projects |
| `go` | [Go main packages](https://github.com/Kayuse88/tanzanite#go-apps) built with the Go SDK using `add_go_app` and `GoApp` |
| `javascript` | Node.js files and scripts via `node --run` |
| `python` | Python files and modules |
| `bun` | Bun scripts and workspace commands |
| `pnpm` | pnpm scripts and workspace commands |
| `yarn` | Yarn scripts and workspace commands |
| `turbo` | Turborepo builds and development servers |
| `redis` | `add_redis` with authentication and readiness |
| `valkey` | `add_valkey` with an authenticated Redis-compatible URI in `VALKEY_URL` |
| `postgres` | `add_postgres` with PostgreSQL logical databases |
| `mysql` | `add_mysql` with MySQL logical databases |
| `mongodb` | `add_mongodb` with authenticated connections and databases created on first write |
| `elasticsearch` | `add_elasticsearch` with single-node search and authenticated cluster health checks |
| `rabbitmq` | `add_rabbitmq` with an authenticated AMQP URI and optional management endpoint |
| `kafka` | `add_kafka` with a single KRaft broker and separate host and container listeners |
| `cargo` | Cargo project build helpers used by `rust` |
| `secrets` | Local secret storage for the standalone CLI. Hosts already support local secrets through `host`. |
| `http` | Rust HTTP client for service discovery |
| `testing` | `tanzanite::testing::TestApp` for isolated integration tests. Enables `host`. |

When upgrading, replace `frontend`, `databases` or `full` with the features your project uses. For example, a Host that runs direct pnpm commands alongside Turborepo needs `features = ["pnpm", "turbo"]`. The `turbo` feature alone supports `host.add_turbo_workspace("frontend", "../frontend")?.install()` and detects the installer from the root `package.json` or workspace files. Add `javascript` explicitly if you also call `add_node_app` or `add_javascript_app`.

Install `tanzanite-cli` for the `tanzanite` command. Use `tanzanite add testing` to enable the `testing` feature on `tanzanite` under `[dev-dependencies]`. See [in-process integration tests](https://github.com/Kayuse88/tanzanite/blob/main/docs/services.md#write-integration-tests) for setup and migration.

## Build an integration

Depend on `tanzanite` with `default-features = false` for the application model and implement an extension trait on `tanzanite::ResourceBuilder`. A `tanzanite::Host` gives you access to those methods and runs the application with the selected runtime. Enable the optional `cargo` feature on `tanzanite` if your integration builds Cargo projects.

Use `&self` on registration methods so callers can hold several resource handles at once. Return the handle from `add_process` or `add_process_with` after configuring it. During configuration, `ResourceBuilder::model()` returns an owned snapshot. After `Host::build()`, `Application::model()` borrows the validated model.

## Upgrade from 0.4

1. Replace the separate Host and integration dependencies with `tanzanite = "0.6"` and the [features](#choose-an-integration) you use. Update the CLI to match your Host.
2. Import `tanzanite::Host` and any types such as `tanzanite::RustApp` directly. Remove built-in extension trait imports. The methods are now available on the builder.
3. Check the names applications read from their environment. Use `.env_style(tanzanite::EnvStyle::DotNet)` on a consumer that expects the previous `services__…` and `ConnectionStrings__…` names. Use `.env()` to set an exact key.

For older projects, see the [earlier migration guides](https://github.com/Kayuse88/tanzanite/blob/v0.4.0/crates/README.md#upgrade-from-03).

## License

MIT License

Copyright (c) 2026 Yunseok Kang

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

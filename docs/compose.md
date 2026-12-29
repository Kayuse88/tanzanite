# Publish to Docker Compose

## Try the HTTP template

```sh
tanzanite new my-app --template http
cd my-app
tanzanite publish -o artifacts/compose
tanzanite deploy --dry-run
tanzanite deploy
docker compose -f artifacts/compose/compose.yaml port web 8080
tanzanite down
```

- `publish` builds the Host binary, validates the model and writes `compose.yaml` and `.env.example`. It skips application builds, local runtime startup, health probes, lifecycle hooks and secret resolution. Generated files can be refreshed in place. The publisher refuses to replace unrelated files.
- `deploy --dry-run` resolves inputs and runs `docker compose config --quiet` without starting containers or saving generated credentials. `deploy` runs `docker compose up --detach --build --wait` using the active Docker context. Verify the context before deploying. Generated file paths are printed after success.
- The default output is `artifacts/compose` under the caller's directory. `-o` or `--output` sets a different directory. Use `--manifest-path` and `--bin` to select the Host. The only target is `--format compose`, also spelled `docker-compose`.
- In Rust, call `host.build()?.publish("out")?` to generate files from the validated model. Use `run()` as the normal Host entry point for CLI publication.

## Select images and build contexts

```rust
let host = tanzanite::Host::new();
let cache = host.add_container("cache", "redis:7")
    .endpoint("redis", 6379)
    .volume("example-cache", "/data")
    .tcp_health_check("redis")
    .publish_health_check("redis-cli ping | grep -q PONG");
let api = host.add_dockerfile("api", "../backend")
    .dockerfile("Dockerfile.dev")
    .build_stage("server")
    .build_arg("PROFILE", "dev")
    .http_endpoint(8080)
    .reference(cache)
    .wait(cache);
host.add_process("web", "./web")
    .http_endpoint("PORT")
    .publish_dockerfile("../web")
    .reference(api)
    .wait_start(api);
```

During local development, `add_dockerfile` builds the image through Microsoft DCP or the Rust runtime’s Docker or Podman CLI. The context is relative to the Host package. A custom Dockerfile is relative to its context. Pass only public values to `build_arg` because image history can expose arguments.

To publish a local process, choose `.publish_image("registry.example.com/team/api:1")` or `.publish_dockerfile("../api")`. The image must supply its own entrypoint and listen on a container interface. A dynamic process endpoint receives a deterministic target port starting at 8080. Docker binds published ports to loopback and chooses a free port by default. Internal clients use Compose service names and target ports. The [environment variable names](services.md#environment-variables-by-consumer) match local development. For example, `web` receives `API_URL` and `API_HTTP_URL` with the value `http://api:8080`.

[Kafka](services.md#kafka) needs its published port before startup to advertise the same address to clients. For `host.add_kafka("events")`, Compose binds `127.0.0.1:9092` by default. Override it with `TANZANITE_PORT_EVENTS_KAFKA=29092` when running Compose or `tanzanite deploy`. Additional brokers default to successive host ports. Container clients always receive the internal bootstrap address, such as `events:19092`.

The generated Compose project uses a name derived from the Host directory. Build contexts and bind mounts are resolved on the machine running the publisher. Keep them available when running Compose. Exact named volumes retain their engine names, while integration data volumes are scoped to the Compose project.

### Choose process arguments

By default the publisher forwards only arguments you add with `.arg()` or `.args()`, in order. Node.js and Python script paths, interpreter flags, package manager commands and workspace filters supplied by integrations stay local. Without explicit arguments, Compose omits `command` and the image keeps its default `CMD`.

Use `.publish_args(...)` to replace the entire Compose `command` independently of the local arguments. For example, an image with `ENTRYPOINT ["node"]` can run a compiled script in the container while the local script accepts a `--watch` argument.

```rust
host.add_node_app("web", "../web", "dev.js")?
    .arg("--watch")
    .publish_image("example/web:1")
    .publish_args(["/app/dist/server.js", "--production"]);
```

Each value is a separate argument. An empty override such as `.publish_args(Vec::<String>::new())` keeps the image's default command even when the local process has explicit arguments. Container resources continue to use `.entrypoint()` and `.args()`.

If an existing image relied on a launcher supplied by an integration, move that command into the image or set it explicitly with `.publish_args(...)`. For example, use `.publish_args(["-m", "jobs.main"])` with an image whose entrypoint is `python`.

## Readiness and scaling

| Host behavior | Compose representation |
| --- | --- |
| `wait_start` | `service_started` |
| `wait` | `service_healthy` with a probe, otherwise `service_started` |
| `wait_tcp` | `service_healthy` with a target port probe or an explicit image health command |
| `run_to_completion()` on a process or container | `restart: "no"` |
| `wait_completion` | `service_completed_successfully` |
| `explicit_start` and its transitive dependents | `manual` profile |
| `replicas(n)` | `deploy.replicas` |
| `ContainerLifetime::Persistent` | `restart: unless-stopped` |

Use `docker compose -f artifacts/compose/compose.yaml --profile manual up -d` to include the manual services. Run `tanzanite down` in the same Docker context and with the same project name to remove containers and networks, including the manual profile. It reads the generated `compose.yaml` and `.env.example` from the output directory, so no Host rebuild or credentials are needed. Pass the same `-o` if you changed directories. Volumes are preserved.

The built-in database and broker integrations have image-specific probes. Generated HTTP probes need curl or wget and generated TCP probes need netcat or Bash. If the image lacks those tools, use `publish_health_check` with a command the image supports. This is also required for custom Rust health callbacks. Session certificates, the local dashboard, container-to-host tunnels, interactive stdin, lifecycle callbacks and custom Host commands stay local. Provision deployment TLS and telemetry separately.

## Supply inputs

Connection strings and environment expressions use Compose interpolation. The publisher emits no resolved credentials or secret defaults. The Compose commands skip the [local development secret store](../README.md#manage-local-secrets), including during `deploy --dry-run`. For `deploy` supply parameters through the Host's usual environment variables, including any `from_env` overrides. The Host passes resolved values to the Compose child process. For persistent data, keep the same credentials across deployments.

To run Compose directly, copy `.env.example` to `.env` next to the manifest, supply values and keep the file out of source control. Use the normalized variable names shown in the example. For passwords containing reserved URI characters, supply the raw value and its percent-encoded `_URLENCODED` companion when indicated. The Tanzanite deploy command handles this encoding for you. When invoking `docker compose` directly, even `docker compose down` needs the referenced variables. Never put secrets in literal environment values, build arguments or Docker commands.

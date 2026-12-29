# Debug a Host and its services in Zed and VS Code

Launch **Tanzanite** once to set breakpoints in the Host and its local Rust, Go, Node.js and Python services. Each editor starts an application session with one child for the Host and one for each supported running replica. Restarting a resource replaces its debug session while the other debuggers stay attached.

The [editor extensions](../extensions/README.md) use the Host API directly. Rust DCP and Microsoft DCP keep managing services, their public endpoints, environment, logs and shutdown. The CLI is optional.

## Use the existing resource declarations

Enable the `rust`, `go`, `javascript` and `python` features on the Host for this example. The same declarations work for normal runs and both editors.

```rust
let host = tanzanite::Host::new();
host.add_rust_app("api", "../api/Cargo.toml");
host.add_go_app("catalog", "../catalog")?;
host.add_node_app("web", "../web", "server.js")?;
host.add_python_app("worker", "../worker", "worker.py")?;
host.build()?.run().await?;
```

Automatic debugging is enabled only for the foreground run started by an editor. Use `cargo run` or VS Code's **Run Without Debugging** for ordinary service startup. No builder flags, fixed inspector ports or per-service launch profiles are needed.

## Install the extensions from this checkout

Install Rust, Cargo and LLVM's `lldb-dap`. Check `lldb-dap --version` or, on macOS with Xcode, `xcrun lldb-dap --version`. For a custom LLVM location, set `lldbPath` in a profile or `TANZANITE_LLDB_DAP` in the editor environment. Build the Host with Tanzanite 0.6.0 or later to use automatic debugging and attach.

| Editor | Install | Hello HTTP profiles for the repository root |
| --- | --- | --- |
| VS Code | In [extensions/vscode/](../extensions/vscode/), run `npm ci` and `npm run package`, then choose **Extensions → Install from VSIX…**. | Merge [launch.json](../extensions/vscode/examples/launch.json) into `.vscode/launch.json`. |
| Zed | Run **zed: install dev extension** and choose [extensions/zed/](../extensions/zed/). Zed builds the extension using Rust's `wasm32-wasip2` target. | Merge [debug.json](../extensions/zed/examples/debug.json) into `.zed/debug.json`. |

VS Code runs the compiled TypeScript adapter with its bundled Node runtime. Zed's Rust extension builds a native Rust adapter from embedded sources with Cargo on first use. The build runs in Zed's extension work directory and can download missing dependencies. Node.js is only needed in Zed for JavaScript targets. If you installed a development extension from the previous shared directory, reinstall it from the path above.

Neither editor needs a global adapter override, Tanzanite CLI or separate LLDB editor plug-in. If you previously ran `tanzanite dap setup zed`, you can remove the CLI's `dap.CodeLLDB` override from `.zed/settings.json` once you migrate your profiles.

## Install the language debuggers

| Resource | VS Code | Zed |
| --- | --- | --- |
| Host and `add_rust_app` | LLVM [lldb-dap](https://lldb.llvm.org/use/lldbdap.html) | LLVM lldb-dap |
| `add_go_app` | Go SDK and [Delve](https://github.com/go-delve/delve/blob/master/Documentation/installation/README.md) (`dlv`) | Go SDK and Delve (`dlv`) |
| `add_node_app` and Node.js package scripts | Node.js and the built-in [JavaScript debugger](https://code.visualstudio.com/docs/nodejs/nodejs-debugging) | Node.js and the standalone [vscode-js-debug](https://github.com/microsoft/vscode-js-debug/releases) server. The adapter checks the [Zed JavaScript debugger](https://zed.dev/docs/languages/javascript) cache and `js-debug-adapter` on PATH. If needed, set `jsDebugPath` to the absolute path of `js-debug/src/dapDebugServer.js`. |
| `add_python_app` and `add_python_module` | The Python Debugger extension or [debugpy](https://github.com/microsoft/debugpy) in the selected Python environment | Install debugpy in the selected interpreter or use Zed's cached Debugpy. Set `debugpyPath` to a directory containing the `debugpy/` package if needed. |

The Host prefers the Python project's debugpy installation. If it cannot find debugpy, it logs a warning and runs the service normally. Zed also skips JavaScript instrumentation when its JS debugger is unavailable.

Node.js and Python wait for the editor before running application code. A package script such as `add_javascript_app("web", "../web", "dev")` attaches to the first eligible Node.js process. For a tool that starts several independent services, declare each service separately to get individual sessions. Bun, arbitrary `add_process` commands and containers do not receive automatic source debuggers.

LLDB launches the Host and attaches to Rust services after DCP reports their PIDs. A short-lived service can finish before attach, and a breakpoint very early in Rust service startup may be missed.

## Debug Go services

Open [Hello Go](../examples/hello-go/README.md) with a Host and extension built from this checkout. Set a breakpoint in `web/main.go`, launch Tanzanite and open the web endpoint. Both editors connect directly to [Delve over DAP](https://github.com/go-delve/delve/blob/master/Documentation/api/dap/README.md). No additional Go editor extension is required.

The Host builds the main package with `-gcflags="all=-N -l"` and starts each replica under `dlv exec`. Delve waits for the editor before executing application code. If the Host cannot find `dlv`, it prints a warning and launches the service normally. Resource restarts reuse the binary and open a new debugging session. Restart the Host to rebuild after editing Go source. Disconnecting a single-client Delve session stops the Go process it launched.

Go startup tasks declared with `.run_to_completion()` run directly so the Host can check their exit codes before starting dependent services.

## Debug workspace apps

With the `turbo` feature, register each server on a shared workspace. Use the package names from the individual manifests. The Host keeps one launch ID and Inspector port per running app or replica.

```rust
let frontend = host.add_turbo_workspace("frontend", "../frontend")?.install();
frontend.add_app("web", "@demo/web")?.http_endpoint("PORT");
frontend.add_app("admin", "@demo/admin")?.http_endpoint("PORT");
```

Set a breakpoint in each Node.js server and launch the Host in your editor. The Host matches the requested script against `npm_lifecycle_event` and the selected package against `npm_package_name` when available. For example, Turbo can run `shared#build` before `web#dev` without opening the web debugger in the shared build. A direct `add_turbo_build` task and the workspace installer run without automatic Node instrumentation. The same selection applies to existing `add_turbo_task` and `add_pnpm_script` declarations.

Keep the environment variable `NODE_OPTIONS` available to the selected script. Use an explicit `passThroughEnv` entry if your Turbo configuration filters it. Prefer a separate `build` or `predev` task over chaining two Node commands in one `dev` script. The first eligible Node process within a matching script claims the Inspector. Restart the app from the Host to get a new debugger session. A watcher replacing its own children does not create a new Host launch.

## Step through Hello HTTP

1. Open the repository root and install the example profiles above. Set breakpoints on `host.add_rust_app` in [the Host](../examples/hello-http/src/main.rs) and `println!("GET /")` in [the HTTP handler](../examples/hello-http/web/src/main.rs).
2. Choose **Launch Hello HTTP** in VS Code's **Run and Debug** and press **F5**, or run **debugger: start** in Zed and select **Launch Hello HTTP**.
3. Inspect the Host's locals, then continue. Wait for **Application ready** and the `web` child session. Open the dashboard link printed by the Host and find the HTTP endpoint of `web`. Keep the dashboard link private.
4. Visit the HTTP endpoint or request it with curl. Inspect the request in the `web` session and continue. The response should read `Hello from Tanzanite!`.
5. Restart `web` from the dashboard. Wait for the new child session and repeat the request. Stop the application session to shut down the Host and services.

## Attach to an existing run

To debug a Host you started separately, run `TANZANITE_RUNTIME=rust cargo run -p hello-http` from the repository root, then use **Attach to Host** or **Attach to web**. Disconnecting leaves the original Host in control. In VS Code you can also use **Tanzanite: Attach to Running Target**. These manual profiles use LLDB for native processes. Use Ctrl+C in the original terminal to stop the application.

## Configure a project

Use `"type": "tanzanite"` in VS Code or `"adapter": "Tanzanite"` in Zed. For a project with a single Host, the minimal launch profiles look like this.

**VS Code** (`.vscode/launch.json`)

```json
{
  "version": "0.2.0",
  "configurations": [
    { "type": "tanzanite", "name": "Launch Host", "request": "launch", "runtime": "rust" }
  ]
}
```

**Zed** (`.zed/debug.json`)

```json
[
  { "adapter": "Tanzanite", "label": "Launch Host", "request": "launch", "runtime": "rust" }
]
```

Set `"runtime": "microsoft"` in the same profile to use Microsoft DCP. Both extensions accept the following fields.

| Field | Applies to | Meaning |
| --- | --- | --- |
| `request` | Both | `launch` builds and starts a Host. `attach` connects to an existing target. |
| `manifestPath` | Both | Path to a Cargo.toml relative to the opened folder or absolute. Set it to the specific Host package in a workspace with multiple Hosts. |
| `lldbPath`, `stopOnEntry` | Both | Choose the LLVM executable and optionally break immediately. |
| `dlvPath` | Launch | Absolute path to Delve. You can also set `TANZANITE_DLV_PATH` or put `dlv` on `PATH`. |
| `bin`, `args`, `env` | Launch | Choose a binary, pass string arguments and supply Host environment variables. |
| `runtime` | Launch | Select `rust` or `microsoft`. Omit it to use the Host and environment defaults. |
| `resource` | Attach | Omit for the Host. Use an exact process or replica name, such as `web` or `worker-1`. |
| `runId` | Attach | Select the run ID printed by the Host if several sessions share the same Cargo workspace. |

Automatic discovery checks `host/Cargo.toml`, `apphost/Cargo.toml` and `Cargo.toml`. Launch builds package binaries and uses the executable path reported by Cargo. The working directory is the Host package directory. The default `TANZANITE_DASHBOARD_OPEN=0` keeps the dashboard from opening a browser. VS Code also accepts `tanzanite.manifestPath` and `tanzanite.lldbPath` as folder settings.

## Host debug target API

The Host publishes a private session descriptor in its [runtime directory](../crates/tanzanite/src/session.rs) under `sessions/<run-id>.json`. The editor matches the Cargo workspace, connects to the loopback control listener and uses the session's bearer token for `GET /v1/debug/targets`. This works with the dashboard disabled. Keep the descriptor private. The editor never needs a token or PID in the launch configuration.

An editor launch with two local services can return this snapshot.

```json
{
  "version": 1,
  "run_id": "13a4e929-6654-42f5-bf00-3876d9e12ece",
  "targets": [
    { "kind": "host", "name": "host", "pid": 4200, "language": "rust", "program": "hello-http" },
    { "kind": "process", "name": "web", "resource": "web", "pid": 4201, "language": "rust", "program": "hello-web",
      "debug": { "id": "d32c3720-e4db-44df-a0e4-a91c94836851", "adapter": "lldb" } },
    { "kind": "process", "name": "worker", "resource": "worker", "pid": 4202, "language": "python", "program": "python",
      "debug": { "id": "8b85e9e7-57ff-4042-98cf-c0ef986947f2", "adapter": "debugpy", "port": 52317 } }
  ]
}
```

`program` is a display name. A replica's `name` identifies its instance and `resource` identifies its group. The Host reports local running process IDs, including running tasks, and drops stale PIDs during lifecycle changes. Attach resolves the PID again after selection. The response excludes arguments, paths, environment values, tokens and container PIDs.

The optional `debug` object is scoped to the editor's run ID. Its `id` changes on each launch of a replica, even if the OS reuses a PID or port. The `lldb` adapter uses the reported PID. On macOS a supervisor keeps DCP's process tracking stable while LLDB traces the Rust service, so this PID can differ from the one on the resource dashboard. The `node`, `debugpy` and `delve` adapters use OS-assigned ports on `127.0.0.1`. For Go debugging, the PID belongs to Delve. The Host publishes a port only when the debugger is listening, including while a restarted service is waiting to pass a health check.

## Troubleshooting

- **No active Host** — Continue past startup breakpoints. Check that the editor and Host share a Cargo workspace and runtime directory. If you set `TANZANITE_RUNTIME_DIR`, set the same absolute path in both environments before starting the editor and Host. A paused Host may be unable to answer discovery requests.
- **Multiple instances** — Select a run and a specific replica. Manual attach needs a new selection after a restart. Automatic sessions follow each new replica.
- **Attach denied** — The OS must permit LLDB to attach to that local process. Launch the Host under the debugger if attachment is restricted.
- **Unresolved breakpoint** — Confirm that the binary has debug symbols and matches the source. The Host and service run in separate processes.
- **Service startup times out** — Continue from startup breakpoints so readiness checks can run. For long debugging sessions, raise `TANZANITE_RESOURCE_TIMEOUT_SECS` in the launch profile's `env`. The default is 120 seconds.
- **Existing script debugger** — The Host respects explicit `NODE_OPTIONS=--inspect…` or a Python module invocation of `debugpy`. Remove those overrides for automatic attachment or keep using a separate language-specific attach profile.
- **Only the Host appears in Zed** — Use a Zed release with DAP `startDebugging` support. Clients without it can still launch the Host and attach to native processes manually.

## Optional CLI adapter

Existing CLI-based profiles still work. From this checkout, use the commands below to generate them. Append `--print` to review or merge entries with existing settings. These commands require Tanzanite CLI 0.6.0 or later.

```sh
cargo run -p tanzanite-cli -- dap setup vscode --manifest-path examples/hello-http/Cargo.toml --runtime rust --resource web
cargo run -p tanzanite-cli -- dap setup zed --manifest-path examples/hello-http/Cargo.toml --runtime rust --resource web
```

The VS Code CLI profile requires the [LLVM LLDB DAP extension](https://marketplace.visualstudio.com/items?itemName=llvm-vs-code-extensions.lldb-dap) with `debugAdapterExecutable` and `debugAdapterArgs` support and server mode off. The Zed CLI profile overrides CodeLLDB for the worktree. The CLI forwards ordinary LLDB targets and resolves `tanzanite:host` or `tanzanite:resource:NAME`. Use `--run <id>` in the adapter arguments for a specific session. Remove that selector before launching another Host.

## Verification

From the repository root, exercise the extension profiles with real LLDB. The smoke test checks breakpoints, stack frames and locals in the Host and service, then verifies detach and shutdown. Use `--runtime microsoft` to check Microsoft DCP.

```sh
npm --prefix extensions/vscode ci
npm --prefix extensions/vscode test
python3 scripts/check_dap.py --extension --editor vscode --attach

cargo test --locked --manifest-path extensions/zed/adapter/Cargo.toml
cargo test --locked --manifest-path extensions/zed/Cargo.toml -- --include-ignored
cargo build --locked --manifest-path extensions/zed/Cargo.toml --release --target wasm32-wasip2
python3 scripts/check_dap.py --extension --editor zed --attach
```

The [VS Code integration test](../extensions/vscode/src/test/extension.test.ts) runs inside a separate editor profile. After building the TypeScript extension, run this command from the repository root against the trusted Hello HTTP sample.

```sh
profile=$(mktemp -d)
TANZANITE_RUNTIME_DIR="$profile/run" code --user-data-dir="$profile/user" --extensions-dir="$profile/extensions" \
  --disable-extensions --disable-workspace-trust --extensionDevelopmentPath="$PWD/extensions/vscode" \
  --extensionTestsPath="$PWD/extensions/vscode/dist/test/extension.test.js" "$PWD/examples/hello-http"
```

For the Zed multi-session adapter test, use Python 3.11+ with debugpy, Node.js, LLDB and `TANZANITE_JS_DEBUG_DAP` set to the standalone JavaScript server. The test exercises real debuggers, verifies source breakpoints and locals, then restarts each service and checks shutdown. See the [VS Code integration instructions](../extensions/vscode/README.md#development) to run the same fixture in the editor.

```sh
python3 scripts/check_polyglot_dap.py --runtime rust
python3 scripts/check_polyglot_dap.py --runtime microsoft
```

For Go, use Python 3.11+, LLDB, Go 1.22+ and Delve. The test checks a local variable at a Go breakpoint before and after a restart. Use the same `check_go_dap.fixture` helper for the VS Code extension host test.

```sh
python3 -B scripts/check_go_dap.py --runtime rust
python3 -B scripts/check_go_dap.py --runtime microsoft
```

For the monorepo test, use the same JavaScript debugger and LLDB with pnpm 12 and Turbo 2.10 or later. Set `TANZANITE_TEST_TURBO` to an absolute path if Turbo is outside `PATH`. The test checks a single workspace install, two app breakpoints after shared prerequisite builds, and both app restarts.

```sh
python3 -B scripts/check_monorepo_dap.py --runtime rust
python3 -B scripts/check_monorepo_dap.py --runtime microsoft
```

To run the same scenario in the VS Code extension test above, use a fresh profile. Generate a new fixture for each run and use its directory in place of `examples/hello-http`.

```sh
fixture=$(mktemp -d "$profile/tz-monorepo-XXXXXXXX")
PYTHONPATH=scripts python3 -B -c 'import sys, pathlib, check_monorepo_dap as test; test.fixture(pathlib.Path(sys.argv[1]).resolve())' "$fixture"
```

For the CLI path, run `cargo build --locked -p tanzanite-cli` and omit `--extension` from the Python commands.

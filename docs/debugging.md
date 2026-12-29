# Debug a Host or service in Zed and VS Code

The [Tanzanite extensions](../extensions/README.md) can launch a Rust Host from source or attach to a running Host, native service or replica. Each editor has its own [Debug Adapter Protocol](https://microsoft.github.io/debug-adapter-protocol/overview) implementation. Both build with Cargo, ask the Host for live targets and delegate breakpoints, stepping and variable inspection to [LLVM's lldb-dap](https://lldb.llvm.org/use/lldbdap.html).

## Install the extensions from this checkout

Install Rust, Cargo and LLVM's `lldb-dap`. Check `lldb-dap --version` or, on macOS with Xcode, `xcrun lldb-dap --version`. For a custom LLVM location, set `lldbPath` in a profile or `TANZANITE_LLDB_DAP` in the editor environment. Rebuild the Host with the SDK from this checkout to use attach. The published 0.5.1 SDK predates the debug target endpoint.

| Editor | Install | Hello HTTP profiles for the repository root |
| --- | --- | --- |
| VS Code | In [extensions/vscode/](../extensions/vscode/), run `npm ci` and `npm run package`, then choose **Extensions → Install from VSIX…**. | Merge [launch.json](../extensions/vscode/examples/launch.json) into `.vscode/launch.json`. |
| Zed | Run **zed: install dev extension** and choose [extensions/zed/](../extensions/zed/). Zed builds the extension using Rust's `wasm32-wasip2` target. | Merge [debug.json](../extensions/zed/examples/debug.json) into `.zed/debug.json`. |

VS Code runs the compiled TypeScript adapter with its bundled Node runtime. Zed's Rust extension builds a native Rust adapter from embedded sources with Cargo on first use. The build runs in Zed's extension work directory and can download missing dependencies. Zed works without Node.js. If you installed a development extension from the previous shared directory, reinstall it from the path above.

Neither editor needs a global adapter override, Tanzanite CLI or separate LLDB editor plug-in. If you previously ran `tanzanite dap setup zed`, you can remove the CLI's `dap.CodeLLDB` override from `.zed/settings.json` once you migrate your profiles.

## Step through Hello HTTP

1. Open the repository root. Set a breakpoint on `host.add_rust_app` in [the Host](../examples/hello-http/src/main.rs). Select **Launch Hello HTTP** from **Run and Debug** in VS Code or **debugger: start** in Zed.
2. Inspect the stack and locals. Continue and wait for **Application ready**. The Host builds and starts the web service. Open the dashboard link printed by the Host and find the HTTP endpoint of `web`. Keep the dashboard link private.
3. Set a breakpoint on `println!("GET /")` in [the HTTP handler](../examples/hello-http/web/src/main.rs). Keep the Host running and start a second debug session with **Attach to web**. In VS Code you can also run **Tanzanite: Attach to Running Target** and pick `web`.
4. Visit the service's HTTP endpoint or request it with curl. After the handler stops, inspect the request and continue. The response should read `Hello from Tanzanite!`.
5. Disconnect the service debugger and reload the page. The service should still answer. Stop the launch session to request normal Host shutdown, including its resources.

To debug a Host you started separately, run `TANZANITE_RUNTIME=rust cargo run -p hello-http` from the repository root, then use **Attach to Host** or **Attach to web**. Disconnecting leaves the original Host in control. Use Ctrl+C in the original terminal to stop it.

## Configure a project

Use `"type": "tanzanite"` in VS Code or `"adapter": "Tanzanite"` in Zed. Both extensions accept the following fields.

| Field | Applies to | Meaning |
| --- | --- | --- |
| `request` | Both | `launch` builds and starts a Host. `attach` connects to an existing target. |
| `manifestPath` | Both | Path to a Cargo.toml relative to the opened folder or absolute. Set it to the specific Host package in a workspace with multiple Hosts. |
| `lldbPath`, `stopOnEntry` | Both | Choose the LLVM executable and optionally break immediately. |
| `bin`, `args`, `env` | Launch | Choose a binary, pass string arguments and supply Host environment variables. |
| `runtime` | Launch | Select `rust` or `microsoft`. Omit it to use the Host and environment defaults. |
| `resource` | Attach | Omit for the Host. Use an exact process or replica name, such as `web` or `worker-1`. |
| `runId` | Attach | Select the run ID printed by the Host if several sessions share the same Cargo workspace. |

Automatic discovery checks `host/Cargo.toml`, `apphost/Cargo.toml` and `Cargo.toml`. Launch builds package binaries and uses the executable path reported by Cargo. The working directory is the Host package directory. The default `TANZANITE_DASHBOARD_OPEN=0` keeps the dashboard from opening a browser. VS Code also accepts `tanzanite.manifestPath` and `tanzanite.lldbPath` as folder settings.

## Host debug target API

The Host publishes a private session descriptor in its [runtime directory](../crates/tanzanite/src/session.rs) under `sessions/<run-id>.json`. The editor matches the Cargo workspace, connects to the loopback control listener and uses the session's bearer token for `GET /v1/debug/targets`. This works with the dashboard disabled. Keep the descriptor private. The editor never needs a token or PID in the launch configuration.

A running Host with one service returns a snapshot like this.

```json
{
  "version": 1,
  "run_id": "13a4e929-6654-42f5-bf00-3876d9e12ece",
  "targets": [
    { "kind": "host", "name": "host", "pid": 4200, "language": "rust", "program": "hello-http" },
    { "kind": "process", "name": "web", "resource": "web", "pid": 4201, "language": "rust", "program": "hello-web" }
  ]
}
```

`program` is a display name. A replica's `name` identifies its instance and `resource` identifies its group. The Host reports local running process IDs, including running tasks, and drops stale PIDs during lifecycle changes. Attach resolves the PID again after selection. The response excludes arguments, paths, environment values, tokens and container PIDs.

## Troubleshooting

- **No active Host** — Continue past startup breakpoints. Check that the editor and Host share a Cargo workspace and runtime directory. If you set `TANZANITE_RUNTIME_DIR`, set the same absolute path in both environments before starting the editor and Host. A paused Host may be unable to answer discovery requests.
- **Multiple instances** — Select a run and a specific replica. After a restart, attach again to resolve the new PID.
- **Attach denied** — The OS must permit LLDB to attach to that local process. Launch the Host under the debugger if attachment is restricted.
- **Unresolved breakpoint** — Confirm that the binary has debug symbols and matches the source. The Host and service run in separate processes.
- **Language support** — The extensions debug Rust and native binaries. JavaScript and Python integrations report language hints in the API and require their respective source debuggers. A generic `add_process` target is treated as native, so LLDB on a script runner inspects the runner itself.

## Attach to Node.js and Python

The Host reports `javascript` and `python` as language hints. The Tanzanite profiles use LLDB, so their target pickers only offer Rust and native processes. To debug scripts, run the service with its own debugger enabled and use a separate language-specific attach profile. The Host can keep running.

For local development, enable the `javascript` and `python` features on the Host. Install `debugpy` in the Python environment selected for the worker. Use the following declarations in place of the normal ones for the services you want to debug.

```rust
host.add_node_app("web", "../web", "server.js")?
    .env("NODE_OPTIONS", "--inspect=127.0.0.1:9229");

host.add_python_module("worker", "../worker", "debugpy")?
    .args(["--listen", "127.0.0.1:5678", "worker.py"]);
```

Use a unique loopback port for each process. For startup breakpoints, change `--inspect` to `--inspect-brk` or insert `"--wait-for-client"` before `"worker.py"`. Attach promptly if the paused service has readiness checks. Keep the debug ports out of published endpoints and production configurations.

In VS Code, add these entries to the `configurations` array in `.vscode/launch.json`. Use the [Node.js debugger](https://code.visualstudio.com/docs/nodejs/nodejs-debugging#_attaching-to-nodejs) and the Python Debugger extension for [debugpy](https://github.com/microsoft/debugpy#debugpy-cli-usage).

```json
[
  {
    "name": "Attach to web",
    "type": "node",
    "request": "attach",
    "address": "127.0.0.1",
    "port": 9229
  },
  {
    "name": "Attach to worker",
    "type": "debugpy",
    "request": "attach",
    "connect": { "host": "127.0.0.1", "port": 5678 }
  }
]
```

In Zed, use a separate [debug task](https://zed.dev/docs/debugger) for the [JavaScript](https://zed.dev/docs/languages/javascript) or [Debugpy](https://zed.dev/docs/languages/python) adapter. Choose an attach request for the corresponding local port. The Tanzanite adapter does not forward Inspector or debugpy traffic.

## Optional CLI adapter

Existing CLI-based profiles still work. From this checkout, use the commands below to generate them. Append `--print` to review or merge entries with existing settings. The published 0.5.1 CLI predates these commands.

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

For the CLI path, run `cargo build --locked -p tanzanite-cli` and omit `--extension` from the Python commands.

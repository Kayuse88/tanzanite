# Debug a Host or service in Zed and VS Code

Use **Launch Host** to step through your Rust Host from startup. Use **Attach to web** to stop inside a running HTTP service without copying its PID. Each editor session starts a separate `tanzanite dap` process. It speaks the [Debug Adapter Protocol](https://microsoft.github.io/debug-adapter-protocol/overview) over stdin and stdout and delegates source debugging to [LLVM’s lldb-dap](https://lldb.llvm.org/use/lldbdap.html).

## Try Hello HTTP from this checkout

Install Rust, Cargo and LLVM’s `lldb-dap`. Check `lldb-dap --version` or, on macOS with Xcode, `xcrun lldb-dap --version`. The CLI looks for `lldb-dap` on PATH and falls back to `xcrun lldb-dap` on macOS. To select a specific executable, pass `--adapter /absolute/path/to/lldb-dap` to setup or set `TANZANITE_LLDB_DAP` in the editor’s environment.

Open the repository root in your editor. Choose one of the commands below. Cargo builds the CLI first and setup records its absolute path in your local settings. The published 0.5.1 CLI predates this command.

### VS Code

Install the [LLVM LLDB DAP extension](https://marketplace.visualstudio.com/items?itemName=llvm-vs-code-extensions.lldb-dap). Use a version that supports `debugAdapterExecutable` and `debugAdapterArgs` in launch configurations. Leave `lldb-dap.serverMode` off.

```sh
cargo run -p tanzanite-cli -- dap setup vscode --manifest-path examples/hello-http/Cargo.toml --runtime rust --resource web
```

Choose a Tanzanite profile in **Run and Debug** and press F5. The profiles in `.vscode/launch.json` run the CLI as the adapter for these sessions only.

### Zed

```sh
cargo run -p tanzanite-cli -- dap setup zed --manifest-path examples/hello-http/Cargo.toml --runtime rust --resource web
```

Run **debugger: start** and select a Tanzanite profile. Zed reads the profiles from `.zed/debug.json`. The [adapter override](https://zed.dev/docs/debugger#customizing-debug-adapters) in `.zed/settings.json` routes **all CodeLLDB profiles in this project** through the CLI. Ordinary launch and attach targets pass through to LLVM. CodeLLDB-specific options can behave differently with LLVM.

### Existing editor settings

Setup refuses to replace an existing file. Append `--print` to either command to print JSON grouped by destination filename. Copy the relevant entries into your existing configuration. Keep machine-specific paths local and update them if you move the checkout or CLI.

## Set breakpoints

1. Set a breakpoint on `host.add_rust_app` in [the Host](../examples/hello-http/src/main.rs). Start **Tanzanite: Launch Host**. The CLI builds the selected binary with Cargo and sets the working directory to its package directory.
2. Inspect the stack and locals, then continue. The Host builds and starts `web`. Wait for **Application ready**. The dashboard stays available without opening a browser automatically.
3. Set a breakpoint on `println!("GET /")` in [the web handler](../examples/hello-http/web/src/main.rs). Leave the Host running and start a second debug session with **Tanzanite: Attach to web**.
4. Run `cargo run -p tanzanite-cli -- ps --manifest-path examples/hello-http/Cargo.toml`. Send a request to the displayed HTTP endpoint, for example `curl http://127.0.0.1:51342/`. Continue from the breakpoint to finish the request.
5. Disconnect the web debugger first. The service keeps running. Stop the launch session to request normal Host shutdown and resource cleanup.

If you already started the project with `tanzanite run`, use **Tanzanite: Attach to Host** or attach to the service directly. Disconnecting from an attached process leaves it running. The original terminal still owns shutdown.

## Configure another project

From a project with a Host, use a CLI built from this checkout. Repeat `--resource` for each native service or replica you want to debug.

```sh
tanzanite dap setup vscode --resource api --resource worker-1 --runtime rust
```

Use `zed` for Zed. The CLI discovers the Host manifest just as it does for `tanzanite run`. Use `--manifest-path` for multiple Hosts or `--bin` to choose the Host binary. Omit `--runtime` to respect the project and environment defaults, or pass `--runtime microsoft` for Microsoft DCP.

| DAP request | Profile program | Target |
| --- | --- | --- |
| `launch` | `tanzanite:host` | A new Host built from the selected manifest |
| `attach` | `tanzanite:host` | The Host of an active session |
| `attach` | `tanzanite:resource:api` | The current process for `api` |
| `attach` | `tanzanite:resource:worker-1` | One specific replica of `worker` |

The CLI looks up targets through the authenticated Host control API. It works with the dashboard disabled. If several sessions match, add `"--run", "<run-id>"` to the attach adapter arguments. In VS Code these are `debugAdapterArgs`. In Zed they are `dap.CodeLLDB.args`, shared across the project, so remove the run selector before launching another Host.

## Troubleshooting

- **No active session** — Start the Host, continue past startup breakpoints, and run `tanzanite ps --json` from the same workspace. A paused Host may be unable to answer a session lookup.
- **Multiple replicas** — Choose a specific instance from `replica_pids` in `tanzanite ps --json`. The Host must include the replica PID support in this checkout. After a service restarts, attach again to resolve the new PID.
- **Attach denied** — The operating system must allow LLDB to debug the selected local process. On systems with restricted process attachment, use **Launch Host** for Host debugging.
- **Unresolved breakpoint** — Check that the target has debug symbols and that the source matches the local binary. A Host and its services are separate processes. Use a separate debugger session for each one.
- **Unsupported target** — This integration targets native code, including Rust. Containers, startup tasks and replica groups cannot be attached as local services. For Python or JavaScript source debugging, use the corresponding language debugger. Attaching LLDB to an interpreter or a package runner debugs that executable.

## Verify the adapter

From the repository root, build the CLI and run the smoke test. It uses the generated profiles and a real LLDB backend without opening an editor. The optional `--attach` step sends an HTTP request, checks a second breakpoint, then confirms that the service still answers after detach.

```sh
cargo build --locked -p tanzanite-cli
python3 scripts/check_dap.py --editor zed --attach
python3 scripts/check_dap.py --editor vscode --attach
```

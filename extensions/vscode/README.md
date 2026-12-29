# Tanzanite for VS Code

Press **F5** to debug a Tanzanite Host and its local Rust, Go, Node.js and Python resources together. The extension starts one Host, discovers its debuggers and opens a child session for each service replica. No `.debug()` calls or Tanzanite CLI installation are needed.

Use Tanzanite SDK 0.6.0 or later on the workspace machine. Go services require a Host SDK with the `go` feature. The extension and its adapter are written in TypeScript and run on VS Code's bundled Node runtime.

| Target | Requirements and behavior |
| --- | --- |
| Host and Rust services | Install Cargo and LLVM's `lldb-dap`. On macOS the extension also tries `xcrun lldb-dap`. LLDB launches the Host and attaches to running Rust services, so early startup code in a service can run before attach. |
| Go services | Install Go and [Delve](https://github.com/go-delve/delve/blob/master/Documentation/installation/README.md). Put `dlv` on `PATH` or set `dlvPath` in the launch profile to its absolute path. VS Code connects directly to the [Delve DAP server](https://github.com/go-delve/delve/blob/master/Documentation/api/dap/README.md) started by the Host. The VS Code Go extension is optional. |
| Node.js services | Install Node.js and enable VS Code's built-in JavaScript debugger. The Host opens a loopback inspector and waits for the debugger before application code runs. Bun uses a different inspector protocol. |
| Python services | Install the **Python Debugger** extension (`ms-python.debugpy`) or install `debugpy` in the resource's Python environment. The Host prefers the project's package and can use the extension's bundled copy. Without the extension, VS Code connects directly to the resource's debugpy server. |

## Install from this checkout

With Node.js and npm installed, run these commands from the repository root.

```sh
cd extensions/vscode
npm ci
npm run package
```

In VS Code choose **Extensions: Install from VSIX…** and select the generated `.vsix` file.

## Start a session

Open the Host workspace, set breakpoints in the Host and services and choose **Tanzanite** in **Run and Debug**. A single launch configuration enables automatic debugging with either DCP runtime. Services registered with the typed integrations, such as `add_rust_app`, `add_go_app`, `add_node_app` and `add_python_app`, appear in **Call Stack** as they start. Containers and arbitrary shell commands are excluded.

For the repository's Hello HTTP sample, merge [the example configurations](https://github.com/Kayuse88/tanzanite/blob/main/extensions/vscode/examples/launch.json) into `.vscode/launch.json`. For a project with a single Host, start with this configuration.

```json
{
  "version": "0.2.0",
  "configurations": [
    { "type": "tanzanite", "name": "Launch Host", "request": "launch", "runtime": "rust" }
  ]
}
```

Set `manifestPath` to the Host's Cargo.toml relative to the workspace folder if the project has multiple Hosts. Use `bin` to select a binary and `runtime` to choose `rust` or `microsoft`. Set `lldbPath` to override the LLVM executable. Launch also accepts `args`, `env` and `stopOnEntry`.

For Go services, `dlvPath` takes precedence over `env.TANZANITE_DLV_PATH` and the `tanzanite.dlvPath` setting. The Host can also inherit `TANZANITE_DLV_PATH` from the environment.

Detaching from a Rust service leaves it running. Disconnecting a single-client Delve session stops the Go process it launched. A resource restart creates a fresh debug session for the replacement process. Stopping the application ends its child sessions and asks the Host to shut down its services. **Run Without Debugging** skips automatic attachment.

For a Host that is already running, use **Tanzanite: Attach to Running Target** to select a native process. An explicit `"request": "attach"` configuration can select a service or replica by its exact `resource` name. Omit `resource` to select the Host and specify `runId` if multiple runs are active.

## Development

Run `npm test` to compile the extension and run its adapter tests. The TypeScript build emits `dist/extension.js` and `dist/adapter.js`. The [debugging guide](https://github.com/Kayuse88/tanzanite/blob/main/docs/debugging.md) explains how to test the adapter with LLDB and run the VS Code extension host test.

To check breakpoints, resource restarts, manual detach, shutdown and **Run Without Debugging** in a clean profile, run the following from the repository root with Python 3.11+ and `debugpy` installed. Repeat with `TEST_RUNTIME=microsoft` to exercise Microsoft DCP.

```sh
profile=$(mktemp -d)
fixture=$(mktemp -d "$profile/tz-polyglot-XXXXXXXX")
PYTHONPATH=scripts python3 -c 'import sys, pathlib, check_polyglot_dap as test; test.fixture(pathlib.Path(sys.argv[1]).resolve())' "$fixture"
TANZANITE_RUNTIME_DIR="$profile/run" TEST_RUNTIME=rust TEST_PYTHON="$(command -v python3)" \
  code --user-data-dir="$profile/user" --extensions-dir="$profile/extensions" \
  --disable-workspace-trust --extensionDevelopmentPath="$PWD/extensions/vscode" \
  --extensionTestsPath="$PWD/extensions/vscode/dist/test/extension.test.js" "$fixture"
```

To test Go, install Go 1.22+ and Delve, then substitute `check_go_dap` for `check_polyglot_dap` when creating the fixture. This test checks the Go source location, a local variable, reattachment after restart and **Run Without Debugging**.

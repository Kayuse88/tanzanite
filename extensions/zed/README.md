# Tanzanite for Zed

Launch a Rust Host and debug its Rust, Go, Node.js and Python services in one run. Both the Zed extension and its native DAP adapter are written in Rust. They work with either DCP runtime and require no Tanzanite CLI or `.debug()` calls.

## Install

1. Install Cargo and LLVM's `lldb-dap`. On macOS the adapter also tries `xcrun lldb-dap`. Run **zed: install dev extension** and select `extensions/zed/` from this repository. Zed builds the extension for `wasm32-wasip2`.
2. Merge [the example profiles](examples/debug.json) into `.zed/debug.json` in the repository root. For a conventional project with one Host, use the minimal profiles below.
3. Set breakpoints in the Host and services. Run **debugger: start** and select **Launch Host**. Choose the corresponding child session to step through a service or inspect its variables.

```json
[
  { "adapter": "Tanzanite", "label": "Launch Host", "request": "launch", "runtime": "rust" },
  { "adapter": "Tanzanite", "label": "Attach to web", "request": "attach", "resource": "web" }
]
```

Set `"runtime": "microsoft"` to use Microsoft DCP. If needed, select a specific Host with `"manifestPath": "host/Cargo.toml"`.

On first use, the [extension](src/lib.rs) writes the bundled [native adapter sources](adapter/src/) and lockfile to Zed's extension work directory. It runs `cargo build --locked` there and caches the executable. This requires permission to run Cargo and may download uncached Rust dependencies. A user-configured adapter binary path can point directly to a prebuilt `tanzanite-zed-adapter`.

## Language support

Automatic discovery requires a Host built with Tanzanite SDK 0.6.0 or later. For Go, use a build that includes the `go` feature and register the service with `add_go_app`. Other supported integrations include `add_rust_app`, `add_node_app` and `add_python_app`.

| Target | Prerequisite | Optional launch setting |
| --- | --- | --- |
| Host and Rust | LLVM `lldb-dap`. The adapter attaches to Rust services after DCP reports the PID, so a very early breakpoint can be missed. | `lldbPath` selects the executable. |
| Go | Install Go and [Delve](https://github.com/go-delve/delve). When you launch the Host, the adapter connects to each service's local Delve listener using [DAP remote attach](https://github.com/go-delve/delve/blob/master/Documentation/api/dap/README.md). | `dlvPath` or `TANZANITE_DLV_PATH` selects the `dlv` executable when it is outside `PATH`. |
| JavaScript | Node.js on `PATH` and the standalone `vscode-js-debug` server. The adapter checks Zed's cached JavaScript debugger, then `js-debug-adapter` on `PATH`. | `jsDebugPath` or `TANZANITE_JS_DEBUG_DAP` points to `js-debug/src/dapDebugServer.js` or the standalone executable. |
| Python | Install `debugpy` in the service's interpreter. The adapter also checks Zed's cached Debugpy package. | `debugpyPath` or `TANZANITE_DEBUGPY_PATH` points to a directory containing the `debugpy/` package. |

Use absolute paths for the debugger settings. If the Go, JavaScript or Python debugger is missing, the affected service runs with a warning. Arbitrary process commands, Bun and containers are outside automatic discovery.

## Sessions

Zed starts a parent session that launches the Host under LLDB. It checks the private Host API for each replica and starts a new child session when a service restarts. The Host stays attached between resource restarts. Node.js may show an extra child session for the actual script. Stopping the launch requests normal shutdown of the Host and its services.

Use `attach` to manually connect LLDB to an existing Host or native service. Omit `resource` for the Host or use an exact replica name such as `web-2`. Disconnecting an attached session leaves it running. Clients without DAP `startDebugging` support can still launch the Host alone.

## Development

Run these commands from `extensions/zed/`.

```sh
cargo test --locked --manifest-path adapter/Cargo.toml
cargo test --locked
cargo test --locked -- --ignored
cargo build --locked --release --target wasm32-wasip2
```

The ignored test compiles a fresh copy of the bundled adapter in a temporary directory. To test the launch and attach profiles with LLDB, run `python3 scripts/check_dap.py --extension --editor zed --attach` from the repository root.

To verify automatic child sessions with real debuggers, use Python 3.11+ with `debugpy`, install Node.js, and set `TANZANITE_JS_DEBUG_DAP` to the standalone server path. Run these commands from the repository root.

```sh
python3 scripts/check_polyglot_dap.py --runtime rust
python3 scripts/check_polyglot_dap.py --runtime microsoft
```

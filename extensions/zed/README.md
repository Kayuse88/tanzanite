# Tanzanite for Zed

Launch a Rust Host or attach to a running Host, local native service or replica. The extension and its debug adapter are written in Rust. Install Cargo and LLVM's `lldb-dap`. On macOS the adapter also tries `xcrun lldb-dap`. Node.js and the Tanzanite CLI are unnecessary.

## Install

1. Run **zed: install dev extension** and select `extensions/zed/` from this repository. Zed builds the extension for `wasm32-wasip2`.
2. Merge [the example profiles](examples/debug.json) into `.zed/debug.json` in the repository root. For a conventional project with one Host, use the minimal profiles below.
3. Set a breakpoint and run **debugger: start**.

```json
[
  { "adapter": "Tanzanite", "label": "Launch Host", "request": "launch", "runtime": "rust" },
  { "adapter": "Tanzanite", "label": "Attach to web", "request": "attach", "resource": "web" }
]
```

On first use, the [extension](src/lib.rs) writes the bundled [native adapter sources](adapter/src/) and lockfile to Zed's extension work directory. It runs `cargo build --locked` there and caches the executable. This requires permission to run Cargo and may download uncached Rust dependencies. A user-configured adapter binary path can point directly to a prebuilt `tanzanite-zed-adapter`. The `lldbPath` profile setting selects the separate LLVM executable.

The native adapter builds the selected Host and uses its private debug API to find running services. Attaching requires a Host built with that API. Disconnecting an attached session leaves it running. Stopping a launch requests normal shutdown of the Host and its services.

## Development

Run these commands from `extensions/zed/`.

```sh
cargo test --locked --manifest-path adapter/Cargo.toml
cargo test --locked
cargo test --locked -- --ignored
cargo build --locked --release --target wasm32-wasip2
```

The ignored test compiles a fresh copy of the bundled adapter in a temporary directory. To test the launch and attach profiles with LLDB, run `python3 scripts/check_dap.py --extension --editor zed --attach` from the repository root.

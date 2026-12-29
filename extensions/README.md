# Tanzanite debuggers

Each editor has its own extension, debug adapter and build. Both support the same Tanzanite launch and attach options. Install the extension for your editor, Cargo and LLVM's `lldb-dap`. On macOS both adapters also try `xcrun lldb-dap`.

| Editor | Implementation | Install from this checkout | Hello HTTP profiles |
| --- | --- | --- | --- |
| [VS Code](vscode/README.md) | TypeScript compiled for VS Code's bundled Node runtime | In `extensions/vscode/`, run `npm ci` and `npm run package`, then **Extensions: Install from VSIX…** | [launch.json](vscode/examples/launch.json) |
| [Zed](zed/README.md) | Rust WebAssembly extension and native Rust adapter | Run **zed: install dev extension** and select `extensions/zed/` | [debug.json](zed/examples/debug.json) |

If you installed a development extension from the old shared directory, install it again from the editor-specific path. Existing debug profiles still work.

Launch builds a Host with Cargo and automatically connects to local Rust, Node.js and Python resources. Each child session uses LLDB, the JavaScript debugger or debugpy. Restarting a resource gives its replacement a new session. Both DCP runtimes work without the Tanzanite CLI. Manual attach remains available for an existing Host or native process.

Use this checkout's SDK. The SDK published as 0.5.1 predates the debug API.

See the [debugging guide](../docs/debugging.md) for a walkthrough, configuration options and verification.

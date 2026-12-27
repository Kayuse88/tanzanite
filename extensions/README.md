# Tanzanite for VS Code and Zed

Launch a Rust Host under [LLDB](https://lldb.llvm.org/use/lldbdap.html) or attach to a running Host, native service or individual replica. The editor discovers running targets through the Host. No Tanzanite CLI or additional LLDB editor extension is needed.

Both extensions use `adapter.cjs` to build the Host with Cargo, resolve resource names to process IDs and manage shutdown. VS Code runs the script with its bundled Node runtime. The Zed extension embeds the same script in its WebAssembly module and asks Zed to run it with Node. The adapter forwards breakpoints, stepping and variable inspection to `lldb-dap`.

Install Cargo and LLVM's `lldb-dap` on the machine running your project. On macOS the adapter also tries `xcrun lldb-dap`. Use a Host built with the debug target API in this checkout. The published Tanzanite 0.5.1 SDK predates this API.

## VS Code

From the repository root, package the extension using Node.js and npm.

```sh
cd extensions
npx --yes @vscode/vsce@3 package --no-dependencies
```

Choose **Extensions → Install from VSIX…** and select the generated file. Open your project, set a Rust breakpoint and choose **Tanzanite** in **Run and Debug**. Use **Tanzanite: Attach to Running Target** in the Command Palette to select a running Host, service or replica.

For Hello HTTP, open the repository root and merge [these configurations](https://github.com/Kayuse88/tanzanite/blob/main/extensions/examples/launch.json) into `.vscode/launch.json`. Other projects can start with this minimal configuration.

```json
{
  "version": "0.2.0",
  "configurations": [
    { "type": "tanzanite", "name": "Launch Host", "request": "launch", "runtime": "rust" },
    { "type": "tanzanite", "name": "Attach to web", "request": "attach", "resource": "web" }
  ]
}
```

## Zed

Run **zed: install dev extension**, select the repository's `extensions/` directory and let Zed compile the extension with Rust and the `wasm32-wasip2` target. Zed supplies Node.js or uses `node` on PATH. The adapter is called **Tanzanite** and leaves other debugger profiles alone.

For Hello HTTP, open the repository root and merge [these profiles](https://github.com/Kayuse88/tanzanite/blob/main/extensions/examples/debug.json) into `.zed/debug.json`. For a conventional Host project, use the following profiles and run **debugger: start**.

```json
[
  { "adapter": "Tanzanite", "label": "Launch Host", "request": "launch", "runtime": "rust" },
  { "adapter": "Tanzanite", "label": "Attach to web", "request": "attach", "resource": "web" }
]
```

## Options

Both editors resolve `manifestPath` from the opened folder. Specify the Host package's Cargo.toml for workspaces with several Hosts. Use `bin` to choose a binary, `runtime` to select `rust` or `microsoft`, and `lldbPath` to override the LLVM executable. Launch also accepts `args`, `env` and `stopOnEntry`. For attach, omit `resource` to choose the Host. When several runs are active, select one with `runId`.

Disconnecting an attach session keeps the process running. Stopping a launch session requests normal Host shutdown. JavaScript and Python source debugging require their respective debuggers.

See the [debugging guide](https://github.com/Kayuse88/tanzanite/blob/main/docs/debugging.md) for a walkthrough and troubleshooting.

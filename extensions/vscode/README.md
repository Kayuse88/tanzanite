# Tanzanite for VS Code

Debug a Rust Host or attach to a running local Host, native service or replica. The extension and its debug adapter are written in TypeScript. VS Code runs the compiled adapter with its bundled Node runtime. No Tanzanite CLI or additional debugger extension is required.

Install Cargo and LLVM's `lldb-dap` on the machine running the workspace. On macOS, the adapter also tries `xcrun lldb-dap`. For attach, build the Host with a Tanzanite SDK that exposes `/v1/debug/targets`.

## Install from this checkout

With Node.js and npm installed, run these commands from the repository root.

```sh
cd extensions/vscode
npm ci
npm run package
```

In VS Code choose **Extensions: Install from VSIX…** and select the generated `.vsix` file.

## Start a session

Open the Host workspace, set a breakpoint in the Host and choose **Tanzanite** in **Run and Debug**. Once the Host is running, use **Tanzanite: Attach to Running Target** to choose a service or replica.

For the repository's Hello HTTP sample, merge [the example configurations](https://github.com/Kayuse88/tanzanite/blob/main/extensions/vscode/examples/launch.json) into `.vscode/launch.json`. For a project with a single Host, start with these configurations.

```json
{
  "version": "0.2.0",
  "configurations": [
    { "type": "tanzanite", "name": "Launch Host", "request": "launch", "runtime": "rust" },
    { "type": "tanzanite", "name": "Attach to web", "request": "attach", "resource": "web" }
  ]
}
```

Set `manifestPath` to the Host's Cargo.toml relative to the workspace folder if the project has multiple Hosts. Use `bin` to select a binary and `runtime` to choose `rust` or `microsoft`. Set `lldbPath` to override the LLVM executable. Launch also accepts `args`, `env` and `stopOnEntry`. For attach, omit `resource` to select the Host. Specify `runId` if multiple runs are active.

Disconnecting an attached session leaves the process running. Stopping a launched Host requests normal shutdown of its services. Use language-specific debuggers for JavaScript and Python source.

## Development

Run `npm test` to compile the extension and run its adapter tests. The TypeScript build emits `dist/extension.js` and `dist/adapter.js`. The [debugging guide](https://github.com/Kayuse88/tanzanite/blob/main/docs/debugging.md) explains how to test the adapter with LLDB and run the VS Code extension host test.

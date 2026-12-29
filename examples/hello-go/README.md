# Hello Go

The [Rust Host](host/src/main.rs) builds the [Go module](web/main.go) and runs it as a local service. The server uses only the Go standard library. It listens on the port supplied in `PORT` and reports readiness at `/health`.

Install Rust and Go 1.22 or later. From the repository root, run the example with the built-in Rust runtime.

```sh
TANZANITE_RUNTIME=rust cargo run -p hello-go
```

Alternatively, use the [Tanzanite CLI](../../README.md#run-a-packaged-release) from the example directory.

```sh
cd examples/hello-go
tanzanite run
```

Open the `http` endpoint for `web` in the dashboard. The response is `Hello from Go!`, and the console logs show `GET /`. With the CLI you can also run `tanzanite ps` and `tanzanite logs web` from the same directory. Press Ctrl+C to end the session.

For a module whose executable lives in a subdirectory, select that package relative to the module root.

```rust
use tanzanite::GoApp;

host.add_go_app("api", GoApp::new("../backend").package("./cmd/api"))?
    .http_endpoint("PORT");
```

To debug the example, install Delve (`dlv`) and open this directory in [VS Code or Zed](../../docs/debugging.md). Set a breakpoint on the greeting in `web/main.go`, launch the Host and visit the web endpoint.

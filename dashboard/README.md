# Tanzanite dashboard

Each Host serves its own SvelteKit dashboard on a dynamically assigned loopback port. Run a Host with the [Tanzanite CLI](../README.md#run-a-packaged-release) and open the **Dashboard** URL printed in the terminal. From the repository root, this example opens the browser automatically.

```sh
cargo run -p hello-http
```

Local service runs open the browser by default. Use `tanzanite run --no-open` or `TANZANITE_DASHBOARD_OPEN=0` to suppress the browser. Use `tanzanite run --no-dashboard` to skip the dashboard. The Host continues to collect OpenTelemetry for [CLI queries](../README.md#query-opentelemetry). The dashboard is embedded in `tanzanite`. Running it requires no Node.js installation.

Treat the printed URL as a credential. Its fragment contains a separate dashboard token that lets the browser read the session, control individual resources and stop the Host. The page removes the fragment and saves the token in tab-scoped session storage for reloads. To open a fresh tab, use the full URL from the terminal. Each new run gets its own URL.

## Review earlier runs

Open **Run history** in a running Host’s dashboard and select a previous run by start time or run ID. Use **Back to live** to return to the running session. The Host continues collecting live telemetry while you inspect history.

Select **Pin run** beside a recording to protect it from automatic cleanup. The Host keeps every pinned run plus the ten latest unpinned finished runs, including runs with the dashboard disabled. **Unpin run** restores normal cleanup at the next shutdown. Run pins are shared with the CLI and independent of pinned resources in the sidebar.

The **Read-only** view shows saved resource state, captured console output and telemetry. **Entire run** displays all retained records. Shorter time ranges end when the run finished. For interrupted runs the Host estimates that time from the last database write. Endpoint buttons copy the recorded address. Resource commands, input, console streaming and Host shutdown are available only in the live view.

## Share telemetry

Open **Session actions** or **Run details** and choose **Export telemetry**. The ZIP contains a versioned `manifest.json` with the current time window and resource summary, plus one JSON file per selected signal. Choose a service to include only records with that exact `service.name`. Linked spans in other services may then be unavailable. The archive omits the local workspace path, commands, process IDs and raw console output.

Choose **Export current snapshot** for a single JSON file containing the session and all three signals in the current time range. That snapshot includes the workspace path. Review either format for sensitive telemetry before sharing.

Use **Import telemetry** in the same menu to open another developer's file in a read-only view. The dashboard accepts Tanzanite ZIP archives, current and older JSON snapshots, filtered trace and structured log downloads, and JSON from `tanzanite otel logs`, `spans` or `metrics`. A CLI trace summary lacks span data, so export its spans to inspect a waterfall.

```sh
tanzanite otel spans --run "$id" --trace-id "$trace_id" --json > spans.json
```

Files stay in the current tab. Switching runs or reloading clears the imported view. Imported data never enters the Host's SQLite history and cannot control workloads. **Back to live** returns to the running session. Imports are limited to 32 MiB for the file and its uncompressed contents, 20,000 records per signal and 1,024 resources.

## Inspect a session

- Choose a resource to see its status, endpoints, PID and dependencies. The graph shows readiness and completion waits, endpoint references and services imported with `.reference()` or `.reference_as()`. Drag to pan, use the zoom controls, and select the percentage to fit the graph. **Export Mermaid** downloads the visible topology without paths, arguments or credentials.
- Open or copy a local HTTP or HTTPS URL from the resource details. Links use the scheme set by `.endpoint_scheme()` when present. Other endpoints copy the address and port.
- For services with periodic health checks, the list and graph show the latest result separately from the process state. A service can be **Running** and **Unhealthy** at the same time. Use **Filter** to select a health status, then open resource details to see the reason when available. Services without checks have no health label.
- After the Host is ready, use **Actions** in the resource list or open a resource’s details from the list or graph. **Stop** and **Restart** affect only the selected service. **Start** brings back a stopped or exited service. Startup tasks run once and have no controls. If a Host registers custom commands, open the resource details to run one. Each operation reserves the resource until it finishes.
- Services keep their published addresses. Other services keep running and may see connection failures while a dependency is down. Starting or restarting a container may recreate it and discard data outside its mounts. The dashboard asks for confirmation first.
- Resource details show the container **Lifetime**. Ending the Host session removes session containers and leaves running persistent containers available for reuse. Use **Stop** on a persistent container to stop it explicitly.
- Open **Console logs** to follow stdout or stderr. Select an individual replica or the combined stream. Unix processes declared with `.interactive()` also accept single-line input. Pause updates to read a snapshot. Download the visible results or use **⌘ K** or **Ctrl K** to jump to a resource or page.
- Use **Session actions** in the header to [share telemetry](#share-telemetry) or stop the whole session after confirmation.
- **Overview** shows request statistics when traces arrive. Otherwise, it shows running resources, endpoint count and uptime. P95 is the nearest-rank 95th percentile of observed trace duration. A trace counts as failed if any span reports an error. Resource activity bars show span and structured log counts relative to that resource’s peak.

The Host masks exact values of declared secrets and external connection strings in console streams, status messages and telemetry text. Partial values and transformed strings can still appear. Keep credentials out of logs and telemetry. See [secret handling](../README.md#parameters-secrets-and-reference-expressions).

## Send OpenTelemetry

Enable OpenTelemetry instrumentation and SDK exporters in your workloads. The Host sets `OTEL_SERVICE_NAME` to the resource name for local processes that have no service name configured. If neither exporter variable is already set, it supplies `OTEL_EXPORTER_OTLP_ENDPOINT` with a dedicated loopback address and `OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf`. Existing environment values take precedence. For manual OTLP/HTTP export, the dashboard origin shown in **Settings** also accepts telemetry for the same session.

The receiver accepts OTLP/HTTP JSON or Protobuf with optional gzip at `/v1/logs`, `/v1/traces` and `/v1/metrics`. Requests are limited to 4 MiB before and after decompression. The receiver accepts local telemetry without the browser token. Keep the service on loopback in a trusted development environment. Use `.otel_protocol(OtlpProtocol::Grpc)` to select OTLP/gRPC on the same receiver. Both transports record logs, traces and metrics in the same history. Dockerfile resources automatically use the collector through a private DCP tunnel. Use `.otel()` to opt other containers in, or `.otel_protocol(OtlpProtocol::Disabled)` to skip automatic exporter configuration. The tunnel exposes only telemetry ingestion.

The Metrics page shows a histogram’s latest distribution on the count chart, alongside the count and mean time series. Each distribution supports up to 512 buckets. An export can contain at most 32,768 buckets in total. The Host keeps up to 2,000 records per signal per run in SQLite and evicts older metrics as needed to keep at most 32,768 buckets. The live dashboard shows up to an hour of data, including services that use custom names. Resource-specific filters match the resource name against `service.name`. Missing spans or evicted records can affect trace summaries.

### Inspect span events and links

Open **Traces**, choose a trace and select a span in the waterfall to inspect timestamped events and their attributes. The Host retains up to 64 events and 16 KiB of event data per span. The optional `droppedEventsCount` includes omissions by the exporter and the Host. Use `tanzanite otel spans --trace-id <id> --json` for the same details in live or saved runs.

Span links connect related operations, including spans in other traces. Select a linked operation to follow it in the current time range. Each span can retain 64 links up to 16 KiB total. Missing targets may be outside the selected time window, unsampled or already evicted. The JSON output includes link attributes and optional `traceState`, `flags` and `droppedLinksCount` on the span.

### Follow a metric exemplar

When a service exports exemplars, select a chart marker or **View exemplars** in **Metrics**. Choose a data point to see its sample measurements and filtered attributes. Use **Open span** or **Open trace** to inspect a retained request. A sample without a matching trace still shows its value and time.

Gauges, sums, histograms and exponential histograms support up to 16 exemplars and 8 KiB of sample data per point. The Host reports omissions in `droppedExemplarsCount`. For histograms, look on the `.count` series. Exemplars use the original measurement unit.

## Develop the UI

Use Node.js 22.18+ on the 22.x line or Node.js 24+ and npm. Run these commands in `dashboard/`.

```sh
npm ci
npm run dev
```

Open the URL printed by Vite, normally [127.0.0.1:5180](http://127.0.0.1:5180). The development server runs a simulated **storefront** session. Sample endpoints copy their addresses. Live sessions only appear in the embedded dashboard.

## Verify and update the embedded UI

```sh
npm run check
npm test
npm run embed
```

`npm run build` generates the static client in `build/`. Its HTML includes the JavaScript, styles, fonts and logo. `npm run embed` runs this build, compresses the HTML and writes it alongside third-party notices in [dashboard-dist](../crates/tanzanite/dashboard-dist/). Commit both generated files with UI changes. Rebuild and run the Host to test against live resources and telemetry.

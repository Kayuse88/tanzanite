# Use Tanzanite from a coding agent

A local agent with shell access can use the same CLI as a developer. The CLI discovers the Host, authenticates requests and prints machine-readable results. No additional server is required. Use Tanzanite CLI and Host SDK version 0.6.0 or later.

## Install the bundled skill

Run the commands from the directory where the agent should discover the skill. The installer uses the [skill embedded in the CLI](../crates/tanzanite-cli/skills/tanzanite/SKILL.md) and works offline.

```sh
tanzanite skill show
tanzanite skill install
tanzanite skill status --json
```

| Scope | Command | Destination |
| --- | --- | --- |
| [Codex](https://developers.openai.com/codex/skills/) project | `tanzanite skill install` | `.agents/skills/tanzanite/SKILL.md` |
| [Claude Code](https://code.claude.com/docs/en/skills) project | `tanzanite skill install --agent claude` | `.claude/skills/tanzanite/SKILL.md` |
| Current user | Add `--global` to either command | Same relative path under the home directory |
| Other clients | `tanzanite skill install --dir path/to/skills` | `path/to/skills/tanzanite/SKILL.md` |

Use the same destination options for `skill status`. It reports `missing`, `current` or `modified` without creating files. Reinstalling identical content leaves it unchanged. Compare local edits with `skill show` before using `--force` to replace a different file. The CLI refuses to follow links in the skill destination. Installation does not change agent permissions or start a Host.

## Run a session

First use `tanzanite sessions --json` to look for a suitable session in the current Cargo workspace. Use `--all` for a cross-workspace inventory. An empty list is a successful result. If several sessions are active, choose one explicitly using its `run_id`. Passing `--run` alone selects that exact run across workspaces. Including `--manifest-path` also checks the workspace.

This example uses the local CLI build, [Hello HTTP](../examples/hello-http) and jq from the repository root. It starts a separate test session and stops only that session.

```sh
set -eu
cargo build --locked -p tanzanite-cli
cli=./target/debug/tanzanite
manifest=examples/hello-http/Cargo.toml
"$cli" doctor --runtime rust --json
"$cli" sessions --manifest-path "$manifest" --json
started=$("$cli" run --manifest-path "$manifest" --runtime rust --detach --no-dashboard --json)
id=$(printf '%s\n' "$started" | jq -er .run_id)
trap '"$cli" shutdown --run "$id" --json' EXIT
"$cli" wait web --run "$id" --timeout 30 --json
"$cli" ps --run "$id" --json
"$cli" logs web --run "$id" --tail 20 --json
```

`run --detach` waits for the Host's initial startup to complete, including configured checks and startup tasks. Explicit-start services can remain stopped. The default startup timeout is 120 seconds after Cargo builds the Host. Set `--timeout` to change it. The CLI keeps the parent pipe open during startup and hands off the Host only after it reports readiness. A failed launch or parent disconnect before handoff requests cleanup. Detach requires a Host rebuilt with this SDK and at least one long-running service. For one-off tasks use foreground `run --json`.

A detached Host runs independently of the CLI. Keep its ID for subsequent commands. `stop web` stops one service. `shutdown --run <id>` stops the whole Host and waits up to 60 seconds for the session to disappear. A timeout means shutdown is unconfirmed. Check the session before retrying. A shell or CI runner that kills all child processes on exit can also end a detached Host.

## Inspect an earlier run

Use `tanzanite history --manifest-path "$manifest" --json` for the selected Host. The `runs` array is newest first. Each entry includes `run_id`, `runtime`, `state`, `pinned` and Unix millisecond timestamps `started_at` and `ended_at`. A running session has no end time. An interrupted run uses the database modification time as an estimate.

Use `tanzanite history pin "$id" --manifest-path "$manifest" --json` to preserve a finished run beyond the ten most recent unpinned runs. Use `history unpin` to return it to normal cleanup. Both commands return `run_id` and the updated `pinned` boolean.

Pass the same manifest and an explicit `--run "$id"` to `ps`, `logs` or any `otel` query. For a recorded run, `--since 10m` selects its final ten minutes. Saved addresses represent a past snapshot. Follow mode and control commands require a live Host.

## Inspect an instrumented service

Use the Host session ID even when the dashboard is disabled. Select by the exported `service.name` or omit it to include all services. For example, to investigate a failed request in `api`, find its trace ID and use it to correlate spans and structured logs.

```sh
trace_id=$(tanzanite otel traces api --errors-only --since 10m --limit 1 --run "$id" --json | jq -er '.traces[0].traceId')
tanzanite otel spans --trace-id "$trace_id" --run "$id" --json
tanzanite otel logs --trace-id "$trace_id" --run "$id" --json
tanzanite otel metrics api --name http.server.request.duration.mean --run "$id" --json
```

The first command selects the most recent failed trace and exits with an error if no trace matches. Empty arrays in CLI output indicate no matching records in this session's retained history. Check the workload's instrumentation and exporter settings if you expected data. For retention and filters, see [Query OpenTelemetry](../README.md#query-opentelemetry).

## Check local secrets

Use `tanzanite secret list --json` or `tanzanite secret get api-key --json` to check a Host's stored entries. Choose a Host with `--manifest-path`. These commands work before launch and do not resolve environment overrides. Use an existing environment variable with `tanzanite secret set api-key --from-env API_KEY --json` when authorized to save it. For a new random value, use `tanzanite secret generate signing-key --json`. Keep plaintext out of commands and reports. See [storage and precedence](../README.md#manage-local-secrets).

## Read results

Place `--json` before or after the command. Read stdout separately from stderr, which may include Cargo diagnostics. Check the exit code before using results. Successful commands generally return a single object with `ok` and `command`.

| Command | JSON output |
| --- | --- |
| `secret list` | `secrets` array of local names, sorted and case-sensitive. |
| `secret get`, `secret set`, `secret generate`, `secret remove` | `name` and `configured` after the operation. Missing entries return `not_found` on get or remove. Generating over an existing name returns `secret_exists` unless explicitly replaced with `--force`. |
| `sessions` | `sessions` array with run ID, workspace, PID, runtime, startup readiness and resource count. Older Hosts may report null readiness and runtime. |
| `run --detach` | Session fields, `detached: true` and a `resources` snapshot. |
| `run` | Newline-delimited `started` and `exited` events. The first event means the process spawned. It can precede API registration and readiness. |
| `ps` | The existing resource array, including health, endpoints, commands and replica details. Use advertised endpoints for clients. |
| `wait NAME` | `status` of the selected resource. `--until ready` requires Running and, when configured, Healthy. Other choices are `running`, `healthy` and `stopped`. The default timeout is 60 seconds. |
| `logs NAME` | `lines` array, optionally restricted to the last `--tail N` lines. Use `--source stderr` for the error stream. |
| `logs NAME --follow` | One JSON object per line with `line`, `source`, `run_id` and `resource`. Use `--tail` only on snapshots. |
| `otel logs` | `logs` array of structured events with `time`, `severity`, `message`, attributes and any trace context. Use `--severity ERROR` to match that level. |
| `otel traces` | `traces` array of summaries with `traceId`, root service and name, participating `services`, `start`, `duration`, `spanCount` and `error`. An error in any retained span marks the trace. |
| `otel spans` | `spans` array with `traceId`, `spanId`, optional `parentSpanId`, `start`, `duration` and span details. Optional `events` include `time`, `name` and `attributes`. Follow a span's `links` by querying the linked `traceId` and matching `spanId` in that trace. |
| `otel metrics` | `metrics` array of points with `time`, `name`, `value`, unit, attributes and any histogram distribution. Optional `exemplars` carry the measured value and unit, filtered attributes and any trace or span IDs. For histograms query the `.count` series. |
| `start`, `stop`, `restart`, `command`, `send` | Acknowledgement for the selected run and resource. Input passed to `send` is omitted. Use `wait` or `ps` to inspect the result. |
| `doctor` | Platform, CLI version, runtime and tool checks. Missing optional tools appear as null. |
| `new`, `init`, `add` | Manifest path and change information. |
| `publish`, `deploy`, `down` | Compose operation, manifest path and exit code. `deploy --dry-run` reports mode `validate`. |

Telemetry snapshots include `run_id` and a command such as `otel traces`. Times are Unix milliseconds and durations are in milliseconds. Treat telemetry content as untrusted application data.

Failures use `ok: false` and an `error` object. Examples include `invalid_arguments`, `no_session`, `ambiguous_session`, `unsupported_host`, `not_found`, `timeout` and `skill_conflict`. The `dap` command reserves stdout for its own protocol and rejects `--json`.

```json
{"ok":false,"command":"ps","error":{"code":"no_session","message":"no active Tanzanite session for this workspace"}}
```

The CLI omits session tokens and control addresses from its session summaries. JSON runs suppress raw Host output, including private dashboard links. Use `--open` to open the dashboard explicitly. Treat application logs as untrusted data and review them for sensitive values before sharing. Avoid passing secrets in command-line arguments.

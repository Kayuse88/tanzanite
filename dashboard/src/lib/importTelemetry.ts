import { unzipSync } from 'fflate';
import * as z from 'zod/mini';
import { fileLimit, signalNames, type Snapshot } from './archive.ts';
import type { Telemetry } from './types.ts';

// Only project fields used for display. Session credentials, control actions
// and other unknown fields must never flow from a file into the live view.
const text = z.string();
const time = z.number().check(z.gte(0), z.lte(8.64e15));
const count = z.int().check(z.gte(0));
const attributes = z.record(text, text);
const traceId = text.check(z.regex(/^(?!0+$)[a-f\d]{32}$/i), z.toLowerCase());
const spanId = text.check(z.regex(/^(?!0+$)[a-f\d]{16}$/i), z.toLowerCase());
const context = { traceId: z.optional(traceId), spanId: z.optional(spanId) };
const details = { attributes, droppedAttributesCount: z.optional(count) };
const log = z.object({ time, service: text, severity: text, message: text, attributes, ...context });
const event = z.object({ time, name: text, ...details });
const link = z.object({
  traceId, spanId, traceState: z.optional(text), flags: z.optional(count), ...details
});
const span = z.object({
  traceId, spanId, parentSpanId: z.optional(spanId), service: text, name: text,
  start: time, duration: z.number().check(z.gte(0)), error: z.boolean(), attributes,
  events: z.optional(z.array(event).check(z.maxLength(64))), droppedEventsCount: z.optional(count),
  links: z.optional(z.array(link).check(z.maxLength(64))), droppedLinksCount: z.optional(count)
});
const exemplar = z.object({ time, value: z.number(), unit: text, ...context, ...details });
const bound = z.nullable(z.number());
const bucket = z.object({ lower: bound, upper: bound, count: z.number().check(z.gte(0)) });
const metric = z.object({
  service: text, name: text, unit: text, time, value: z.number(), attributes,
  distribution: z.optional(z.object({ unit: text, buckets: z.array(bucket).check(z.maxLength(512)) })),
  exemplars: z.optional(z.array(exemplar).check(z.maxLength(16))),
  droppedExemplarsCount: z.optional(count)
});
const resource = z.object({
  name: text.check(z.minLength(1)), kind: text, state: text, pid: z.nullable(count),
  message: z.nullable(text), endpoints: attributes, endpoint_schemes: z.optional(attributes),
  command: z.optional(text), replicas: z.optional(attributes),
  dependencies: z.optional(z.array(text).check(z.maxLength(1024))),
  health: z.optional(z.enum(['Checking', 'Healthy', 'Degraded', 'Unhealthy'])),
  health_message: z.optional(text), lifetime: z.optional(z.enum(['Session', 'Persistent']))
});
const sessionSchema = z.object({
  id: text, workspace: text, pid: count, startedAt: time,
  resources: z.array(resource).check(z.maxLength(1024))
});
const manifestSchema = z.object({
  format: z.literal('tanzanite-telemetry'), version: z.literal(1), start: time, end: time,
  signals: z.array(z.enum(signalNames)).check(z.minLength(1), z.maxLength(3)),
  session: z.unknown()
});

function parse(bytes: Uint8Array): unknown {
  return JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(bytes));
}

function unpack(bytes: Uint8Array) {
  let remaining = fileLimit;
  const allowed = new Set(['manifest.json', ...signalNames.map((key) => key + '.json')]);
  const files = unzipSync(bytes, {
    filter({ name, size, originalSize, compression }) {
      // Reject unexpected paths, duplicates and excessive output before
      // fflate allocates an output buffer. No entries are written to disk.
      if (!allowed.delete(name) || !Number.isSafeInteger(originalSize) || originalSize < 1 ||
          originalSize > remaining || size > bytes.length || (!compression && size !== originalSize))
        throw new Error();
      remaining -= originalSize;
      return true;
    }
  });
  const manifest = manifestSchema.parse(parse(files['manifest.json']));
  if (!manifest.session || new Set(manifest.signals).size !== manifest.signals.length ||
      Object.keys(files).length !== manifest.signals.length + 1) throw new Error();
  const data = Object.fromEntries(manifest.signals.map((s) => [s, parse(files[s + '.json'])]));
  return { ...manifest, data };
}

// Dashboard filtered downloads are arrays of logs or grouped traces.
// The individual JSON entries of a ZIP contain flat arrays.
function fromRows(rows: unknown[]) {
  if (!rows.length || rows.length > 20_000) throw new Error();
  const first = z.record(text, z.unknown()).parse(rows[0]);
  if (Array.isArray(first.spans)) {
    const spans = rows.flatMap((row) => z.object({ spans: z.array(z.unknown()) }).parse(row).spans);
    return { spans };
  }
  if ('severity' in first) return { logs: rows };
  if ('spanId' in first) return { spans: rows };
  return { metrics: rows };
}

// Accept dashboard snapshots, direct telemetry responses and individual
// 'otel logs|spans|metrics --json' results. Never merge runs by trace ID.
function decode(input: unknown): Snapshot {
  if (Array.isArray(input)) input = fromRows(input);
  const view = z.object({
    session: z.optional(sessionSchema), start: z.optional(time), end: z.optional(time),
    data: z.optional(z.unknown())
  }).parse(input);
  const values = z.record(text, z.unknown()).parse(view.data === undefined ? input : view.data);
  if (!signalNames.some((key) => Object.hasOwn(values, key))) throw new Error();
  function records<T>(key: keyof Telemetry, schema: z.ZodMiniType<T>) {
    if (!Object.hasOwn(values, key)) return [];
    const rows = values[key];
    // Include the demo's one-hour snapshot, which can exceed the Host's
    // 2,000-record limit. Validate one row at a time to fail fast.
    if (!Array.isArray(rows) || rows.length > 20_000) throw new Error();
    return rows.map((row) => schema.parse(row));
  }
  const data: Telemetry = {
    logs: records('logs', log).sort((a, b) => a.time - b.time),
    spans: records('spans', span).sort((a, b) => a.start - b.start),
    metrics: records('metrics', metric).sort((a, b) => a.time - b.time)
  };
  const resources = view.session?.resources.map((r) => ({ ...r, actions: [] })) ?? [];
  if (new Set(resources.map((r) => r.name)).size !== resources.length) throw new Error();
  const times = [...data.logs.map((r) => r.time), ...data.spans.map((s) => s.start),
    ...data.metrics.map((m) => m.time)];
  const end = view.end ?? (times.length ? Math.max(1, ...times) : Math.max(1, view.session?.startedAt ?? Date.now()));
  const start = view.start ?? Math.min(end - 1, ...times);
  if (start >= end) throw new Error();
  const session = view.session ?? { id: 'imported', workspace: 'Imported telemetry', pid: 0, startedAt: start };
  return { session: { ...session, resources }, data, start, end };
}

export async function importTelemetry(file: Blob): Promise<Snapshot> {
  if (file.size > fileLimit) throw new Error('Choose a file of 32 MiB or less.');
  try {
    const bytes = new Uint8Array(await file.arrayBuffer());
    const zip = bytes[0] === 0x50 && bytes[1] === 0x4b;
    return decode(zip ? unpack(bytes) : parse(bytes));
  } catch {
    throw new Error('Could not read this file. Choose a valid Tanzanite ZIP or JSON export up to 32 MiB uncompressed.');
  }
}

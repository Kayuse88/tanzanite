import { test } from 'node:test';
import assert from 'node:assert/strict';
import { strFromU8, strToU8, unzipSync, zipSync } from 'fflate';
import { exportArchive, fileLimit } from '../src/lib/archive.ts';
import { importTelemetry } from '../src/lib/importTelemetry.ts';
import { groupTraces } from '../src/lib/model.ts';
import { demoTelemetry, exampleSession } from '../src/lib/demo.ts';

const end = 1800000000000;
const start = end - 300_000;
const session = { ...exampleSession(end), workspace: '/home/private/storefront' };
const data = demoTelemetry(end, 5);
const view = { session, data, start, end };

test('export separates selected signals and shares only the matching service metadata', () => {
  const zip = unzipSync(exportArchive(view, ['logs', 'metrics'], 'api-service'));
  assert.deepEqual(Object.keys(zip).sort(), ['logs.json', 'manifest.json', 'metrics.json']);
  const manifest = JSON.parse(strFromU8(zip['manifest.json']));
  assert.equal(manifest.version, 1);
  assert.equal(manifest.start, start);
  assert.equal(manifest.end, end);
  assert.equal(manifest.session.workspace, 'storefront');
  assert.equal(manifest.session.resources.length, 1);
  const [api] = manifest.session.resources;
  assert.equal(api.name, 'api-service');
  assert.equal(api.command, undefined);
  assert.equal(api.pid, null);
  assert.deepEqual(api.actions, []);
  assert.deepEqual(api.dependencies, []);
  for (const signal of ['logs', 'metrics'] as const) {
    const rows = JSON.parse(strFromU8(zip[signal + '.json']));
    assert.ok(rows.length);
    assert.deepEqual(rows, JSON.parse(JSON.stringify(data[signal].filter((r) => r.service === 'api-service'))));
  }
});

test('export preserves spans and nested trace references across services', () => {
  const zip = unzipSync(exportArchive(view, ['spans']));
  const spans = JSON.parse(strFromU8(zip['spans.json']));
  assert.deepEqual(spans, JSON.parse(JSON.stringify(data.spans)));
  assert.ok(spans.some((s: { links?: unknown[] }) => s.links?.length));
});

const json = (value: unknown) => new Blob([JSON.stringify(value)]);

test('ZIP round trip keeps the selected window, nested details and disabled controls', async () => {
  const zip = exportArchive(view, ['spans', 'metrics']);
  const restored = await importTelemetry(new Blob([zip]));
  assert.deepEqual([restored.start, restored.end], [start, end]);
  assert.deepEqual(restored.data.logs, []);
  assert.ok(restored.session.resources.every((r) => !r.actions.length));
  for (const key of ['spans', 'metrics'] as const) {
    const rows = JSON.parse(JSON.stringify(data[key]));
    rows.sort((a: {start?: number, time: number}, b: {start?: number, time: number}) =>
      (a.start ?? a.time) - (b.start ?? b.time));
    assert.deepEqual(restored.data[key], rows);
  }
});

test('legacy snapshots drop credentials and resource controls on import', async () => {
  const input = { ...session, token: 'private', resources: session.resources.map((r) =>
    ({ ...r, interactive: true, commands: ['run'] })) };
  const restored = await importTelemetry(json({ session: input, data }));
  assert.equal(restored.session.id, session.id);
  assert.ok(!Object.hasOwn(restored.session, 'token'));
  assert.equal(restored.session.resources[0].interactive, undefined);
  assert.equal(restored.session.resources[0].commands, undefined);
  assert.deepEqual(restored.session.resources[0].actions, []);
  assert.equal(restored.data.logs.length, data.logs.length);
  assert.ok(restored.start < restored.end);
});

test('CLI JSON, grouped traces and individual signal files open without a Host snapshot', async () => {
  const logs = data.logs.slice(0, 3);
  for (const input of [logs, { ok: true, command: 'otel logs', logs }]) {
    const snapshot = await importTelemetry(json(input));
    assert.deepEqual(snapshot.data, { logs, spans: [], metrics: [] });
    assert.deepEqual(snapshot.session.resources, []);
  }
  const grouped = groupTraces(data.spans).slice(0, 3);
  const snapshot = await importTelemetry(json(grouped));
  assert.equal(snapshot.data.spans.length, grouped.flatMap((t) => t.spans).length);
  const single = await importTelemetry(json({ metrics: [data.metrics[0]] }));
  assert.ok(single.end > single.start);
  assert.equal(single.data.metrics.length, 1);
});

test('invalid records, duplicate resources and oversized selections fail before display', async () => {
  for (const input of [
    {}, { metrics: {} }, { spans: [{ ...data.spans[0], links: [{ spanId: 'x' }] }] },
    { logs: [null] }, { metrics: [{ ...data.metrics[0], time: -1 }] },
    { ...view, session: { ...session, resources: [session.resources[0], session.resources[0]] } },
    { ...view, start: end }, { logs: Array(20001).fill(null) }
  ]) await assert.rejects(importTelemetry(json(input)), /Could not read/);
  await assert.rejects(importTelemetry(new Blob([new Uint8Array(fileLimit + 1)])), /32 MiB/);
});

test('ZIP rejects unknown versions, missing entries, unexpected paths and excess output', async () => {
  const files = unzipSync(exportArchive(view, ['logs']));
  const manifest = JSON.parse(strFromU8(files['manifest.json']));
  const changed = (changes: object) => strToU8(JSON.stringify({ ...manifest, ...changes }));
  for (const entries of [
    { ...files, 'manifest.json': changed({ version: 2 }) },
    { 'manifest.json': files['manifest.json'] },
    { ...files, '../logs.json': files['logs.json'] },
    { ...files, 'manifest.json': changed({ signals: ['spans'] }) }
  ]) await assert.rejects(importTelemetry(new Blob([zipSync(entries)])), /Could not read/);

  const zip = zipSync(files);
  // The central directory specifies the uncompressed size before inflation.
  const directory = new DataView(zip.buffer).getUint32(zip.length - 6, true);
  new DataView(zip.buffer).setUint32(directory + 24, fileLimit + 1, true);
  await assert.rejects(importTelemetry(new Blob([zip])), /Could not read/);
});

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { strFromU8, unzipSync } from 'fflate';
import { exportArchive } from '../src/lib/archive.ts';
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

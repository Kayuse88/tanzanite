import assert from 'node:assert/strict';
import { test } from 'node:test';
import { api, connect, consolePath, controlResource, loadView, pastRuns, setRunPinned } from '../src/lib/api.ts';

test('only authenticated dashboard requests reach the Host and reloads reuse the tab token', async (t) => {
  const storage = new Map<string, string>();
  const previous = Object.getOwnPropertyDescriptor(globalThis, 'sessionStorage');
  Object.defineProperty(globalThis, 'sessionStorage', {
    configurable: true,
    value: { getItem: storage.get.bind(storage), setItem: storage.set.bind(storage) }
  });
  t.after(() => {
    if (previous) Object.defineProperty(globalThis, 'sessionStorage', previous);
    else Reflect.deleteProperty(globalThis, 'sessionStorage');
  });
  const requests: Request[] = [];
  t.mock.method(globalThis, 'fetch', (path: string, options: RequestInit) => {
    requests.push(new Request(new URL(path, 'http://127.0.0.1:5000'), options));
    return Promise.resolve(new Response());
  });

  connect(null);
  await assert.rejects(api('/api/sessions'));
  connect('test-secret');
  await api('/api/sessions');
  connect(null);
  await api('/api/sessions/run/logs?name=web&follow=true');
  await api('/api/sessions/run/stop', { method: 'POST' });
  connect('');
  await assert.rejects(api('/api/sessions'));

  assert.equal(requests.length, 3);
  for (const request of requests) {
    assert.equal(request.headers.get('x-tanzanite-token'), 'test-secret');
    assert.equal(request.mode, 'same-origin');
    assert.equal(request.redirect, 'error');
    assert.ok(!request.url.includes('test-secret'));
  }
  assert.equal(requests[2].method, 'POST');
  assert.equal(requests[2].headers.get('x-tanzanite'), 'dashboard');
});

test('resource commands target only the named service and surface Host errors', async (t) => {
  const requests: Request[] = [];
  t.mock.method(globalThis, 'fetch', (path: string, options: RequestInit) => {
    requests.push(new Request(new URL(path, 'http://127.0.0.1:5000'), options));
    return Promise.resolve(
      path.endsWith('/restart')
        ? new Response('Already starting', { status: 409 })
        : new Response(null, { status: 204 })
    );
  });
  connect('test-secret');
  t.after(() => connect(''));
  await controlResource('run', 'web', 'stop');
  await controlResource('run', 'web', 'start');
  await assert.rejects(controlResource('run', 'api/v2', 'restart'), /Already starting/);
  assert.deepEqual(requests.map((r) => new URL(r.url).pathname), [
    '/api/sessions/run/resources/web/stop',
    '/api/sessions/run/resources/web/start',
    '/api/sessions/run/resources/api%2Fv2/restart'
  ]);
  for (const request of requests) {
    assert.equal(request.method, 'POST');
    assert.equal(request.headers.get('x-tanzanite-token'), 'test-secret');
    assert.equal(request.headers.get('x-tanzanite'), 'dashboard');
  }
});

test('history requests are authenticated, scoped to a run and never follow console streams', async (t) => {
  const run = { id: 'previous', startedAt: 100, endedAt: 300, state: 'completed', runtime: 'rust' };
  const records = { logs: [], spans: [], metrics: [] };
  const responses = [[run], run, records, [{ id: 'live' }], records];
  const controller = new AbortController();
  const paths: string[] = [];
  t.mock.method(globalThis, 'fetch', async (path: string, options: RequestInit) => {
    paths.push(path);
    assert.equal(options.signal, controller.signal);
    assert.equal(new Headers(options.headers).get('x-tanzanite-token'), 'secret');
    assert.equal(options.method ?? 'GET', 'GET');
    return Response.json(responses.shift());
  });
  connect('secret');
  t.after(() => connect(''));
  assert.deepEqual(await pastRuns(controller.signal), [run]);
  const { session, telemetry } = await loadView(run, controller.signal);
  assert.deepEqual(session, run);
  assert.deepEqual(telemetry, records);
  const live = await loadView(undefined, controller.signal);
  assert.equal(live.session.id, 'live');
  assert.deepEqual(paths.slice(0, 4), [
    '/api/runs', '/api/runs/previous', '/api/runs/previous/telemetry?since=0', '/api/sessions'
  ]);
  assert.match(paths[4], /^\/api\/telemetry\?since=\d+$/);
  assert.equal(consolePath('previous', 'web', 'stderr', true, false),
    '/api/runs/previous/logs?name=web&source=stderr');
  assert.equal(consolePath('live', 'web', 'stdout', false, false),
    '/api/sessions/live/logs?name=web&source=stdout&follow=true');
});

test('expired or mismatched historical snapshots never pick up data from the live Host', async (t) => {
  const run = { id: 'previous', startedAt: 100, endedAt: null, state: 'interrupted', runtime: 'rust' };
  let expired = false;
  const paths: string[] = [];
  t.mock.method(globalThis, 'fetch', async (path: string) => {
    paths.push(path);
    return expired ? new Response('', { status: 404 }) : Response.json({ id: 'live' });
  });
  connect('secret');
  t.after(() => connect(''));
  const { signal } = new AbortController();
  await assert.rejects(loadView(run, signal), /Unexpected run/);
  expired = true;
  await assert.rejects(loadView(run, signal), /unavailable/);
  assert.ok(paths.every((path) => path.startsWith('/api/runs/previous')));
});

test('run pins use authenticated dashboard POSTs with an explicit retention state', async (t) => {
  const { signal } = new AbortController();
  const updates: unknown[] = [];
  t.mock.method(globalThis, 'fetch', async (path: string, options: RequestInit) => {
    assert.equal(path, '/api/runs/previous/pin');
    assert.equal(options.method, 'POST');
    assert.equal(options.signal, signal);
    const headers = new Headers(options.headers);
    assert.equal(headers.get('x-tanzanite-token'), 'secret');
    assert.equal(headers.get('x-tanzanite'), 'dashboard');
    assert.equal(headers.get('content-type'), 'application/json');
    updates.push(JSON.parse(String(options.body)));
    return new Response(null, { status: updates.length === 1 ? 204 : 404 });
  });
  connect('secret');
  t.after(() => connect(''));
  await setRunPinned('previous', true, signal);
  await assert.rejects(setRunPinned('previous', false, signal), /retention/);
  assert.deepEqual(updates, [{ pinned: true }, { pinned: false }]);
});

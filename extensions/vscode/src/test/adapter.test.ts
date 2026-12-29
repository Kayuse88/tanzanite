import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { once } from 'node:events';
import * as fs from 'node:fs';
import * as http from 'node:http';
import * as os from 'node:os';
import * as path from 'node:path';
import { Readable } from 'node:stream';
import { test } from 'node:test';
import { messages } from '../adapter';
import { selectHost } from '../cargo';
import { debugInfo, Generations, resourceConfig, type DebugTarget } from '../debug';
import { listTargets, selectTarget, type Target } from '../sessions';

test('DAP reader preserves split UTF-8 characters and multiple frames', async () => {
    const packet = { type: 'event', event: 'output', body: { output: '서비스' } };
    const body = JSON.stringify(packet);
    const frame = Buffer.from('Content-Length: ' + Buffer.byteLength(body) + '\r\n\r\n' + body);
    const split = frame.indexOf('서비스') + 1;
    const chunks = [frame.subarray(0, 4), frame.subarray(4, split),
        Buffer.concat([frame.subarray(split), frame])];
    const read = async (chunks: Buffer[]) => {
        const result = [];
        for await (const item of messages(Readable.from(chunks))) result.push(item);
        return result;
    };
    assert.deepEqual(await read(chunks), [packet, packet]);
    await assert.rejects(read([chunks[0]]), /Truncated/);
    await assert.rejects(read([Buffer.from('Content-Length: 999999999\r\n\r\n')]), /Invalid/);
});

test('selects one SDK Host and a Cargo binary without defaulting to the CLI', () => {
    const pkg = {
        name: 'demo', id: 'demo', manifest_path: __filename,
        dependencies: [{ name: 'tanzanite', features: ['rust'] }],
        targets: ['demo', 'worker'].map(name => ({ name, kind: ['bin'] })),
    };
    const cli = { ...pkg, name: 'cli', dependencies: [{ name: 'tanzanite', features: ['cargo'] }] };
    const workspace = { manifest: __dirname, packages: [cli, pkg] };
    assert.equal(selectHost(workspace).name, 'demo');
    assert.equal(selectHost(workspace, 'worker').name, 'worker');
    assert.throws(() => selectHost(workspace, 'missing'), /Set bin/);
    assert.throws(() => selectHost({ ...workspace, packages: [pkg, pkg] }), /manifestPath/);
});

test('requires an exact Host run and replica, even for a resource named host', () => {
    const host: Target = { kind: 'host', name: 'host', runId: 'a', language: 'rust', pid: 123, program: 'demo' };
    const process: Target = { ...host, kind: 'process', resource: 'host', language: 'native' };
    const replica = { ...process, resource: 'web', name: 'web-2' };
    const all = [host, process, replica];
    assert.equal(selectTarget(all), host);
    assert.equal(selectTarget(all, 'host'), process);
    assert.equal(selectTarget(all, 'web-2'), replica);
    assert.throws(() => selectTarget(all, 'web'), /web-2/);
    assert.throws(() => selectTarget(all, 'other'), /No running/);
    assert.throws(() => selectTarget([...all, { ...host, runId: 'b' }]), /runId/);
    assert.throws(() => selectTarget([{ ...process, language: 'python' }], 'host'), /python debugger/);
});

test('discovers private local sessions, rechecks PIDs and never returns credentials', async t => {
    const before = process.env.TANZANITE_RUNTIME_DIR;
    const root = fs.mkdtempSync(path.join(os.tmpdir(), 'tanzanite editor '));
    const dir = path.join(root, 'sessions');
    fs.mkdirSync(dir, { mode: 0o700 });
    process.env.TANZANITE_RUNTIME_DIR = root;
    const run_id = randomUUID();
    const token = randomUUID();
    const workspace = fs.realpathSync(fs.mkdtempSync(path.join(root, 'workspace')));
    fs.writeFileSync(path.join(workspace, 'Cargo.toml'), '[workspace]\nresolver = "2"\n');
    const host = { kind: 'host', name: 'host', language: 'rust', pid: 42, program: 'demo' };
    const web = { ...host, name: 'web', kind: 'process', resource: 'web', pid: 123 };
    const response = { version: 1, run_id, targets: [host, web] };
    let requests = 0;
    const server = http.createServer((req, res) => {
        requests++;
        assert.equal(req.url, '/v1/debug/targets');
        assert.equal(req.headers.authorization, 'Bearer ' + token);
        res.end(JSON.stringify(response));
    });
    t.after(() => {
        server.close();
        if (before === undefined) delete process.env.TANZANITE_RUNTIME_DIR;
        else process.env.TANZANITE_RUNTIME_DIR = before;
        fs.rmSync(root, { recursive: true, force: true });
    });
    server.listen(0, '127.0.0.1');
    await once(server, 'listening');
    const address = server.address();
    assert(address && typeof address === 'object');
    const descriptor = { run_id, token, workspace, pid: host.pid, address: '127.0.0.1:' + address.port };
    for (const entry of [descriptor, { ...descriptor, workspace: root, run_id: randomUUID() },
        { ...descriptor, run_id: randomUUID(), address: 'localhost:' + address.port }]) {
        fs.writeFileSync(path.join(dir, entry.run_id + '.json'), JSON.stringify(entry), { mode: 0o600 });
    }
    const first = await listTargets(workspace);
    assert.equal(requests, 1);
    assert.equal(first[1].pid, 123);
    assert.equal(JSON.stringify(first).includes(token), false);
    web.pid = 456;
    assert.equal((await listTargets(workspace, { runId: run_id }))[1].pid, 456);
    response.run_id = randomUUID();
    await assert.rejects(listTargets(workspace), /Unexpected debug target/);
    if (process.getuid) {
        fs.chmodSync(dir, 0o755);
        await assert.rejects(listTargets(workspace), /private/);
    }
});

test('automatic target data cannot select executables, endpoints outside loopback or another language', () => {
    const id = randomUUID();
    const web: Target = { kind: 'process', name: 'web-1', language: 'javascript', runId: randomUUID(),
        resource: 'web', program: '/untrusted', pid: 1024 };
    const input = { id, adapter: 'node' as const, port: 31010, program: 'arbitrary', address: 'elsewhere' };
    const debug = debugInfo(web, input)!;
    assert.deepEqual(debug, { id, adapter: 'node', port: 31010 });
    const config = resourceConfig({ ...web, debug }, false);
    assert.equal(config.type, 'node');
    assert.equal(config.request, 'attach');
    assert.equal(config.address, '127.0.0.1');
    assert.equal(config.program, undefined);
    assert.equal(config.continueOnAttach, true);
    for (const port of [-1, 0, 65536, 1.3]) assert.throws(() => debugInfo(web, { ...input, port }));
    assert.throws(() => debugInfo(web, { ...input, id: 'bad' }));
    assert.throws(() => debugInfo({ ...web, kind: 'host' }, input));
    assert.throws(() => debugInfo({ ...web, language: 'rust' }, input));
    assert.throws(() => debugInfo({ ...web, name: '${command:untrusted}' }, input));
    assert.equal(debugInfo(web), undefined);
    const python: DebugTarget = { ...web, language: 'python', debug: { adapter: 'debugpy', id, port: 31622 } };
    assert.equal(resourceConfig(python, true).type, 'debugpy');
    assert.equal(resourceConfig(python, false).type, 'tanzanite');
    assert.deepEqual(resourceConfig(python, false).connect, { host: '127.0.0.1', port: 31622 });
});

test('Go uses the current Host Delve listener and a remote attach request', () => {
    const worker: Target = { kind: 'process', name: 'worker', language: 'go', runId: randomUUID(),
        resource: 'worker', program: '/untrusted', pid: 1337 };
    const id = randomUUID();
    const input = { adapter: 'delve' as const, id, port: 41300, host: 'elsewhere', mode: 'local' };
    const debug = debugInfo(worker, input)!;
    assert.deepEqual(debug, { id, adapter: 'delve', port: 41300 });
    assert.deepEqual(resourceConfig({ ...worker, debug }, false), {
        name: 'Tanzanite: worker', type: 'tanzanite', request: 'attach', mode: 'remote', tanzaniteInstance: id,
    });
    for (const port of [0, -1, 1.5, 65536]) assert.throws(() => debugInfo(worker, { ...input, port }));
    assert.throws(() => debugInfo({ ...worker, language: 'rust' }, input));
    assert.throws(() => debugInfo(worker, { ...input, adapter: 'debugpy' }));
    assert.throws(() => debugInfo(worker, { id, adapter: 'lldb' }));
});

test('one attach per replica generation and no stale Rust PID on restart', () => {
    const generations = new Generations();
    const item = (name: string, pid: number): DebugTarget => ({ kind: 'process', name, resource: 'api',
        language: 'rust', runId: 'run', program: 'api', pid, debug: { adapter: 'lldb', id: randomUUID() } });
    const first = item('api-1', 42);
    const second = item('api-2', 43);
    const restarted = item('api-1', 42);
    assert.deepEqual(generations.update([first, second]).added, [first, second]);
    assert.deepEqual(generations.update([second, first]).added, []);
    assert.throws(() => generations.update([first, first]));
    assert.deepEqual(generations.update([restarted, second]), { added: [restarted], removed: [first.debug.id] });
    assert.equal(generations.get(first.debug.id), undefined);
    assert.throws(() => selectTarget([restarted], first.name, first.debug.id, first.pid), /restarted/);
    assert.throws(() => selectTarget([first], first.name, first.debug.id, second.pid), /restarted/);
    assert.equal(selectTarget([first], first.name, first.debug.id, first.pid), first);
    const rust = resourceConfig(first, true);
    assert.equal(rust.resource, first.name);
    assert.equal(rust.runId, 'run');
    assert.equal(rust.type, 'tanzanite');
});

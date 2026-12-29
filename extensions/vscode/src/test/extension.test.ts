// Run in an isolated VS Code extension host with examples/hello-http or
// a polyglot, monorepo or Go fixture from scripts/ open.
import assert from 'node:assert/strict';
import * as fs from 'node:fs';
import * as path from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { debug, workspace, Uri, Location, Position, SourceBreakpoint, type DebugSession } from 'vscode';
import type { DebugProtocol as DAP } from '@vscode/debugprotocol';
import { control, listTargets, readTargets, sessions as hostSessions } from '../sessions';

async function waitFor<T>(getValue: () => T | Promise<T>, description: string): Promise<NonNullable<T>> {
    const end = Date.now() + 120_000;
    while (Date.now() < end) {
        const value = await getValue();
        if (value) return value;
        await sleep(250);
    }
    throw new Error(`Timed out waiting for ${description}`);
}

export async function run() {
    const folder = workspace.workspaceFolders?.[0];
    assert(folder, 'Open examples/hello-http to run this test');
    assert(process.env.TANZANITE_RUNTIME_DIR, 'Set a private test runtime directory');
    const dir = path.join(process.env.TANZANITE_RUNTIME_DIR, 'sessions');
    const registered = () => fs.existsSync(dir) && fs.readdirSync(dir).some(file => file.endsWith('.json'));
    assert(!registered(), 'Use an empty test runtime directory');
    const breakpoints = new Map<string, SourceBreakpoint>();
    const sessions = new Map<string, DebugSession>();
    const attached = new Set<string>();
    type Hit = { session: DebugSession; stop: DAP.StoppedEvent['body'] };
    const stopped = new Map<string, Hit>();
    const polyglot = fs.existsSync(path.join(folder.uri.fsPath, 'worker.py'));
    const monorepo = fs.existsSync(path.join(folder.uri.fsPath, 'turbo.json'));
    const go = fs.existsSync(path.join(folder.uri.fsPath, 'go-service/main.go'));
    const files = new Map([['Host', 'src/main.rs']]);
    if (polyglot) {
        files.set('api', 'api/src/main.rs');
        files.set('web', 'web.js');
        files.set('worker', 'worker.py');
    } else if (monorepo) {
        for (const name of ['web', 'api']) files.set(name, 'packages/' + name + '/server.cjs');
    } else if (go) {
        files.set('worker', 'go-service/main.go');
    }
    const marker = polyglot || monorepo || go ? 'BREAK' : 'host.add_rust_app';
    for (const [name, file] of files) {
        const source = Uri.joinPath(folder.uri, file);
        const line = fs.readFileSync(source.fsPath, 'utf8').split('\n').findIndex(s => s.includes(marker));
        assert(line >= 0, 'Missing breakpoint marker in ' + file);
        breakpoints.set(name, new SourceBreakpoint(new Location(source, new Position(line, 0))));
    }

    const tracker = debug.registerDebugAdapterTrackerFactory('*', {
        createDebugAdapterTracker(session) {
            sessions.set(session.id, session);
            console.log('Starting', session.name, session.type, session.parentSession?.name);
            return {
                onDidSendMessage(message) {
                    if (message.type === 'response' && message.command === 'attach' && message.success) {
                        attached.add(session.id);
                    }
                    if (message.event === 'stopped') {
                        console.log('Stopped', session.name, message.body.reason, message.body.description ?? '');
                        stopped.set(session.id, { session, stop: message.body });
                    }
                    if (message.type === 'response' && !message.success) {
                        console.warn('Failed', session.name, message.command, message.message);
                    }
                },
            };
        }
    });
    const terminated = debug.onDidTerminateDebugSession(session => {
        console.log('Terminated', session.name);
        sessions.delete(session.id);
        stopped.delete(session.id);
        attached.delete(session.id);
    });
    debug.addBreakpoints([...breakpoints.values()]);
    try {
        const launch = {
            type: 'tanzanite', request: 'launch', name: 'Launch Host', runtime: process.env.TEST_RUNTIME || 'rust',
            ...(go && { dlvPath: process.env.TANZANITE_DLV_PATH }),
            env: { TANZANITE_DASHBOARD: '0' }
        };
        assert(await debug.startDebugging(folder, launch));
        const root = Array.from(sessions.values()).find(s => !s.parentSession);
        assert(root);
        const verifyBreakpoint = async (name: string, instance?: string) => {
            const hit: Hit = await waitFor(() => [...stopped.values()].find(entry => {
                let child = entry.session;
                while (child.parentSession && child.parentSession.id !== root.id) child = child.parentSession;
                // VS Code can append a numeric suffix when two generations overlap.
                return child.parentSession?.id === root.id && (instance
                    ? child.configuration.tanzaniteInstance === instance
                    : child.name === 'Tanzanite: ' + name);
            }), name + ' breakpoint');
            const { session, stop } = hit;
            stopped.delete(session.id);
            assert.equal(stop.reason, 'breakpoint');
            const stack: DAP.StackTraceResponse['body'] = await session.customRequest('stackTrace', { threadId: stop.threadId, levels: 1 });
            const frame = stack.stackFrames[0];
            assert(frame.source?.path);
            const point = breakpoints.get(name)!;
            assert.equal(fs.realpathSync(frame.source.path), fs.realpathSync(point.location.uri.fsPath));
            assert.equal(frame.line, point.location.range.start.line + 1);
            if (go && name === 'worker') {
                const { scopes }: DAP.ScopesResponse['body'] = await session.customRequest('scopes', { frameId: frame.id });
                const { variables }: DAP.VariablesResponse['body'] = await session.customRequest('variables', {
                    variablesReference: scopes[0].variablesReference
                });
                assert(variables.some(v => v.name === 'item' && v.value === '42'));
            }
            if (polyglot && name === 'api') debug.removeBreakpoints([point]);
            await session.customRequest('continue', { threadId: stop.threadId });
            console.log('Verified', name, 'source breakpoint');
            return session;
        };
        const verifyNoDebug = async () => {
            debug.removeBreakpoints([...breakpoints.values()]);
            assert(await debug.startDebugging(folder, { ...launch, name: 'Run Host' }, { noDebug: true }));
            await waitFor(registered, 'Run Without Debugging registration');
            const targets = await waitFor(async () => {
                const list = await listTargets(folder.uri.fsPath);
                return list.length === files.size ? list : undefined;
            }, 'resources without debuggers');
            assert(!targets.some(t => t.debug));
            assert.equal(sessions.size, 1);
            await debug.stopDebugging([...sessions.values()][0]);
            await waitFor(() => !registered(), 'Run Without Debugging shutdown');
            console.log('Verified Run Without Debugging.');
        };
        for (const name of files.keys()) await verifyBreakpoint(name);
        await waitFor(registered, 'Host registration');
        const rustName = polyglot ? 'api' : 'web';
        const attachedRust = () => waitFor(() => Array.from(sessions.values()).find(s =>
            s.parentSession?.id === root.id && s.configuration.resource === rustName && attached.has(s.id)),
            'automatic Rust attach');
        const findRust = async () => (await listTargets(folder.uri.fsPath)).find(t => t.name === rustName);
        if (polyglot || monorepo || go) {
            const api = polyglot ? await attachedRust() : undefined;
            const [host] = hostSessions(fs.realpathSync(folder.uri.fsPath), api?.configuration.runId);
            assert(host);
            const restarts = polyglot ? ['worker', 'web'] : [...files.keys()].filter(name => name !== 'Host');
            for (const name of restarts) {
                const old = Array.from(sessions.values()).find(s => s.name === 'Tanzanite: ' + name);
                assert(old);
                await control(host, 'POST', `resources/${name}/restart`);
                // The old process can report its termination signal as a stop.
                const instance = await waitFor(async () => {
                    const targets = await readTargets(host);
                    const id = targets.find(t => t.name === name)?.debug?.id;
                    return id && id !== old.configuration.tanzaniteInstance ? id : undefined;
                }, name + ' replacement');
                const child = await verifyBreakpoint(name, instance);
                if (go) {
                    assert.equal(child.type, 'tanzanite');
                    assert.equal(child.configuration.mode, 'remote');
                    assert.notEqual(old.configuration.tanzaniteInstance, child.configuration.tanzaniteInstance);
                }
                await waitFor(() => !sessions.has(old.id), 'old ' + name + ' shutdown');
                if (api) {
                    assert.equal((await findRust())?.pid, api.configuration.expectedPid);
                    assert(sessions.has(api.id), 'Rust debugger disconnected on sibling restart');
                }
            }
            if (!api) {
                await debug.stopDebugging(root);
                await waitFor(() => sessions.size === 0 && !registered(), 'application shutdown');
                if (go) {
                    console.log('Verified Go breakpoints and Delve reattachment after restart.');
                    await verifyNoDebug();
                    return;
                }
                const events = fs.readFileSync(path.join(folder.uri.fsPath, 'events'), 'utf8').trim().split('\n');
                assert.deepEqual(events, ['preinstall', 'build', 'build', 'build', 'build']);
                console.log('Verified shared install and app breakpoints after Turbo prerequisite builds.');
                return;
            }
            await control(host, 'POST', 'resources/api/restart');
            await waitFor(() => !sessions.has(api.id), 'old Rust service shutdown');
            debug.addBreakpoints([breakpoints.get('api')!]);
            const replacement = await verifyBreakpoint('api');
            assert.notEqual(api.configuration.tanzaniteInstance, replacement.configuration.tanzaniteInstance);
        }
        const rust = await attachedRust();
        const target = await waitFor(findRust, 'Rust resource registration');
        await debug.stopDebugging(rust);
        await waitFor(() => !sessions.has(rust.id), 'service detach');
        await sleep(700);
        assert.equal((await findRust())?.pid, target.pid);
        assert(!Array.from(sessions.values()).some(s => s.configuration.resource === rustName));
        await debug.stopDebugging(root);
        await waitFor(() => sessions.size === 0, 'debugger shutdown');
        await waitFor(() => !registered(), 'Host unregistration');
        console.log('Automatic child debugging, detach and Host shutdown verified.');
        if (polyglot) await verifyNoDebug();
    } finally {
        for (const session of [...sessions.values()].reverse()) await debug.stopDebugging(session);
        debug.removeBreakpoints([...breakpoints.values()]);
        tracker.dispose();
        terminated.dispose();
    }
}

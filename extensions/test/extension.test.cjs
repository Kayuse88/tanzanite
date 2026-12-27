'use strict';

// Run in an isolated VS Code extension host with examples/hello-http open.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { setTimeout: sleep } = require('node:timers/promises');

async function waitFor(getValue, description) {
    const end = Date.now() + 120_000;
    while (Date.now() < end) {
        const value = await getValue();
        if (value) return value;
        await sleep(250);
    }
    throw new Error(`Timed out waiting for ${description}`);
}

exports.run = async () => {
    const vscode = require('vscode');
    const { listTargets } = require('../adapter.cjs');
    const { debug, workspace, Uri, Location, Position, SourceBreakpoint } = vscode;
    const [folder] = workspace.workspaceFolders;
    const source = Uri.joinPath(folder.uri, 'src/main.rs');
    const line = fs.readFileSync(source.fsPath, 'utf8').split('\n').findIndex(s => s.includes('host.add_rust_app'));
    assert(line >= 0, 'Open examples/hello-http to run this test');
    assert(process.env.TANZANITE_RUNTIME_DIR, 'Set a private test runtime directory');
    const dir = path.join(process.env.TANZANITE_RUNTIME_DIR, 'sessions');
    const registered = () => fs.existsSync(dir) && fs.readdirSync(dir).some(file => file.endsWith('.json'));
    assert(!registered(), 'Use an empty test runtime directory');
    const breakpoint = new SourceBreakpoint(new Location(source, new Position(line, 0)));
    const sessions = new Map();
    let stopped, attached;
    const tracker = debug.registerDebugAdapterTrackerFactory('tanzanite', {
        createDebugAdapterTracker(session) {
            const kind = session.configuration.request;
            sessions.set(kind, session);
            return {
                onDidSendMessage(message) {
                    if (kind === 'launch' && message.event === 'stopped') stopped = message.body;
                    if (message.type === 'response' && message.command === 'attach') attached = message;
                }
            };
        }
    });
    const terminated = debug.onDidTerminateDebugSession(session => {
        sessions.delete(session.configuration.request);
    });
    debug.addBreakpoints([breakpoint]);
    try {
        assert(await debug.startDebugging(folder, {
            type: 'tanzanite', request: 'launch', name: 'Launch Host', runtime: 'rust',
            env: { TANZANITE_DASHBOARD: '0' }
        }));
        await waitFor(() => stopped, 'Host breakpoint');
        assert.equal(stopped.reason, 'breakpoint');
        const host = sessions.get('launch');
        await host.customRequest('continue', { threadId: stopped.threadId });
        await waitFor(registered, 'Host registration');
        const findWeb = async () => (await listTargets(folder.uri.fsPath)).find(target => target.name === 'web');
        const web = await waitFor(findWeb, 'web registration');
        assert(await debug.startDebugging(folder, {
            type: 'tanzanite', request: 'attach', name: 'Attach to web',
            resource: web.name, runId: web.runId
        }));
        await waitFor(() => attached, 'web attach');
        assert.equal(attached.success, true, attached.message);
        await debug.stopDebugging(sessions.get('attach'));
        await waitFor(() => !sessions.has('attach'), 'web detach');
        assert.equal((await findWeb()).pid, web.pid);
        await debug.stopDebugging(host);
        await waitFor(() => !sessions.has('launch'), 'Host shutdown');
        await waitFor(() => !registered(), 'Host unregistration');
        console.log('VS Code launched the Host, hit a breakpoint, attached to web and shut down cleanly.');
    } finally {
        for (const session of [...sessions.values()].reverse()) await debug.stopDebugging(session);
        debug.removeBreakpoints([breakpoint]);
        tracker.dispose();
        terminated.dispose();
    }
};

import type { DebugConfiguration } from 'vscode';
import type { Target } from './sessions';

export type DebugInfo =
    | { id: string; adapter: 'lldb' }
    | { id: string; adapter: 'node' | 'debugpy' | 'delve'; port: number };

export interface DebugTarget extends Target {
    debug: DebugInfo;
}

export const uuid = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i;

// Rebuild this object, never merging any extra server-supplied fields into
// launch configurations. Only local, language-appropriate listeners are valid.
export function debugInfo(target: Target, value?: DebugInfo): DebugInfo | undefined {
    if (value == null) return;
    if (target.kind === 'process' && typeof value.id === 'string' && uuid.test(value.id) &&
        /^[a-z0-9-]+$/.test(target.name)) {
        const { id, adapter } = value;
        if (adapter === 'lldb' && target.language === 'rust') return { id, adapter };
        if ((adapter === 'node' && target.language === 'javascript') ||
            (adapter === 'delve' && target.language === 'go') ||
            (adapter === 'debugpy' && target.language === 'python')) {
            const port = value.port;
            if (Number.isInteger(port) && port > 0 && port <= 65535) return { id, adapter, port };
        }
    }
    throw new Error('Invalid automatic debugger target from the Host.');
}

export function resourceConfig(target: DebugTarget, usePythonExtension: boolean): DebugConfiguration {
    const { name, pid, runId, debug } = target;
    const common = { name: `Tanzanite: ${name}`, request: 'attach', tanzaniteInstance: debug.id };
    switch (debug.adapter) {
        case 'lldb':
            return { ...common, type: 'tanzanite', resource: name, runId, expectedPid: pid };
        case 'delve':
            // Delve already owns the debuggee. The descriptor factory looks
            // up its local DAP socket by launch ID in the parent session.
            return { ...common, type: 'tanzanite', mode: 'remote' };
        case 'node':
            return { ...common, type: 'node', address: '127.0.0.1', port: debug.port,
                continueOnAttach: true, restart: false };
        case 'debugpy':
            return { ...common, type: usePythonExtension ? 'debugpy' : 'tanzanite',
                connect: { host: '127.0.0.1', port: debug.port }, justMyCode: true };
    }
}

// Target names and PIDs can be reused. One ID identifies a single launch of
// one replica. Detaching by hand must not cause a new attach on every poll.
export class Generations {
    private active = new Map<string, DebugTarget>();

    get(id: string) { return this.active.get(id); }

    update(targets: Target[]) {
        const next = new Map<string, DebugTarget>();
        const added: DebugTarget[] = [];
        for (const target of targets) {
            if (!target.debug) continue;
            const id = target.debug.id;
            if (next.has(id)) throw new Error('Duplicate debugger generation from the Host.');
            const item = { ...target, debug: target.debug };
            next.set(id, item);
            if (!this.active.has(id)) added.push(item);
        }
        const removed = Array.from(this.active.keys()).filter(id => !next.has(id));
        this.active = next;
        return { added, removed };
    }
}

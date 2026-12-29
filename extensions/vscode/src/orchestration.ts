// The root session owns the application. LLDB controls the Host in one
// child so a service can restart independently.
import { randomUUID } from 'node:crypto';
import * as fs from 'node:fs';
import * as path from 'node:path';
import * as vscode from 'vscode';
import type { DebugProtocol as DAP } from '@vscode/debugprotocol';
import { project } from './cargo';
import { Generations, resourceConfig, type DebugTarget } from './debug';
import { readTargets, sessions } from './sessions';

const python = () => vscode.extensions.getExtension('ms-python.debugpy');

export class ApplicationSession implements vscode.DebugAdapter {
    readonly runId = randomUUID();
    private readonly output = new vscode.EventEmitter<vscode.DebugProtocolMessage>();
    readonly onDidSendMessage = this.output.event;
    private readonly subscriptions: vscode.Disposable[] = [];
    private readonly controller = new AbortController();
    private readonly generations = new Generations();
    private readonly children = new Map<string, vscode.DebugSession>();
    private readonly starting = new Set<Thenable<boolean>>();
    private seq = 0;
    private started = false;
    private timer?: NodeJS.Timeout;
    private lastPollError?: string;
    private shutdown?: Promise<void>;

    constructor(
        private readonly parent: vscode.DebugSession,
        private readonly folder: vscode.WorkspaceFolder,
        private readonly unregister: () => void,
    ) {
        this.subscriptions.push(
            vscode.debug.onDidStartDebugSession(session => {
                if (session.parentSession?.id !== parent.id) return;
                const id = session.configuration.tanzaniteInstance;
                if (!id) return;
                if (this.controller.signal.aborted || (id !== 'host' && !this.generations.get(id))) {
                    void vscode.debug.stopDebugging(session);
                } else {
                    this.children.set(id, session);
                }
            }),
            vscode.debug.onDidTerminateDebugSession(session => {
                if (session.parentSession?.id !== parent.id) return;
                const id = session.configuration.tanzaniteInstance;
                if (this.children.get(id)?.id === session.id) this.children.delete(id);
                if (id === 'host') void this.stop();
            }),
        );
    }

    // VS Code speaks DAP directly to Delve and, without the Python extension,
    // debugpy. Only use the listener reported by this run.
    dapPort(id: string): number | undefined {
        const info = this.generations.get(id)?.debug;
        if (info?.adapter === 'debugpy' || info?.adapter === 'delve') return info.port;
    }

    private event(event: string, body?: object) {
        const message: DAP.Event = { seq: ++this.seq, type: 'event', event, body };
        this.output.fire(message);
    }

    handleMessage(message: vscode.DebugProtocolMessage) {
        if ((message as DAP.ProtocolMessage).type !== 'request') return;
        const { command, seq, arguments: args } = message as DAP.Request;
        const reply = (body?: object) => {
            const response: DAP.Response = { type: 'response', command, request_seq: seq,
                seq: ++this.seq, success: true, body };
            this.output.fire(response);
        };
        switch (command) {
            case 'initialize':
                reply({ supportsConfigurationDoneRequest: true, supportsTerminateRequest: true });
                break;
            case 'launch':
                reply();
                this.event('initialized');
                break;
            case 'configurationDone':
                reply();
                if (!this.started) {
                    this.started = true;
                    void this.launch().catch(error => {
                        if (!this.controller.signal.aborted) {
                            this.report(error.message);
                            void this.stop();
                        }
                    });
                }
                break;
            case 'setBreakpoints':
                reply({ breakpoints: (args?.breakpoints ?? []).map(() => ({ verified: false })) });
                break;
            case 'threads':
                reply({ threads: [] });
                break;
            case 'disconnect':
            case 'terminate':
                void this.stop().then(() => reply());
                break;
            default:
                reply();
        }
    }

    private report(message: string) {
        this.event('output', { category: 'stderr', output: message + '\n' });
        void vscode.window.showErrorMessage('Tanzanite: ' + message);
    }

    private async launch() {
        const { manifestPath, runtime, bin, lldbPath, dlvPath, stopOnEntry, args, env } = this.parent.configuration;
        const { workspace } = await project(this.folder.uri.fsPath, manifestPath, this.controller.signal);
        const vars = { ...env };
        if (dlvPath) vars.TANZANITE_DLV_PATH = dlvPath;
        const installed = python();
        if (installed && vars.TANZANITE_DEBUGPY_PATH === undefined && !process.env.TANZANITE_DEBUGPY_PATH) {
            const libs = path.join(installed.extensionPath, 'bundled', 'libs');
            if (fs.existsSync(path.join(libs, 'debugpy', '__init__.py'))) vars.TANZANITE_DEBUGPY_PATH = libs;
        }
        await this.startChild({
            name: 'Tanzanite: Host', type: 'tanzanite', request: 'launch', tanzaniteInstance: 'host',
            manifestPath, runtime, bin, lldbPath, stopOnEntry, args, env: vars
        });
        await this.poll(workspace);
    }

    private async startChild(config: vscode.DebugConfiguration) {
        if (this.controller.signal.aborted) return;
        const request = vscode.debug.startDebugging(this.folder, config, {
            parentSession: this.parent, suppressSaveBeforeStart: true, compact: true,
        });
        this.starting.add(request);
        try {
            if (!await request) throw new Error(`Could not start ${config.name}.`);
        } finally {
            this.starting.delete(request);
        }
    }

    private async attach(target: DebugTarget) {
        const config = resourceConfig(target, Boolean(python()));
        if (target.debug.adapter === 'lldb') {
            config.manifestPath = this.parent.configuration.manifestPath;
            config.lldbPath = this.parent.configuration.lldbPath;
        }
        try {
            await this.startChild(config);
        } catch (error) {
            if (!this.generations.get(target.debug.id) || this.controller.signal.aborted) return;
            this.report(`Unable to attach to ${target.name}. ${String(error)}`);
            // Go, Node and Python are waiting at startup. Don't leave an
            // application running indefinitely with its dependencies blocked.
            if (target.debug.adapter !== 'lldb') await this.stop();
        }
    }

    private async poll(workspace: string) {
        const { signal } = this.controller;
        if (signal.aborted) return;
        try {
            const session = sessions(workspace, this.runId)[0];
            if (!session) return; // The Host can pause before registering.
            const targets = await readTargets(session);
            if (signal.aborted) return;
            const { added, removed } = this.generations.update(targets);
            this.lastPollError = undefined;
            for (const id of removed) {
                const child = this.children.get(id);
                if (child) void vscode.debug.stopDebugging(child);
            }
            for (const target of added) void this.attach(target);
        } catch (error) {
            // A breakpoint in the Host temporarily pauses its control server.
            const message = String(error);
            if (!signal.aborted && (error as NodeJS.ErrnoException).code === undefined && message !== this.lastPollError) {
                this.lastPollError = message;
                this.event('output', { category: 'stderr', output: message + '\n' });
            }
        } finally {
            if (!signal.aborted) this.timer = setTimeout(() => void this.poll(workspace), 300);
        }
    }

    private stop() {
        this.shutdown ??= this.shutdownChildren();
        return this.shutdown;
    }

    private async shutdownChildren() {
        this.controller.abort();
        clearTimeout(this.timer);
        const host = this.children.get('host');
        this.children.delete('host');
        await Promise.allSettled(Array.from(this.children.values(), child => vscode.debug.stopDebugging(child)));
        if (host) await Promise.allSettled([vscode.debug.stopDebugging(host)]);
        this.event('terminated');
    }

    dispose() {
        // Keep listening for late starts until VS Code resolves all pending
        // requests so a stop during startup cannot orphan a child session.
        void this.stop().then(() => Promise.allSettled(this.starting)).finally(() => {
            this.unregister();
            for (const subscription of this.subscriptions) subscription.dispose();
            this.output.dispose();
        });
    }
}

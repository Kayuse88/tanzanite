import { spawn } from 'node:child_process';
import { once } from 'node:events';
import type { Writable } from 'node:stream';
import type { DebugProtocol as DAP } from '@vscode/debugprotocol';
import { launch, reserved, type Configuration } from './cargo';
import { uuid } from './debug';
import { control, listTargets, runtimeDir, selectTarget, sessions } from './sessions';

type Request = DAP.Request & { type: 'request' };
type Message = Request | (DAP.Response & { type: 'response' }) | (DAP.Event & { type: 'event' });

// Content-Length counts bytes. Backpressure on the output pauses this reader.
export async function* messages(stream: AsyncIterable<Buffer>): AsyncGenerator<Message> {
    let header: Buffer = Buffer.alloc(0);
    let body: Buffer | undefined;
    let offset = 0;
    for await (const chunk of stream) {
        let buffer = chunk;
        while (buffer.length) {
            if (!body) {
                if (header.length) buffer = Buffer.concat([header, buffer]);
                const end = buffer.indexOf('\r\n\r\n');
                if (end === -1 && buffer.length < 8192) {
                    header = buffer;
                    break;
                }
                const match = /^Content-Length:[ \t]*(\d+)$/im.exec(buffer.toString('ascii', 0, end));
                if (!match || end < 0 || end > 8192 || !Number(match[1]) || Number(match[1]) > 64 * 1024 * 1024) {
                    throw new Error('Invalid DAP frame');
                }
                body = Buffer.allocUnsafe(Number(match[1]));
                offset = 0;
                header = Buffer.alloc(0);
                buffer = buffer.subarray(end + 4);
            }
            const copied = buffer.copy(body, offset);
            offset += copied;
            buffer = buffer.subarray(copied);
            if (offset === body.length) {
                yield JSON.parse(body.toString('utf8'));
                body = undefined;
            }
        }
    }
    if (body || header.length) throw new Error('Truncated DAP frame');
}

async function send(stream: Writable, message: Message) {
    const body = JSON.stringify(message);
    const frame = 'Content-Length: ' + Buffer.byteLength(body) + '\r\n\r\n' + body;
    if (!stream.write(frame)) await once(stream, 'drain');
}

async function startLLDB() {
    const adapter = process.env.TANZANITE_LLDB_DAP;
    async function start(file: string, args: string[]) {
        const child = spawn(file, args, { stdio: ['pipe', 'pipe', 'inherit'] });
        await once(child, 'spawn');
        return child;
    }
    try {
        return await start(adapter || 'lldb-dap', []);
    } catch (error) {
        if (!adapter && process.platform === 'darwin' && error instanceof Error &&
            'code' in error && error.code === 'ENOENT') {
            return start('xcrun', ['lldb-dap']);
        }
        throw new Error('Cannot start lldb-dap. Install LLVM or set lldbPath. ' + String(error));
    }
}

async function prepare(root: string, request: Request, signal: AbortSignal) {
    const config: Configuration & Record<string, unknown> = request.arguments ?? {};
    if (['program', 'pid', 'processId', 'attachCommands', 'launchCommands'].some(k => config[k] != null)) {
        throw new Error('Choose the Host or set resource. Tanzanite resolves the executable and PID.');
    }
    if (request.command === 'launch') {
        const id = process.argv[3];
        return launch(root, config, runtimeDir(), signal, id && uuid.test(id) ? id : undefined);
    }
    const targets = await listTargets(root, config, signal);
    const target = selectTarget(targets, config.resource, config.tanzaniteInstance, config.expectedPid);
    // Let DCP stop a managed service without pausing it on the signal.
    const postRunCommands = config.tanzaniteInstance && process.platform !== 'win32'
        ? ['process handle -p true -s false -n false SIGTERM SIGINT'] : undefined;
    return { pid: target.pid, stopOnEntry: config.stopOnEntry, postRunCommands };
}

type LLDB = Awaited<ReturnType<typeof startLLDB>>;
type Target = Awaited<ReturnType<typeof prepare>>;

async function serve(root: string) {
    for (const key of [...reserved, 'ELECTRON_RUN_AS_NODE']) delete process.env[key];
    const controller = new AbortController();
    let backend: LLDB | undefined;
    let target: Target | undefined;
    let starting: Promise<void> | undefined;
    let shutdown: Promise<void> | undefined;
    let lastRequest = 0, lastResponse = 0;

    async function fail(request: Request, error: unknown) {
        if (controller.signal.aborted) return;
        const message = error instanceof Error ? error.message : String(error);
        await send(process.stdout, {
            type: 'response', seq: ++lastResponse, success: false, command: request.command,
            request_seq: request.seq, message,
            body: { error: { id: 1, format: message, showUser: true } },
        });
    }

    // Only a launch owns the Host. Once registered, resume it and ask it to
    // stop its resources normally. An attach always leaves the process alive.
    async function disconnect(request?: DAP.DisconnectRequest) {
        controller.abort();
        if (!backend) return;
        const detach = Boolean(target && 'pid' in target) || request?.arguments?.terminateDebuggee === false;
        const env = target && 'env' in target ? target.env : undefined;
        const owned = !detach && env && sessions(env.TANZANITE_WORKSPACE, env.TANZANITE_RUN_ID)[0];
        const timer = setTimeout(() => backend?.kill('SIGKILL'), 6000);
        timer.unref();
        if (backend.stdin.writable) {
            await send(backend.stdin, {
                type: 'request', command: 'disconnect', seq: request?.seq ?? lastRequest + 1,
                arguments: { terminateDebuggee: !(detach || owned), suspendDebuggee: false },
            });
            backend.stdin.end();
        }
        if (owned) await control(owned, 'POST', 'stop');
    }

    function finish(request?: DAP.DisconnectRequest) {
        shutdown ??= disconnect(request).catch(error => {
            console.error('Tanzanite debugger shutdown failed:', error.message);
            process.exitCode = 1;
        });
        return shutdown;
    }

    async function forward(backend: LLDB) {
        for await (const message of messages(backend.stdout)) {
            lastResponse = message.seq;
            if (message.type === 'response' && message.command === 'initialize' && message.body) {
                // A restart must rebuild the Host and obtain a fresh run ID.
                message.body.supportsRestartRequest = false;
                message.body.supportsTerminateRequest = false;
            }
            if (message.type === 'response' && message.command === 'disconnect') await shutdown;
            if (process.stdout.writable) await send(process.stdout, message);
        }
    }

    for (const signal of ['SIGTERM', 'SIGINT']) process.once(signal, () => finish());
    process.stdout.on('error', () => finish());
    try {
        for await (const request of messages(process.stdin)) {
            lastRequest = request.seq;
            if (!backend) {
                try {
                    backend = await startLLDB();
                } catch (error) {
                    if (request.type === 'request') await fail(request, error);
                    else throw error;
                    break;
                }
                backend.stdin.on('error', () => finish());
                forward(backend).catch(error => console.error(error.message)).finally(() => {
                    process.stdin.destroy();
                    finish();
                });
            }
            if (request.type === 'request') {
                if (request.command === 'disconnect') {
                    await finish(request);
                    break;
                }
                if (request.command === 'restart' || request.command === 'terminate') {
                    await fail(request, new Error('Disconnect the session before starting a new one.'));
                    continue;
                }
                if (request.command === 'launch' || request.command === 'attach') {
                    if (starting) {
                        await fail(request, new Error('Start a new debug session to change targets.'));
                        continue;
                    }
                    // Keep reading disconnect and EOF while Cargo is running.
                    const input = backend.stdin;
                    starting = prepare(root, request, controller.signal).then(async args => {
                        if (controller.signal.aborted) return;
                        target = args;
                        await send(input, { ...request, arguments: args });
                    }).catch(error => fail(request, error));
                    continue;
                }
            }
            if (starting) await starting;
            if (controller.signal.aborted) break;
            await send(backend.stdin, request);
        }
    } finally {
        await finish();
    }
}

if (require.main === module) {
    serve(process.argv[2] || process.cwd()).catch(error => {
        console.error(error.message);
        process.exitCode = 1;
    });
}

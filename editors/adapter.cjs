// VS Code imports listTargets. Both editors run this same file over stdio.
// Keep it self-contained so Zed can embed it when compiling the extension.
'use strict';

const { execFile, spawn } = require('node:child_process');
const { randomUUID } = require('node:crypto');
const { once } = require('node:events');
const fs = require('node:fs');
const http = require('node:http');
const os = require('node:os');
const path = require('node:path');
const { promisify } = require('node:util');

const exec = promisify(execFile);
const UUID = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i;
const reserved = ['TANZANITE_CLI_PARENT', 'TANZANITE_PUBLISH_DIR', 'TANZANITE_PUBLISH_MODE'];

async function cargo(root, args, signal) {
    const { stdout } = await exec(process.env.CARGO || 'cargo', args, {
        cwd: root, signal, maxBuffer: 64 * 1024 * 1024,
    });
    return stdout;
}

async function project(root, manifestPath, signal) {
    const [host, legacy, cargoFile] = ['host/Cargo.toml', 'apphost/Cargo.toml', 'Cargo.toml']
        .map(name => fs.existsSync(path.join(root, name)) ? name : undefined);
    const file = manifestPath || (host && legacy ? cargoFile : host || legacy || cargoFile);
    if (!file) throw new Error('Set manifestPath to the Host Cargo.toml in this workspace.');
    const manifest = fs.realpathSync(path.resolve(root, file));
    const metadata = await cargo(root, ['metadata', '--no-deps', '--format-version=1',
        '--manifest-path', manifest], signal);
    const { workspace_root, packages } = JSON.parse(metadata);
    return { workspace: fs.realpathSync(workspace_root), manifest, packages };
}

function selectHost({ manifest, packages }, bin) {
    const binary = target => target.kind.includes('bin');
    const direct = packages.find(pkg => fs.realpathSync(pkg.manifest_path) === manifest);
    const hosts = direct ? [direct] : packages.filter(pkg => pkg.targets.some(binary)
        && pkg.dependencies.some(dep => dep.name === 'tanzanite' && !dep.kind &&
            (dep.uses_default_features || dep.features.some(f => !['cargo', 'http'].includes(f)))));
    if (hosts.length !== 1) throw new Error('Set manifestPath to one Host package in this workspace.');
    const pkg = hosts[0];
    const bins = pkg.targets.filter(binary).map(target => target.name);
    const name = bin ?? pkg.default_run ?? (bins.length === 1 ? bins[0] : pkg.name);
    if (!bins.includes(name)) throw new Error('Set bin to a Host binary in ' + pkg.name + ' (' + bins.join(', ') + ').');
    return { pkg, name };
}

function runtimeDir() {
    const { TANZANITE_RUNTIME_DIR, LOCALAPPDATA, XDG_RUNTIME_DIR } = process.env;
    const dir = TANZANITE_RUNTIME_DIR ?? (process.platform === 'win32'
        ? path.join(LOCALAPPDATA, 'Tanzanite', 'run')
        : XDG_RUNTIME_DIR ? path.join(XDG_RUNTIME_DIR, 'tanzanite')
            : path.join(os.tmpdir(), 'tanzanite-' + process.getuid()));
    if (!path.isAbsolute(dir)) throw new Error('TANZANITE_RUNTIME_DIR must be absolute.');
    return dir;
}

function checkPrivate(file, directory) {
    const stat = fs.lstatSync(file);
    if (!(directory ? stat.isDirectory() : stat.isFile()) ||
        (process.getuid && (stat.uid !== process.getuid() || (stat.mode & 0o077)))) {
        throw new Error('Expected a private Tanzanite session path at ' + file);
    }
}

// Keep session tokens out of DAP packets, URLs, child arguments and Quick Pick items.
function sessions(workspace, runId) {
    const root = runtimeDir();
    const dir = path.join(root, 'sessions');
    if (!fs.existsSync(dir)) return [];
    checkPrivate(root, true);
    checkPrivate(dir, true);
    const result = [];
    for (const file of fs.readdirSync(dir)) {
        const id = path.basename(file, '.json');
        if (!file.endsWith('.json') || !UUID.test(id) || (runId && runId !== id)) continue;
        try {
            const descriptor = path.join(dir, file);
            checkPrivate(descriptor, false);
            const session = JSON.parse(fs.readFileSync(descriptor, 'utf8'));
            if (session.run_id === id && UUID.test(session.token) &&
                /^127\.0\.0\.1:\d{1,5}$/.test(session.address) &&
                fs.realpathSync(session.workspace) === workspace) result.push(session);
        } catch {
            // A session may disappear between enumeration and reading its file.
        }
    }
    return result;
}

function control(session, method, route) {
    return new Promise((resolve, reject) => {
        const request = http.request({
            hostname: '127.0.0.1', port: Number(session.address.split(':')[1]),
            method, path: '/v1/' + route, agent: false, signal: AbortSignal.timeout(4000),
            headers: { Authorization: 'Bearer ' + session.token },
        }, response => {
            let data = '';
            response.setEncoding('utf8');
            response.on('data', chunk => {
                data += chunk;
                if (data.length > 8 * 1024 * 1024) request.destroy(new Error('Host response too large'));
            });
            response.on('error', reject);
            response.on('end', () => {
                if (response.statusCode >= 200 && response.statusCode < 300) resolve(data);
                else reject(new Error(response.statusCode === 404
                    ? 'Rebuild the Host with a version of Tanzanite that supports /v1/debug/targets.'
                    : 'Host control request failed (HTTP ' + response.statusCode + ').'));
            });
        });
        request.on('error', reject);
        request.end();
    });
}

async function readTargets(session) {
    const data = JSON.parse(await control(session, 'GET', 'debug/targets'));
    if (data.version !== 1 || data.run_id !== session.run_id || !Array.isArray(data.targets) ||
        !data.targets.some(t => t.kind === 'host' && t.pid === session.pid)) {
        throw new Error('Unexpected debug target response from the Host.');
    }
    return data.targets.map(({ kind, name, language, pid, resource, program }) => {
        if (!['host', 'process'].includes(kind) || typeof name !== 'string' || !name ||
            typeof language !== 'string' || typeof program !== 'string' ||
            (kind === 'process' && typeof resource !== 'string') ||
            !Number.isInteger(pid) || pid < 1 || pid > 0xffffffff) {
            throw new Error('Invalid debug target from the Host.');
        }
        return { runId: session.run_id, kind, name, language, pid, resource, program };
    });
}

async function listTargets(root, { manifestPath, runId } = {}, signal) {
    if (runId != null && !UUID.test(runId)) throw new Error('Set runId to the UUID printed by the Host.');
    const { workspace } = await project(root, manifestPath, signal);
    const results = await Promise.allSettled(sessions(workspace, runId).map(readTargets));
    const targets = results.flatMap(result => result.status === 'fulfilled' ? result.value : []);
    if (!targets.length) {
        const error = results.find(result => result.reason?.code !== 'ECONNREFUSED');
        throw error?.reason ?? new Error('No active Tanzanite Host in this workspace. Start or resume the Host first.');
    }
    return targets;
}

function selectTarget(targets, resource) {
    const runs = [...new Set(targets.map(t => t.runId))];
    if (runs.length > 1) throw new Error('Multiple Hosts. Set runId to one of ' + runs.join(', '));
    const matches = targets.filter(t => resource === undefined
        ? t.kind === 'host' : t.kind === 'process' && t.name === resource);
    if (matches.length !== 1) {
        const replicas = targets.filter(t => t.resource === resource).map(t => t.name);
        throw new Error(replicas.length ? 'Choose an exact replica from ' + replicas.join(', ')
            : 'No running local process named ' + resource + ' in this Host.');
    }
    if (!['rust', 'native'].includes(matches[0].language)) {
        throw new Error('Use a ' + matches[0].language + ' debugger for ' + resource + '.');
    }
    return matches[0];
}

async function launch(root, config, signal) {
    if (config.resource !== undefined || config.runId !== undefined) {
        throw new Error('Use attach for a resource or an existing runId.');
    }
    const projectInfo = await project(root, config.manifestPath, signal);
    const { pkg, name } = selectHost(projectInfo, config.bin);
    const output = await cargo(root, ['build', '--bins', '--manifest-path', pkg.manifest_path,
        '--package', pkg.name, '--message-format=json-render-diagnostics'], signal);
    let program;
    for (const line of output.trim().split('\n')) {
        const msg = JSON.parse(line);
        if (msg.reason === 'compiler-artifact' && msg.package_id === pkg.id && msg.executable &&
            msg.target.name === name && msg.target.kind.includes('bin')) {
            program = msg.executable;
            break;
        }
    }
    if (!program) throw new Error('Cargo produced no executable for ' + name);
    const cwd = path.dirname(pkg.manifest_path);
    const env = {
        TANZANITE_DASHBOARD_OPEN: '0', ...config.env,
        TANZANITE_RUN_ID: randomUUID(), TANZANITE_RUNTIME_DIR: runtimeDir(),
        TANZANITE_WORKSPACE: projectInfo.workspace, TANZANITE_HOST_DIR: cwd, TANZANITE_APPHOST_DIR: cwd,
    };
    for (const key of reserved) delete env[key];
    if (config.runtime) env.TANZANITE_RUNTIME = config.runtime;
    return { program, cwd, env, args: config.args, stopOnEntry: config.stopOnEntry };
}

// Content-Length counts bytes. Backpressure on the output pauses this reader.
async function* messages(stream) {
    let header = Buffer.alloc(0), body, offset = 0;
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
                yield JSON.parse(body);
                body = undefined;
            }
        }
    }
    if (body || header.length) throw new Error('Truncated DAP frame');
}

async function send(stream, message) {
    const body = JSON.stringify(message);
    const frame = 'Content-Length: ' + Buffer.byteLength(body) + '\r\n\r\n' + body;
    if (!stream.write(frame)) await once(stream, 'drain');
}

async function startLLDB() {
    const adapter = process.env.TANZANITE_LLDB_DAP;
    async function start(file, args) {
        const child = spawn(file, args, { stdio: ['pipe', 'pipe', 'inherit'] });
        await once(child, 'spawn');
        return child;
    }
    try {
        return await start(adapter || 'lldb-dap', []);
    } catch (error) {
        if (!adapter && process.platform === 'darwin' && error.code === 'ENOENT') {
            return start('xcrun', ['lldb-dap']);
        }
        throw new Error('Cannot start lldb-dap. Install LLVM or set lldbPath. ' + error.message);
    }
}

async function prepare(root, request, signal) {
    const config = request.arguments || {};
    if (['program', 'pid', 'processId', 'attachCommands', 'launchCommands'].some(k => config[k] != null)) {
        throw new Error('Choose the Host or set resource. Tanzanite resolves the executable and PID.');
    }
    if (request.command === 'launch') return launch(root, config, signal);
    const targets = await listTargets(root, config, signal);
    return { pid: selectTarget(targets, config.resource).pid, stopOnEntry: config.stopOnEntry };
}

async function serve(root) {
    for (const key of [...reserved, 'ELECTRON_RUN_AS_NODE']) delete process.env[key];
    const controller = new AbortController();
    let backend, target, starting, shutdown;
    let lastRequest = 0, lastResponse = 0;

    async function fail(request, error) {
        if (controller.signal.aborted) return;
        await send(process.stdout, {
            type: 'response', seq: ++lastResponse, success: false, command: request.command,
            request_seq: request.seq, message: error.message,
            body: { error: { id: 1, format: error.message, showUser: true } },
        });
    }

    // Only a launch owns the Host. Once registered, resume it and ask it to
    // stop its resources normally. An attach always leaves the process alive.
    async function disconnect(request) {
        controller.abort();
        if (!backend) return;
        const detach = Boolean(target?.pid) || request?.arguments?.terminateDebuggee === false;
        const env = target?.env;
        const owned = !detach && env && sessions(env.TANZANITE_WORKSPACE, env.TANZANITE_RUN_ID)[0];
        const timer = setTimeout(() => backend.kill('SIGKILL'), 6000);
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

    function finish(request) {
        shutdown ??= disconnect(request).catch(error => {
            console.error('Tanzanite debugger shutdown failed:', error.message);
            process.exitCode = 1;
        });
        return shutdown;
    }

    async function forward() {
        for await (const message of messages(backend.stdout)) {
            lastResponse = message.seq;
            if (message.type === 'response' && message.command === 'initialize' && message.body) {
                // A restart must rebuild the Host and obtain a fresh run ID.
                message.body.supportsRestartRequest = false;
                message.body.supportsTerminateRequest = false;
            }
            if (message.command === 'disconnect') await shutdown;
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
                    await fail(request, error);
                    break;
                }
                backend.stdin.on('error', () => finish());
                forward().catch(error => console.error(error.message)).finally(() => {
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
                    starting = prepare(root, request, controller.signal).then(async args => {
                        if (controller.signal.aborted) return;
                        target = args;
                        await send(backend.stdin, { ...request, arguments: args });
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

module.exports = { listTargets, selectTarget, selectHost, messages };

if (require.main === module) {
    serve(process.argv[2] || process.cwd()).catch(error => {
        console.error(error.message);
        process.exitCode = 1;
    });
}

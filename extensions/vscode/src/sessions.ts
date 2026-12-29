import * as fs from 'node:fs';
import * as http from 'node:http';
import * as os from 'node:os';
import * as path from 'node:path';
import { project, type Configuration } from './cargo';
import { debugInfo, uuid, type DebugInfo } from './debug';

interface Session {
    run_id: string;
    pid: number;
    address: string;
    token: string;
    workspace: string;
}

export interface Target {
    runId: string;
    kind: 'host' | 'process';
    name: string;
    language: string;
    pid: number;
    resource?: string;
    program: string;
    debug?: DebugInfo;
}

export function runtimeDir(): string {
    const { TANZANITE_RUNTIME_DIR, LOCALAPPDATA, XDG_RUNTIME_DIR } = process.env;
    let dir = TANZANITE_RUNTIME_DIR;
    if (dir === undefined) {
        if (process.platform === 'win32') {
            if (!LOCALAPPDATA) throw new Error('LOCALAPPDATA is unavailable.');
            dir = path.join(LOCALAPPDATA, 'Tanzanite', 'run');
        } else {
            dir = XDG_RUNTIME_DIR ? path.join(XDG_RUNTIME_DIR, 'tanzanite')
                : path.join(os.tmpdir(), 'tanzanite-' + process.getuid!());
        }
    }
    if (!path.isAbsolute(dir)) throw new Error('TANZANITE_RUNTIME_DIR must be absolute.');
    return dir;
}

function checkPrivate(file: string, directory: boolean) {
    const stat = fs.lstatSync(file);
    if (!(directory ? stat.isDirectory() : stat.isFile()) ||
        (process.getuid && (stat.uid !== process.getuid() || (stat.mode & 0o077)))) {
        throw new Error('Expected a private Tanzanite session path at ' + file);
    }
}

// Keep session tokens out of DAP packets, URLs, child arguments and Quick Pick items.
export function sessions(workspace: string, runId?: string): Session[] {
    const root = runtimeDir();
    const dir = path.join(root, 'sessions');
    if (!fs.existsSync(dir)) return [];
    checkPrivate(root, true);
    checkPrivate(dir, true);
    const result: Session[] = [];
    for (const file of fs.readdirSync(dir)) {
        const id = path.basename(file, '.json');
        if (!file.endsWith('.json') || !uuid.test(id) || (runId && runId !== id)) continue;
        try {
            const descriptor = path.join(dir, file);
            checkPrivate(descriptor, false);
            const session: Session = JSON.parse(fs.readFileSync(descriptor, 'utf8'));
            if (session.run_id === id && typeof session.token === 'string' && uuid.test(session.token) &&
                typeof session.address === 'string' && /^127\.0\.0\.1:\d{1,5}$/.test(session.address) &&
                fs.realpathSync(session.workspace) === workspace) result.push(session);
        } catch {
            // A session may disappear between enumeration and reading its file.
        }
    }
    return result;
}

export function control(session: Session, method: 'GET' | 'POST',
    route: 'debug/targets' | 'stop' | `resources/${string}/restart`): Promise<string> {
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
                const status = response.statusCode;
                if (status && status >= 200 && status < 300) resolve(data);
                else reject(new Error(status === 404
                    ? 'Rebuild the Host with a version of Tanzanite that supports /v1/debug/targets.'
                    : 'Host control request failed (HTTP ' + status + ').'));
            });
        });
        request.on('error', reject);
        request.end();
    });
}

export async function readTargets(session: Session): Promise<Target[]> {
    const data = JSON.parse(await control(session, 'GET', 'debug/targets'));
    if (data?.version !== 1 || data.run_id !== session.run_id || !Array.isArray(data.targets) ||
        !data.targets.some((t: Partial<Target>) => t?.kind === 'host' && t.pid === session.pid)) {
        throw new Error('Unexpected debug target response from the Host.');
    }
    return data.targets.map(({ kind, name, language, pid, resource, program, debug }: Omit<Target, 'runId'>) => {
        if (!['host', 'process'].includes(kind) || typeof name !== 'string' || !name ||
            typeof language !== 'string' || typeof program !== 'string' ||
            (kind === 'process' && typeof resource !== 'string') ||
            !Number.isInteger(pid) || pid < 1 || pid > 0xffffffff) {
            throw new Error('Invalid debug target from the Host.');
        }
        const target = { runId: session.run_id, kind, name, language, pid, resource, program };
        return { ...target, debug: debugInfo(target, debug) };
    });
}

export async function listTargets(root: string, { manifestPath, runId }: Configuration = {}, signal?: AbortSignal) {
    if (runId != null && !uuid.test(runId)) throw new Error('Set runId to the UUID printed by the Host.');
    const { workspace } = await project(root, manifestPath, signal);
    const results = await Promise.allSettled(sessions(workspace, runId).map(readTargets));
    const targets = results.flatMap(result => result.status === 'fulfilled' ? result.value : []);
    if (!targets.length) {
        const error = results.find((r): r is PromiseRejectedResult =>
            r.status === 'rejected' && r.reason?.code !== 'ECONNREFUSED');
        throw error?.reason ?? new Error('No active Tanzanite Host in this workspace. Start or resume the Host first.');
    }
    return targets;
}

export function selectTarget(targets: Target[], resource?: string, instance?: string, expectedPid?: number): Target {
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
    if (instance !== undefined && (matches[0].debug?.id !== instance || matches[0].pid !== expectedPid)) {
        throw new Error('The resource restarted while the debugger was attaching.');
    }
    return matches[0];
}

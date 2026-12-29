import { execFile } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import * as fs from 'node:fs';
import * as path from 'node:path';
import { promisify } from 'node:util';

interface CargoTarget {
    name: string;
    kind: string[];
}

interface CargoPackage {
    name: string;
    id: string;
    manifest_path: string;
    default_run?: string | null;
    targets: CargoTarget[];
    dependencies: {
        name: string;
        kind?: string | null;
        uses_default_features?: boolean;
        features: string[];
    }[];
}

interface Project {
    manifest: string;
    workspace: string;
    packages: CargoPackage[];
}

export interface Configuration {
    manifestPath?: string;
    resource?: string;
    runId?: string;
    bin?: string;
    runtime?: 'rust' | 'microsoft';
    env?: Record<string, string>;
    args?: string[];
    stopOnEntry?: boolean;
    noDebug?: boolean;
    tanzaniteInstance?: string;
    expectedPid?: number;
}

export const reserved = ['TANZANITE_CLI_PARENT', 'TANZANITE_PUBLISH_DIR', 'TANZANITE_PUBLISH_MODE',
    'TANZANITE_DEBUG_SESSION', 'TANZANITE_DEBUG_LANGUAGES'];
const exec = promisify(execFile);

async function cargo(root: string, args: string[], signal?: AbortSignal): Promise<string> {
    const { stdout } = await exec(process.env.CARGO || 'cargo', args, {
        cwd: root, signal, maxBuffer: 64 * 1024 * 1024,
    });
    return stdout;
}

export async function project(root: string, manifestPath?: string, signal?: AbortSignal): Promise<Project> {
    const [host, legacy, cargoFile] = ['host/Cargo.toml', 'apphost/Cargo.toml', 'Cargo.toml']
        .map(name => fs.existsSync(path.join(root, name)) ? name : undefined);
    const file = manifestPath || (host && legacy ? cargoFile : host || legacy || cargoFile);
    if (!file) throw new Error('Set manifestPath to the Host Cargo.toml in this workspace.');
    const manifest = fs.realpathSync(path.resolve(root, file));
    const metadata = await cargo(root, ['metadata', '--no-deps', '--format-version=1',
        '--manifest-path', manifest], signal);
    const { workspace_root, packages }: { workspace_root: string; packages: CargoPackage[] } = JSON.parse(metadata);
    return { workspace: fs.realpathSync(workspace_root), manifest, packages };
}

export function selectHost({ manifest, packages }: Pick<Project, 'manifest' | 'packages'>, bin?: string) {
    const binary = (target: CargoTarget) => target.kind.includes('bin');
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

export async function launch(root: string, config: Configuration, runtimeDir: string, signal: AbortSignal, editorRun?: string) {
    if (config.resource !== undefined || config.runId !== undefined) {
        throw new Error('Use attach for a resource or an existing runId.');
    }
    const projectInfo = await project(root, config.manifestPath, signal);
    const { pkg, name } = selectHost(projectInfo, config.bin);
    const output = await cargo(root, ['build', '--bins', '--manifest-path', pkg.manifest_path,
        '--package', pkg.name, '--message-format=json-render-diagnostics'], signal);
    let program: string | undefined;
    for (const line of output.trim().split('\n')) {
        const msg = JSON.parse(line);
        if (msg.reason === 'compiler-artifact' && msg.package_id === pkg.id && typeof msg.executable === 'string' &&
            msg.target.name === name && msg.target.kind.includes('bin')) {
            program = msg.executable;
            break;
        }
    }
    if (!program) throw new Error('Cargo produced no executable for ' + name);
    const cwd = path.dirname(pkg.manifest_path);
    const env: Record<string, string> = {
        TANZANITE_DASHBOARD_OPEN: '0', ...config.env,
        TANZANITE_RUN_ID: randomUUID(), TANZANITE_RUNTIME_DIR: runtimeDir,
        TANZANITE_WORKSPACE: projectInfo.workspace, TANZANITE_HOST_DIR: cwd, TANZANITE_APPHOST_DIR: cwd,
    };
    for (const key of reserved) delete env[key];
    if (editorRun && !config.noDebug) {
        env.TANZANITE_RUN_ID = editorRun;
        env.TANZANITE_DEBUG_SESSION = editorRun;
        env.TANZANITE_DEBUG_LANGUAGES = 'rust,javascript,python,go';
    }
    if (config.runtime) env.TANZANITE_RUNTIME = config.runtime;
    return { program, cwd, env, args: config.args, stopOnEntry: config.stopOnEntry, noDebug: config.noDebug };
}

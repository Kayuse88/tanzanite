import * as vscode from 'vscode';
import { listTargets } from './sessions';
import { ApplicationSession } from './orchestration';

function singleFolder(): vscode.WorkspaceFolder | undefined {
    const folders = vscode.workspace.workspaceFolders;
    if (folders?.length === 1) return folders[0];
}

function settings(folder: vscode.WorkspaceFolder) {
    return vscode.workspace.getConfiguration('tanzanite', folder.uri);
}

async function attach() {
    if (!vscode.workspace.workspaceFolders?.length) {
        return vscode.window.showErrorMessage('Open a Tanzanite workspace before attaching.');
    }
    const folder = singleFolder() ?? await vscode.window.showWorkspaceFolderPick({
        placeHolder: 'Select the Tanzanite Host workspace'
    });
    if (!folder) return;

    const manifestPath = settings(folder).get<string>('manifestPath') || undefined;
    const targets = (await listTargets(folder.uri.fsPath, { manifestPath }))
        .filter(target => target.language === 'native' || target.language === 'rust');
    if (!targets.length) {
        return vscode.window.showInformationMessage('No running Tanzanite targets found in this workspace.');
    }
    const choice = await vscode.window.showQuickPick(targets.map(target => ({
        label: target.kind === 'host' ? 'Host' : target.name,
        description: [target.program, target.language, `PID ${target.pid}`].filter(Boolean).join(' · '),
        detail: `Run ${target.runId}`,
        target
    })), {
        placeHolder: 'Select a Tanzanite Host, service or replica',
        matchOnDescription: true,
        matchOnDetail: true
    });
    if (!choice) return;

    // Resolve the PID again inside the adapter in case the process restarted.
    const { target } = choice;
    return vscode.debug.startDebugging(folder, {
        type: 'tanzanite',
        request: 'attach',
        name: `Tanzanite: Attach to ${choice.label}`,
        runId: target.runId,
        ...(target.kind === 'process' && { resource: target.name })
    });
}

export function activate(context: vscode.ExtensionContext) {
    const applications = new Map<string, ApplicationSession>();
    context.subscriptions.push(
        vscode.commands.registerCommand('tanzanite.attach', () =>
            attach().catch(error => vscode.window.showErrorMessage(error.message))
        ),
        vscode.debug.registerDebugConfigurationProvider('tanzanite', {
            resolveDebugConfiguration(folder, config) {
                folder ??= singleFolder();
                if (!folder) {
                    vscode.window.showErrorMessage('Open a Tanzanite project and start debugging from its workspace folder.');
                    return;
                }
                // F5 with no launch.json supplies an empty configuration.
                if (!config.request && !config.name) {
                    config = { type: 'tanzanite', request: 'launch', name: 'Tanzanite: Launch Host' };
                }
                const defaults = settings(folder);
                for (const key of ['manifestPath', 'lldbPath']) {
                    const value = defaults.get<string>(key);
                    if (!config[key] && value) config[key] = value;
                }
                if (config.request === 'launch' && !config.dlvPath && !config.env?.TANZANITE_DLV_PATH) {
                    config.dlvPath = defaults.get<string>('dlvPath');
                }
                return config;
            }
        }),
        vscode.debug.registerDebugAdapterDescriptorFactory('tanzanite', {
            createDebugAdapterDescriptor(session) {
                const folder = session.workspaceFolder ?? singleFolder();
                if (!folder) throw new Error('Open the project workspace folder before debugging.');
                const config = session.configuration;
                const owner = session.parentSession && applications.get(session.parentSession.id);
                if (config.request === 'launch' && !config.noDebug && !owner) {
                    const application = new ApplicationSession(session, folder, () => applications.delete(session.id));
                    applications.set(session.id, application);
                    return new vscode.DebugAdapterInlineImplementation(application);
                }
                const port = config.request === 'attach' && owner?.dapPort(config.tanzaniteInstance);
                if (port) return new vscode.DebugAdapterServer(port, '127.0.0.1');
                const env: Record<string, string> = { ELECTRON_RUN_AS_NODE: '1' };
                if (session.configuration.lldbPath) env.TANZANITE_LLDB_DAP = session.configuration.lldbPath;
                const args = [context.asAbsolutePath('dist/adapter.js')];
                if (owner && config.request === 'launch') args.push(folder.uri.fsPath, owner.runId);
                return new vscode.DebugAdapterExecutable(process.execPath, args, {
                    cwd: folder.uri.fsPath,
                    env
                });
            }
        })
    );
}

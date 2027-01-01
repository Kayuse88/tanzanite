import type { ResourceAction, RunInfo, Session, Telemetry } from './types.ts';

// A dashboard token is scoped to one Host and this browser tab. Only the
// first visit includes it in the URL. A refresh can recover it from storage.
const storageKey = 'tanzanite.dashboard.token';
let token = '';

export function connect(fragmentToken: string | null) {
  token = fragmentToken ?? '';
  try {
    if (fragmentToken === null) token = sessionStorage.getItem(storageKey) || '';
    else sessionStorage.setItem(storageKey, token);
  } catch {
    // Storage may be disabled. The initial URL still works in memory.
  }
}

export async function api(path: `/api/${string}`, options: RequestInit = {}) {
  if (!token) throw new Error('Missing dashboard token');
  const headers = new Headers(options.headers);
  headers.set('x-tanzanite-token', token);
  if (options.method === 'POST') headers.set('x-tanzanite', 'dashboard');
  return fetch(path, {
    ...options,
    headers,
    mode: 'same-origin',
    referrerPolicy: 'origin',
    redirect: 'error',
    cache: 'no-store'
  });
}

export async function pastRuns(signal: AbortSignal): Promise<RunInfo[]> {
  const response = await api('/api/runs', { signal });
  if (!response.ok) throw new Error('Run history is unavailable.');
  return response.json();
}

export async function setRunPinned(id: string, pinned: boolean, signal: AbortSignal) {
  const response = await api(`/api/runs/${encodeURIComponent(id)}/pin`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ pinned }),
    signal
  });
  if (!response.ok) throw new Error('Could not update run retention.');
}

// Fetch the resource snapshot and telemetry as one view. Never fall back to
// the live Host if an older run disappears between listing and opening it.
export async function loadView(run: RunInfo | undefined, signal: AbortSignal) {
  const path = run && (`/api/runs/${encodeURIComponent(run.id)}` as const);
  const [details, records] = await Promise.all([
    api(path ?? '/api/sessions', { signal }),
    api(path ? `${path}/telemetry?since=0` : `/api/telemetry?since=${Date.now() - 3600000}`, { signal })
  ]);
  if (!details.ok || !records.ok) throw new Error('Snapshot unavailable.');
  const session: Session = run ? await details.json() : (await details.json())[0];
  if (!session || (run && session.id !== run.id)) throw new Error('Unexpected run.');
  const telemetry: Telemetry = await records.json();
  return { session, telemetry };
}

export function consolePath(
  id: string, name: string, source: string, archived: boolean, paused: boolean
): `/api/${string}` {
  const params = new URLSearchParams({ name, source });
  const key = encodeURIComponent(id);
  if (archived) return `/api/runs/${key}/logs?${params}`;
  params.set('follow', String(!paused));
  return `/api/sessions/${key}/logs?${params}`;
}

export async function controlResource(id: string, name: string, action: ResourceAction) {
  const path = typeof action === 'string' ? action : 'commands/' + encodeURIComponent(action.command);
  const response = await api(
    `/api/sessions/${encodeURIComponent(id)}/resources/${encodeURIComponent(name)}/${path}`,
    { method: 'POST' }
  );
  if (!response.ok) throw new Error((await response.text()).trim() || `Host returned HTTP ${response.status}.`);
}

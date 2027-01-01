import { strToU8, zipSync } from 'fflate';
import { workspace } from './model.ts';
import type { Session, Telemetry } from './types.ts';

export const signalNames = ['logs', 'spans', 'metrics'] as const;
export type Signal = typeof signalNames[number];
export const fileLimit = 32 * 1024 * 1024;

export interface Snapshot {
  session: Session;
  data: Telemetry;
  start: number;
  end: number;
}

export function exportArchive(view: Snapshot, signals: Signal[], service = '') {
  const { session, data, start, end } = view;
  const resources = session.resources
    .filter((r) => !service || r.name === service)
    .map(({ name, kind, state, lifetime, endpoints, endpoint_schemes, health, dependencies }) => ({
      name, kind, state, lifetime, endpoints, endpoint_schemes, health,
      dependencies: service ? [] : dependencies,
      actions: [], message: null, pid: null
    }));
  // Only include the visible topology. Keep machine paths, commands and
  // process details out of a file intended for sharing.
  const manifest = {
    format: 'tanzanite-telemetry', version: 1, start, end, signals,
    session: {
      id: session.id, workspace: workspace(session), startedAt: session.startedAt, pid: 0, resources
    }
  };
  const files: Record<string, Uint8Array> = { 'manifest.json': strToU8(JSON.stringify(manifest)) };
  for (const signal of signals) {
    const rows = service ? data[signal].filter((r) => r.service === service) : data[signal];
    files[signal + '.json'] = strToU8(JSON.stringify(rows));
  }
  const message = 'Archive exceeds 32 MiB. Select fewer signals, one service or a shorter time range.';
  if (Object.values(files).reduce((size, bytes) => size + bytes.length, 0) > fileLimit)
    throw new Error(message);
  const archive = zipSync(files, { level: 4 });
  if (archive.length > fileLimit) throw new Error(message);
  return archive;
}

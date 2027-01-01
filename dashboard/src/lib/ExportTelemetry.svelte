<script lang="ts">
  import { Download } from '@lucide/svelte';
  import Modal from './Modal.svelte';
  import { exportArchive, signalNames, type Snapshot, type Signal } from './archive';
  import { download } from './model';

  let { view, close }: { view: Snapshot; close: () => void } = $props();
  const labels = { logs: 'Structured logs', spans: 'Spans', metrics: 'Metrics' };
  let signals = $state<Signal[]>([...signalNames]);
  let service = $state('');
  let error = $state('');
  let services = $derived(
    [...new Set(signalNames.flatMap((name) => view.data[name].map((row) => row.service)))].sort()
  );

  function save() {
    try {
      const zip = exportArchive(view, signals, service);
      const date = new Date(view.end).toISOString().replace(/[:.]/g, '-');
      download(new Blob([zip], { type: 'application/zip' }), 'tanzanite-telemetry-' + date + '.zip');
      close();
    } catch (reason) {
      error = reason instanceof Error ? reason.message : 'Could not export telemetry.';
    }
  }
</script>

<Modal title="Export telemetry" {close}>
  <p>{new Date(view.start).toLocaleString()} – {new Date(view.end).toLocaleString()}</p>
  <label class="setting">Service
    <select bind:value={service}>
      <option value="">All services</option>
      {#each services as name}<option value={name}>{name}</option>{/each}
    </select>
  </label>
  {#each signalNames as signal}
    {@const count = view.data[signal].filter((row) => !service || row.service === service).length}
    <label class="setting">
      <span>{labels[signal]} · {count.toLocaleString()}</span>
      <input type="checkbox" value={signal} bind:group={signals} />
    </label>
  {/each}
  <p>
    The ZIP includes resource details and selected telemetry in this time range. Console output is excluded.
    Check for sensitive data before sharing.
  </p>
  {#if error}<div class="notice" role="alert">{error}</div>{/if}
  <div class="actions confirm">
    <button class="btn" onclick={close}>Cancel</button>
    <button class="btn" onclick={save} disabled={!signals.length}><Download size={15} />Download ZIP</button>
  </div>
</Modal>

<style>
  select {
    max-width: 70%;
  }
</style>

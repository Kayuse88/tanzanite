<script lang="ts">
  import { onDestroy } from 'svelte';
  import Modal from './Modal.svelte';
  import type { Snapshot } from './archive';
  import { importTelemetry } from './importTelemetry';

  let { review, close }: { review: (file: Snapshot) => void; close: () => void } = $props();
  let busy = $state(false);
  let error = $state('');
  let closed = false;
  onDestroy(() => { closed = true; });

  async function open(input: HTMLInputElement) {
    const file = input.files?.[0];
    if (!file || busy) return;
    busy = true;
    error = '';
    try {
      const snapshot = await importTelemetry(file);
      if (!closed) review(snapshot);
    } catch (reason) {
      error = reason instanceof Error ? reason.message : 'Unable to open telemetry.';
    } finally {
      input.value = '';
      busy = false;
    }
  }
</script>

<Modal title="Import telemetry" {close}>
  <p>
    Choose a Tanzanite ZIP, a JSON snapshot or CLI JSON for logs, spans or metrics.
    The limit is 32 MiB, including uncompressed data.
  </p>
  <p>
    The file opens read-only in this tab. It stays on this computer and leaves your Host
    and run history unchanged. Switch runs or reload to close it.
  </p>
  <input type="file" accept=".zip,.json" aria-label="Telemetry file" disabled={busy}
    onchange={(event) => open(event.currentTarget)} />
  {#if busy}<p role="status">Opening file…</p>{/if}
  {#if error}<p class="notice" role="alert">{error}</p>{/if}
</Modal>

<style>
  input {
    width: 100%;
    margin-block: 8px;
    color: var(--muted);
  }
  input::file-selector-button {
    cursor: pointer;
    padding: 8px 14px;
    border: 1px solid var(--line);
    background: var(--hover);
    color: var(--pale);
    border-radius: 7px;
    margin-right: 12px;
  }
</style>

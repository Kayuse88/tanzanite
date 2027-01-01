<script lang="ts">
  import { onMount } from 'svelte';
  import { Check, ChevronRight, Radio, History, Pin, RotateCw } from '@lucide/svelte';
  import Modal from './Modal.svelte';
  import type { RunInfo, Session } from './types';
  import { pastRuns, setRunPinned } from './api';

  let {
    live,
    selected,
    select,
    close
  }: {
    live: Session;
    selected?: RunInfo;
    select: (run?: RunInfo) => void;
    close: () => void;
  } = $props();

  let runs = $state.raw<RunInfo[]>();
  let failed = $state(false);
  let saving = $state(false);
  let pinFailed = $state(false);
  const controller = new AbortController();
  const dates = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'medium' });
  async function load() {
    failed = false;
    pinFailed = false;
    try {
      runs = await pastRuns(controller.signal);
    } catch {
      if (!controller.signal.aborted) failed = true;
    }
  }
  async function togglePin(run: RunInfo) {
    saving = true;
    pinFailed = false;
    const pinned = !run.pinned;
    try {
      await setRunPinned(run.id, pinned, controller.signal);
      runs = runs?.map((item) => item.id === run.id ? { ...item, pinned } : item);
    } catch {
      if (!controller.signal.aborted) pinFailed = true;
    } finally {
      saving = false;
    }
  }
  onMount(() => {
    load();
    return () => controller.abort();
  });
</script>

<Modal title="Run history" drawer {close}>
  <button class="run" aria-current={!selected} onclick={() => select()}>
    <Radio size={18} color="var(--green)" />
    <span class="info">
      <strong>Live session</strong>
      <span>{dates.format(live.startedAt)} · <code>{live.id.slice(0, 8)}</code></span>
    </span>
    {#if selected}<ChevronRight size={16} />{:else}<Check size={16} />{/if}
  </button>
  <h3>Previous runs</h3>
  <p>Open a read-only snapshot. Pin a run to keep it beyond the ten most recent unpinned runs.</p>
  {#if failed}
    <div class="notice" role="alert">
      Could not load previous runs.
      <button class="btn" onclick={load}><RotateCw size={14} />Retry</button>
    </div>
  {:else if runs}
    {#if pinFailed}
      <div class="notice" role="alert">
        Could not update the pin.
        <button class="btn" onclick={load}><RotateCw size={14} />Reload</button>
      </div>
    {/if}
    {#each runs as run (run.id)}
      <div class="row">
        <button class="run" aria-current={selected?.id === run.id} title={run.id} onclick={() => select(run)}>
          <History size={17} />
          <span class="info">
            <strong>{dates.format(run.startedAt)}</strong>
            <span><code>{run.id.slice(0, 8)}</code> · {run.runtime}</span>
          </span>
          <span class="result" class:danger={run.state === 'failed'} class:interrupted={run.state === 'interrupted'}>
            {run.state}
          </span>
          {#if selected?.id === run.id}<Check size={16} />{:else}<ChevronRight size={16} />{/if}
        </button>
        <button
          class="icon"
          aria-label={`Pin run ${run.id.slice(0, 8)}`}
          aria-pressed={!!run.pinned}
          title={run.pinned ? 'Unpin run' : 'Pin run'}
          disabled={saving}
          onclick={() => togglePin(run)}
        >
          <Pin size={16} fill={run.pinned ? 'currentColor' : 'none'} />
        </button>
      </div>
    {:else}
      <div class="empty"><History size={22} />No previous runs for this Host.</div>
    {/each}
  {:else}
    <div class="empty" role="status">Loading history…</div>
  {/if}
</Modal>

<style>
  .row {
    display: flex;
    gap: 6px;
    align-items: center;
  }
  .icon[aria-pressed='true'] {
    color: var(--accent);
    background: #7564ea1a;
  }
  .run {
    display: flex;
    width: 100%;
    min-width: 0;
    align-items: center;
    gap: 12px;
    padding: 11px 12px;
    color: var(--muted);
    text-align: left;
    border: 1px solid transparent;
    border-radius: 8px;
  }
  .run:hover {
    background: var(--hover);
  }
  .run[aria-current='true'] {
    color: var(--accent);
    border-color: #8073e543;
    background: #7564ea1a;
  }
  .info {
    display: grid;
    gap: 3px;
    margin-right: auto;
  }
  .info strong {
    font-weight: 500;
    color: var(--pale);
  }
  .info span, .result {
    font-size: 12px;
    text-transform: capitalize;
  }
  .info code {
    text-transform: none;
    font-size: 11px;
  }
  .interrupted {
    color: var(--amber);
  }
  @media (max-width: 430px) {
    .run {
      gap: 7px;
      padding-inline: 7px;
    }
    .run :global(svg:first-child) {
      display: none;
    }
  }
</style>

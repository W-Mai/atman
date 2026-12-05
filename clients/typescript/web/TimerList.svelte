<script lang="ts">
  import { onMount } from "svelte";
  import type { Dtos, FlowClient } from "../src/index.ts";
  import { cancelNotice, counting, timerRows } from "./timer-rows.ts";

  let { flow, current, cancelSupported }: { flow: FlowClient; current: () => boolean; cancelSupported: boolean } = $props();
  let page = $state.raw<Dtos["FlowTimersPage"]>();
  let busy = $state(false);
  let problem = $state("");
  let notice = $state("");
  let confirm = $state<string>();
  let cancelling = $state<string>();
  let now = $state(Date.now());
  let disposed = false;
  let active: AbortController | undefined;
  const rows = $derived(timerRows(page?.timers ?? [], now));

  async function read() {
    if (!current() || disposed) return;
    active?.abort();
    const request = active = new AbortController();
    busy = true; problem = "";
    try {
      const result = await flow.timers({ signal: request.signal });
      if (request === active && current()) page = result;
    } catch (error) {
      if (request === active && current()) problem = error instanceof Error ? error.message : "Could not read timers.";
    } finally {
      if (request === active) { active = undefined; busy = false; }
    }
  }

  /** Cancelling needs a second press, like cancelling a watcher: a fired message cannot be recalled. */
  async function cancel(id: string) {
    if (confirm !== id || cancelling || !current()) return;
    cancelling = id; notice = problem = "";
    try {
      await flow.cancelTimer(id);
      if (!current() || disposed) return;
      confirm = undefined;
      notice = "Cancellation acknowledged.";
      await read();
      if (current() && !disposed) notice = cancelNotice(page?.timers ?? [], id);
    } catch (error) {
      if (!disposed && current()) problem = error instanceof Error ? error.message : "Could not cancel the timer.";
    } finally { cancelling = undefined; }
  }

  onMount(() => {
    void read();
    // The countdown needs a tick only while a timer is scheduled.
    const clock = setInterval(() => { if (counting(page?.timers ?? [])) now = Date.now(); }, 1000);
    return () => { disposed = true; clearInterval(clock); active?.abort(); active = undefined; };
  });
</script>

<section class="timers" aria-label="Timers" aria-busy={busy}>
  <header>
    <strong>◇ Timers</strong>
    {#if page}<span class="muted">{page.total}{page.total > page.timers.length ? ` · showing ${page.timers.length}` : ""}</span>{/if}
    <button type="button" disabled={busy || !!cancelling} onclick={() => void read()}>Refresh</button>
  </header>
  {#each rows as row (row.id)}
    <div class="timer" data-status={row.status}>
      <span class="glyph" aria-hidden="true">{row.glyph}</span>
      <span class="state">{row.word}</span>
      <span class="when">{row.when}</span>
      <code class="label">{row.label}</code>
      {#if row.cancellable && cancelSupported}
        {#if confirm === row.id}
          <button type="button" disabled={!!cancelling} onclick={() => void cancel(row.id)}>{cancelling === row.id ? "Cancelling…" : "Confirm cancellation"}</button>
          <button type="button" disabled={!!cancelling} onclick={() => confirm = undefined}>Keep timer</button>
        {:else}
          <button type="button" disabled={!!cancelling} onclick={() => confirm = row.id}>Cancel timer</button>
        {/if}
      {/if}
    </div>
  {:else}
    {#if page}<p class="muted">This Flow has no recorded timers.</p>{/if}
  {/each}
  {#if notice}<p role="status">{notice}</p>{/if}
  {#if problem}<p role="alert">{problem}</p>{/if}
</section>

<style>
  .timers { margin-block-end: .8lh; }
  header { display: flex; align-items: baseline; gap: 1ch; margin-block-end: .3lh; }
  header button { margin-inline-start: auto; }
  .timer { display: flex; flex-wrap: wrap; align-items: baseline; gap: 0 1ch; min-block-size: var(--row-h); padding: .3lh 0; border-block-start: 1px solid var(--line); }
  .glyph { color: var(--accent); }
  .timer[data-status="fired"] .glyph { color: var(--success); }
  .timer[data-status="cancelled"] .glyph, .muted, .when { color: var(--muted); }
  .when { font-variant-numeric: tabular-nums; min-inline-size: 8ch; }
  .label { flex: 1 1 20ch; min-width: 0; font: inherit; overflow-wrap: anywhere; white-space: pre-wrap; }
  p { margin: 0; overflow-wrap: anywhere; }
</style>

<script lang="ts">
  import { onMount, tick, untrack } from "svelte";
  import type { AtmanClient, Dtos } from "../src/index.ts";
  import ControlBatch, { controlLabels } from "./ControlBatch.svelte";
  import type { FlowMapView } from "./flow-map.ts";
  import { Names } from "./names.ts";

  let { source, signal, map, compose }: { source: AtmanClient; signal: AbortSignal;
    map: FlowMapView | undefined; compose: boolean } = $props();
  const names = new Names(untrack(() => source));
  let batches = $state.raw<Dtos["FlowControlHistoryPage"]["batches"]>([]);
  let next = $state<string>();
  let id = $state<string>();
  let detail = $state.raw<Dtos["FlowControlBatchRecord"]>();
  let failure = $state<string>();
  let pending = $state(false);
  let detailHeading: HTMLHeadingElement | undefined = $state();
  let read: AbortController | undefined;
  let editing = $state(false);
  let beginButton: HTMLButtonElement | undefined = $state();

  async function accepted(batch: Dtos["FlowControlBatchRecord"]) {
    editing = false;
    id = batch.id;
    detail = batch;
    await tick();
    detailHeading?.focus();
  }

  async function cancel() {
    editing = false;
    await tick();
    beginButton?.focus();
    void load();
  }

  function begin() {
    read?.abort();
    read = new AbortController();
    failure = undefined;
    pending = true;
    return AbortSignal.any([signal, read.signal]);
  }

  async function load(before?: string) {
    const active = begin();
    try {
      const page = await source.controlHistory({ before: before ?? null, limit: 30 }, { signal: active });
      if (active.aborted) return;
      const last = before ? batches.at(-1) : undefined;
      if (last && page.batches.some(batch => batch.submitted.journal_id !== last.submitted.journal_id ||
          batch.submitted.sequence >= last.submitted.sequence)) throw new Error("Control history changed. Refresh to start from the latest batch.");
      batches = before ? [...batches, ...page.batches] : page.batches;
      next = page.next ?? undefined;
    } catch (error) {
      if (!active.aborted) failure = error instanceof Error ? error.message : String(error);
    } finally { if (!active.aborted) pending = false; }
  }

  async function open(batch: string) {
    const active = begin();
    id = batch;
    detail = undefined;
    await tick();
    if (active.aborted) return;
    detailHeading?.focus();
    try {
      const reply = await source.controlBatch(batch, { signal: active });
      if (active.aborted) return;
      const summary = batches.find(row => row.id === batch);
      if (summary && (reply.submitted.journal_id !== summary.submitted.journal_id ||
          reply.submitted.sequence !== summary.submitted.sequence || reply.submitted.digest !== summary.submitted.digest)) {
        throw new Error("The batch receipt differs from the one displayed in history.");
      }
      detail = reply;
    } catch (error) {
      if (!active.aborted) failure = error instanceof Error ? error.message : String(error);
    } finally { if (!active.aborted) pending = false; }
  }

  let list: HTMLElement | undefined = $state();
  async function back() {
    const previous = id;
    read?.abort();
    id = detail = failure = undefined;
    pending = false;
    const known = batches.some(batch => batch.id === previous);
    if (!known) await load();
    await tick();
    [...(list?.querySelectorAll<HTMLButtonElement>("[data-batch]") ?? [])]
      .find(row => row.dataset.batch === previous)?.focus();
  }

  onMount(() => { void load(); return () => read?.abort(); });
</script>

<section class="control-history" aria-label="Control History" aria-busy={pending || undefined}>
  {#if editing}
    <ControlBatch {source} {signal} {map} onAccepted={accepted} onCancel={cancel} />
  {:else}
  <header>
    {#if id}<button type="button" onclick={back}>Back</button>{/if}
    {#if id}<h2 tabindex="-1" bind:this={detailHeading}>{id}</h2>{/if}
    {#if !id && compose}<button type="button" bind:this={beginButton} onclick={() => { editing = true; }}>New batch</button>{/if}
    <button type="button" disabled={pending} onclick={() => id ? open(id) : load()}>Refresh</button>
  </header>
  {#if failure}<p role="alert">{failure}</p>{/if}
  {#if id}
    {#if detail}
      <ul>
        {#each detail.items as item (item.request.id)}
          {@const state = item.history.at(-1)?.progress}
          <li class="target">
            <strong>{controlLabels[item.request.action]}</strong>
            <span data-state={state?.state}>{state?.state ?? "pending"}</span>
            <span title={item.request.target.session_id + " / " + item.request.target.instance_id}>{names.flowLabel(item.request.target)}</span>
            {#if state?.state === "failed"}<p>{state.reason}</p>{/if}
          </li>
        {/each}
      </ul>
    {:else if pending}<p role="status">Loading control details…</p>{/if}
  {:else}
    <section bind:this={list} aria-label="Control batches">
      {#if batches.length}
        <ul>
          {#each batches as batch (batch.id)}
            <li>
              <button type="button" class="batch" data-batch={batch.id} onclick={() => open(batch.id)}>
                <span>{batch.pending} pending · {batch.accepted} accepted · {batch.applied} applied · {batch.failed} failed</span>
                <code>{batch.id}</code>
              </button>
            </li>
          {/each}
        </ul>
        {#if next}<button type="button" disabled={pending} onclick={() => load(next)}>Load more</button>{/if}
      {:else if !failure}<p role="status">{pending ? "Loading control history…" : "No control batches"}</p>{/if}
    </section>
  {/if}
  {/if}
</section>

<style>
  .control-history { overflow: auto; min-block-size: 0; padding: .6rem 1rem 1rem; }
  header { display: flex; gap: .6rem; align-items: center; }
  header button:last-child { margin-inline-start: auto; }
  h2, p, code { overflow-wrap: anywhere; }
  h2 { margin: 0; font-size: var(--fs-xs); }
  ul { list-style: none; padding: 0; margin: .5rem 0; }
  .batch, .target { display: grid; gap: .25rem .75rem; padding: .45rem .6rem; border: 0; border-block-end: 1px solid var(--line); border-radius: 0; }
  .batch { inline-size: 100%; text-align: start; }
  .target { grid-template-columns: minmax(0, 1fr) auto; }
  .target > span:last-of-type, .target p { grid-column: 1 / -1; }
  .target p { margin: 0; }
  .target [data-state] { text-transform: capitalize; }
  code { color: var(--muted); }
  [data-state="failed"], [role="alert"] { color: var(--danger); }
</style>

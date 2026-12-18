<script lang="ts">
  import { onMount } from "svelte";
  import type { Dtos, FlowClient } from "../src/index.ts";
  import WatcherEditor from "./WatcherEditor.svelte";
  import TimerList from "./TimerList.svelte";
  import WorkMark from "./WorkMark.svelte";
  import { useNames } from "./names.ts";
  import {
    canCancelWatcher,
    canEditWatcher,
    formatCooldownMs,
    formatFires,
    watcherKindBadge,
    watcherPattern,
    watcherSummaryTitle,
  } from "./watcher-rows.ts";
  const names = useNames();

  let { flow, current, flowAt, cancelSupported, saveSupported, timersSupported, cancelTimerSupported, navigateTo }: {
    flow: FlowClient;
    current: () => boolean;
    flowAt: (address: Dtos["FlowAddress"]) => FlowClient;
    cancelSupported: boolean;
    saveSupported: boolean;
    timersSupported: boolean;
    cancelTimerSupported: boolean;
    navigateTo: (session: string, flow?: Dtos["FlowAddress"]) => void;
  } = $props();

  let owner = $state.raw<FlowClient>();
  let global = $state(false);
  let activeOnly = $state(false);
  let directory = $state.raw<Dtos["WatchDirectoryPage"]>();
  let detail = $state.raw<Dtos["FlowWatchersPage"]>();
  let busy = $state(false);
  let problem = $state("");
  let notice = $state("");
  let confirm = $state<string>();
  let cancelling = $state<string>();
  let editor = $state.raw<{ expected?: Dtos["WatcherDefinition"] }>();
  let editorPage = $state<WatcherEditor>();
  /** Closing the window while the watcher form has unsaved edits asks first. */
  export function leave(then: () => void) {
    if (editor && editorPage) editorPage.leave(then); else then();
  }
  const filterLabel = (filter: Dtos["WatchEventRule"]) => {
    switch (filter.kind) {
      case "final_answers": return "Final answers";
      case "answer_contains": return "Answer contains " + filter.text;
      case "answers_except_turn": return "Answers except turn " + filter.turn;
      case "turn_completed": return filter.turn == null ? "Turn completed" : "Turn completed " + filter.turn;
      case "instance_closed": return "Flow closed";
    }
  };
  let disposed = false;
  let active: AbortController | undefined;
  const visible = $derived(detail?.records.filter(row => !activeOnly || row.status === "active") ?? []);

  async function read(before?: string, after?: Dtos["WatchDirectoryPosition"]) {
    if (!current() || disposed) return;
    active?.abort();
    const request = active = new AbortController();
    const target = owner ?? flow;
    busy = true;
    problem = "";
    try {
      if (global && owner === undefined) {
        const result = await flow.watchDirectory(after, { signal: request.signal });
        if (request !== active || !current()) return;
        directory = after && directory ? {
          ...result, inspected: directory.inspected + result.inspected,
          owners: [...directory.owners, ...result.owners],
          failures: [...directory.failures, ...result.failures],
        } : result;
      } else {
        const result = await target.watchers(before, { signal: request.signal });
        if (request !== active || !current()) return;
        detail = before && detail ? { ...result, records: [...detail.records, ...result.records] } : result;
      }
    } catch (error) {
      if (request === active && current()) problem = error instanceof Error ? error.message : "Could not read Watchers.";
    } finally {
      if (request === active) { active = undefined; busy = false; }
    }
  }

  function select(showGlobal: boolean, chosen?: Dtos["FlowAddress"]) {
    global = showGlobal;
    owner = chosen ? flowAt(chosen) : undefined;
    detail = undefined; confirm = undefined; editor = undefined; notice = "";
    void read();
  }

  async function cancel(row: Dtos["WatcherRow"]) {
    const { id } = row.definition;
    if (row.status !== "active" || confirm !== id || cancelling || !current()) return;
    const target = owner ?? flow;
    cancelling = id;
    notice = problem = "";
    try {
      await target.cancelWatcher(id);
      if (!current() || disposed) return;
      confirm = undefined;
      notice = "Cancellation acknowledged.";
      await read();
    } catch (error) {
      if (!disposed && current()) problem = error instanceof Error ? error.message : "Could not cancel watcher.";
    } finally {
      cancelling = undefined;
    }
  }

  onMount(() => {
    void read();
    return () => { disposed = true; active?.abort(); active = undefined; };
  });
</script>

{#if editor && detail}
  {#key editor}
    <WatcherEditor bind:this={editorPage} flow={owner ?? flow} expected={editor.expected} processes={detail.processes} current={() => !disposed && current()}
      dismiss={() => editor = undefined} saved={() => { editor = undefined; confirm = undefined; notice = "Watcher saved."; void read(); }} />
  {/key}
{:else}
<div class="toolbar" aria-label="Watchers scope">
  <button type="button" aria-pressed={!global} disabled={!!cancelling} onclick={() => select(false)}>This Flow</button>
  <button type="button" aria-pressed={global} disabled={!!cancelling} onclick={() => select(true)}>All Flows</button>
  {#if !global || owner}
    <button type="button" aria-pressed={activeOnly} onclick={() => activeOnly = !activeOnly}>Active only</button>
  {/if}
  <button type="button" disabled={busy || !!cancelling} onclick={() => read()}>Refresh</button>
</div>

{#if timersSupported && (!global || owner)}
  {#key owner ?? flow}<TimerList flow={owner ?? flow} {current} cancelSupported={cancelTimerSupported} />{/key}
{/if}
{#if global && !owner}
  {#if directory}
    <ul aria-label="Watcher owners">
      {#each directory.owners as entry}
        <li>
          <button type="button" onclick={() => select(true, entry.owner)}>
            {entry.title} <span>{entry.owner.instance_id.slice(-8)} · {entry.active} active / {entry.total}</span>
          </button>
        </li>
      {:else}
        <li>{directory.next ? "No watchers found in this part of the directory." : "No watchers found."}</li>
      {/each}
    </ul>
    {#if directory.next}<button type="button" disabled={busy} onclick={() => read(undefined, directory?.next ?? undefined)}>Scan more Flows</button>{/if}
    {#each directory.failures as failure}<p class="muted">{failure}</p>{/each}
  {/if}
{:else if detail}
  {#if owner}
    {@const address = owner.address}
    <div class="toolbar">
      <button type="button" disabled={!!cancelling} onclick={() => select(true)}>← All watcher owners</button>
      <button type="button" disabled={!!cancelling} onclick={() => navigateTo(address.session_id, address)}>Open {detail.title}</button>
    </div>
  {/if}
  {#if saveSupported}<button type="button" disabled={!!cancelling} onclick={() => editor = {}}>New watcher</button>{/if}
  {#each visible as row (row.definition.id)}
    {@const watch = row.definition}
    {@const mesh = row.remote_mesh ?? undefined}
    <details>
      <summary>
        {#if mesh}
          <span class="kind-badge">{watcherKindBadge(row)}</span>
          <span>{watcherSummaryTitle(row, filterLabel)}</span>
        {:else}
          <span>{watcherSummaryTitle(row, filterLabel)}</span>
        {/if}
        <span class="muted">{row.status.replaceAll("_", " ")} · {watch.once ? "Once" : "Continuous"}</span>
      </summary>
      {#if mesh}
        {@const pattern = watcherPattern(row)}
        <p>Host <code>@{mesh.host}</code> · {watcherKindBadge(row)}{#if mesh.event} · Event <code>{mesh.event}</code>{/if}</p>
        {#if pattern}<p>Pattern <code>{pattern}</code></p>{/if}
        <p>Cooldown {formatCooldownMs(mesh.cooldown_ms)} · Fires {formatFires(mesh)} · {row.pending} pending</p>
        {#if mesh.last_matched_at}<p>Last match <time datetime={mesh.last_matched_at}>{mesh.last_matched_at}</time></p>{/if}
        {#if mesh.last_error}<p class="error-note">Last error: {mesh.last_error}</p>{/if}
      {:else if watch.source.kind === "flow"}
        {@const address = watch.source.source}
        <p><button type="button" disabled={!!cancelling} onclick={() => navigateTo(address.session_id, address)}>Open source: {names.flowLabel(address)}</button></p>
      {:else}
        <p>Pattern <code>{watch.source.pattern}</code></p>
      {/if}
      <p>Registered <time datetime={row.registered_at}>{row.registered_at}</time>{#if watch.expires_at} · Expires <time datetime={watch.expires_at}>{watch.expires_at}</time>{/if}</p>
      <p>{row.matched} matched · {row.pending} pending · {row.input_committed} committed inputs · {row.cancelled} cancelled inputs</p>
      {#if row.last_event}<p>Last event {row.last_event}</p>{/if}
      {#if canEditWatcher(row, saveSupported) && !row.remote_mesh}
        <button type="button" disabled={!!cancelling} onclick={() => editor = { expected: watch }}>Edit watcher</button>
      {/if}
      {#if canCancelWatcher(row, cancelSupported)}
        {#if confirm === watch.id}
          <p>Cancel this watcher? Accepted deliveries will remain in the Inbox.</p>
          <button type="button" disabled={!!cancelling} onclick={() => cancel(row)}>{cancelling === watch.id ? "Cancelling…" : "Confirm cancellation"}</button>
          <button type="button" disabled={!!cancelling} onclick={() => confirm = undefined}>Keep watcher</button>
        {:else}
          <button type="button" disabled={!!cancelling} onclick={() => confirm = watch.id}>Cancel watcher</button>
        {/if}
      {/if}
    </details>
  {:else}
    <p>{activeOnly ? "No active watchers on this page." : "This Flow has no recorded watchers."}</p>
  {/each}
  {#if detail.next}<button type="button" disabled={busy || !!cancelling} onclick={() => read(detail?.next ?? undefined)}>Load older</button>{/if}
{/if}
{#if busy}<p role="status"><WorkMark running /> Reading Watchers…</p>{/if}
{#if notice}<p role="status">{notice}</p>{/if}
{#if problem}<p role="alert">{problem}</p>{/if}

{/if}

<style>
  .toolbar { display: flex; flex-wrap: wrap; gap: 1ch; margin-bottom: .8lh; }
  button[aria-pressed="true"] { color: var(--accent); background: var(--tab-on); }
  ul { margin: 0; padding: 0; list-style: none; }
  li, details { border-block-start: 1px solid var(--line); padding: .4lh 0; }
  li span, .muted { color: var(--muted); }
  .kind-badge { color: var(--accent); font-size: var(--fs-xs); padding: 0 .5ch; border: 1px solid var(--line); }
  .error-note { color: var(--danger); }
  summary { cursor: pointer; }
  summary span + span { margin-inline-start: 1ch; }
  p, summary, li { overflow-wrap: anywhere; }
</style>

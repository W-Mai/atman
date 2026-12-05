<script lang="ts" module>
  import type { Dtos } from "../src/index.ts";

  type Action = Dtos["FlowControl"];
  export const controlLabels: Record<Action, string> = {
    pause: "Pause", resume: "Resume", cancel_turn: "Stop turn", recover: "Recover",
    close: "Close", release_pause: "Release pause",
  };
  const consequences: Record<Action, string> = {
    pause: "Pause execution at a suspension boundary. Keep the active turn and queued messages.",
    resume: "Release the operator pause. Keep pauses from other controllers.",
    cancel_turn: "Stop the active turn. Keep the Flow, history and queued messages.",
    recover: "Recover interrupted execution from recorded state. Keep existing pauses.",
    close: "Permanently close the selected Flows and release their execution resources. Keep history readable.",
    release_pause: "Release the selected pause. Keep the active turn and other pauses.",
  };
</script>

<script lang="ts">
  import { onDestroy, onMount, tick } from "svelte";
  import type { AtmanClient } from "../src/index.ts";
  import { executionPhase, mapKey, type FlowMapEntry, type FlowMapView } from "./flow-map.ts";

  type Target = { entry: FlowMapEntry; observed: Dtos["FlowExecutionResponse"]; request_id: string };
  type Review = { action: Action; id: string; targets: readonly Target[] };
  let { source, signal, map, onAccepted, onCancel }:
    { source: AtmanClient; signal: AbortSignal; map: FlowMapView | undefined;
      onAccepted: (batch: Dtos["FlowControlBatchRecord"]) => void; onCancel: () => void } = $props();

  const lifetime = new AbortController();
  onDestroy(() => lifetime.abort());
  const active = $derived(AbortSignal.any([signal, lifetime.signal]));
  const entries = $derived(map?.entries.filter(entry =>
    entry.address.session_id === map?.session && !entry.unavailable) ?? []);
  let selected = $state.raw<readonly FlowMapEntry[]>([]);
  const selectedKeys = $derived(new Set(selected.map(row => mapKey(row.address))));
  const otherSessions = $derived(selected.filter(row => row.address.session_id !== map?.session));
  let action = $state<Action>("pause");
  let review = $state.raw<Review>();
  let request = $state.raw<Dtos["ControlFlowBatchRequest"]>();
  let pause = $state("");
  let busy = $state(false);
  let failure = $state<string>();
  let heading: HTMLHeadingElement | undefined = $state();
  const pauseKeys = $derived(review?.targets[0]?.observed.pause_keys ?? []);

  onMount(() => heading?.focus({ preventScroll: true }));

  function toggle(entry: FlowMapEntry, checked: boolean) {
    const key = mapKey(entry.address);
    selected = checked ? [...selected, entry] : selected.filter(row => mapKey(row.address) !== key);
  }

  async function prepare() {
    if (busy || !selected.length || (action === "release_pause" && selected.length !== 1)) return;
    const chosen = action;
    const targets: Target[] = [];
    const signal = active;
    busy = true;
    failure = undefined;
    try {
      for (const entry of selected) {
        const { result } = await source.flow(entry.address).execution(undefined, { signal });
        if (signal.aborted) return;
        targets.push({ entry, observed: result, request_id: crypto.randomUUID() });
      }
      review = { action: chosen, id: crypto.randomUUID(), targets };
      pause = "";
      await tick();
      if (!signal.aborted) heading?.focus({ preventScroll: true });
    } catch (error) {
      if (!signal.aborted) failure = error instanceof Error ? error.message : String(error);
    } finally { if (!signal.aborted) busy = false; }
  }

  async function submit() {
    if (busy || !review || (review.action === "release_pause" && !pause)) return;
    const chosen = review.action;
    const original = request ?? {
      request_id: review.id,
      commands: review.targets.map(({ entry, observed, request_id }) => ({
        flow: entry.address, request_id, action: chosen, expected_revision: observed.revision,
        ...(chosen === "release_pause" ? { pause_key: pause } : {}),
      })),
    };
    request = original;
    const signal = active;
    busy = true;
    failure = undefined;
    try {
      const batch = await source.submitControlBatch(original, { signal });
      if (!signal.aborted) onAccepted(batch);
    } catch (error) {
      if (!signal.aborted) failure = error instanceof Error ? error.message : String(error);
    } finally { if (!signal.aborted) busy = false; }
  }
</script>

<section class="control-batch" aria-label="Control batch" aria-busy={busy || undefined}>
  {#if review}
    <h2 bind:this={heading} tabindex="-1">Review {controlLabels[review.action]} · {review.targets.length} {review.targets.length === 1 ? "Flow" : "Flows"}</h2>
    <p>{consequences[review.action]}</p>
    <ul class="targets">
      {#each review.targets as { entry, observed } (mapKey(entry.address))}
        <li>
          <strong>{entry.title}</strong>
          <span>{executionPhase[observed.phase]} · revision {observed.revision}{observed.paused ? " · Paused" : ""}</span>
          <code>{mapKey(entry.address)}</code>
        </li>
      {/each}
    </ul>
    {#if review.action === "release_pause"}
      {#if pauseKeys.length}
        <label class="field">Pause
          <select bind:value={pause} disabled={busy || request !== undefined}>
            <option value="" disabled>Select a recorded pause</option>
            {#each pauseKeys as key (key)}<option value={key}>{key}</option>{/each}
          </select>
        </label>
      {:else}
        <p role="status">No pause identities are available for this Flow.</p>
      {/if}
    {/if}
    <div class="actions">
      {#if !request}<button type="button" disabled={busy} onclick={async () => { review = undefined; failure = undefined; await tick(); heading?.focus(); }}>Edit targets</button>{/if}
      <button type="button" disabled={busy} onclick={onCancel}>Control History</button>
      <button type="button" disabled={busy || (review.action === "release_pause" && !pause)} onclick={submit}>
        {busy ? "Submitting…" : request ? "Retry same batch" : `Confirm ${controlLabels[review.action]}`}
      </button>
    </div>
    {#if failure && request}<p>Batch <code>{request.request_id}</code></p>{/if}
  {:else}
    <h2 bind:this={heading} tabindex="-1">Choose Flows to control</h2>
    <label class="field">Action
      <select bind:value={action} disabled={busy}>
        {#each Object.entries(controlLabels) as [key, label] (key)}<option value={key}>{label}</option>{/each}
      </select>
    </label>
    {#if entries.length}
      <ul class="choices" aria-label="Flows in current Session">
        {#each entries as entry (mapKey(entry.address))}
          {@const checked = selectedKeys.has(mapKey(entry.address))}
          <li>
            <label>
              <input type="checkbox" {checked} disabled={busy} onchange={event => toggle(entry, event.currentTarget.checked)} />
              <span>{entry.title}</span>
              {#if entry.phase}<small>{executionPhase[entry.phase]}</small>{/if}
            </label>
          </li>
        {/each}
      </ul>
      {#if map?.more}<button type="button" disabled={map.pending || busy} onclick={map.more}>Load more Flows</button>{/if}
    {:else}
      <p role="status">{map?.pending ? "Loading Flows…" : "Select a Session with Flows to control."}</p>
    {/if}
    {#if otherSessions.length}
      <ul class="choices" aria-label="Selected Flows from other Sessions">
        {#each otherSessions as entry (mapKey(entry.address))}
          <li><label><input type="checkbox" checked disabled={busy} onchange={() => toggle(entry, false)} /> <span>{entry.title}</span></label></li>
        {/each}
      </ul>
    {/if}
    {#if action === "release_pause" && selected.length > 1}<p role="status">Release pause uses one Flow and one recorded pause.</p>{/if}
    <div class="actions">
      <button type="button" disabled={busy} onclick={onCancel}>Cancel</button>
      <button type="button" disabled={busy || selected.length === 0 || (action === "release_pause" && selected.length !== 1)} onclick={prepare}>
        {busy ? "Reading execution…" : `Review · ${selected.length}`}
      </button>
    </div>
  {/if}
  {#if failure}<p role="alert">{failure}</p>{/if}
</section>

<style>
  .control-batch { display: grid; gap: .6rem; }
  h2, p, ul { margin: 0; }
  h2 { font-size: var(--fs); }
  p, code { overflow-wrap: anywhere; }
  code, small, .targets span { color: var(--muted); }
  ul { list-style: none; padding: 0; }
  .targets li, .choices label { padding: .4rem .55rem; border-block-end: 1px solid var(--line); }
  .targets li { display: grid; gap: .15rem; }
  .field, .choices label, .actions { display: flex; flex-wrap: wrap; align-items: center; gap: .5rem; }
  select { max-inline-size: min(100%, 26rem); }
  .choices small { margin-inline-start: auto; }
  .actions { justify-content: flex-end; }
  [role="alert"] { color: var(--danger); }
</style>

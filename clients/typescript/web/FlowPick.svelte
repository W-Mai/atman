<script lang="ts">
  import { onDestroy } from "svelte";
  import type { Dtos } from "../src/index.ts";
  import { shortId, useNames } from "./names.ts";
  import { stepFocus } from "./pick-keys.ts";

  let { session, value = $bindable(""), label, disabled = false }: { session: string; value: string; label: string; disabled?: boolean } = $props();
  const names = useNames();
  let rows = $state.raw<Dtos["FlowListEntry"][]>([]);
  let next = $state<string>();
  let busy = $state(false);
  let problem = $state("");
  let list = $state<HTMLElement>();
  let read: AbortController | undefined;

  async function load(before?: string) {
    read?.abort();
    const call = read = new AbortController();
    busy = true; problem = "";
    try {
      const page = await names.flowsOf(session, before, call.signal);
      if (read !== call) return;
      rows = before ? [...rows, ...page.rows] : page.rows;
      next = page.next;
    } catch (error) {
      if (read === call) problem = error instanceof Error ? error.message : "Could not read Flows.";
    } finally {
      if (read === call) { read = undefined; busy = false; }
    }
  }
  let loaded = "";
  // A different Session starts a new list; an unchanged one keeps what is shown.
  $effect(() => {
    if (session === loaded) return;
    // The first Session keeps a value that was set before the list opened.
    if (loaded) value = "";
    loaded = session;
    rows = []; next = undefined;
    if (session) void load();
  });
  onDestroy(() => read?.abort());
</script>

<div class="pick" role="group" aria-label={label}>
  <span class="legend">{label}</span>
  {#if !session}<p class="muted">Choose a Session first.</p>{:else}
    <p class="chosen">{#if value}<span class="state-ok">[x]</span> {names.flow({ session_id: session, instance_id: value }) ?? "Flow"} <small>{shortId(value)}</small>{:else}<span class="muted">[ ] Choose a Flow</span>{/if}</p>
    <div class="rows" bind:this={list} role="listbox" aria-label={label + " choices"} tabindex="-1" onkeydown={e => stepFocus(list, e)}>
      {#each rows as row (row.flow.instance_id)}
        <button type="button" role="option" aria-selected={row.flow.instance_id === value} {disabled} class:picked={row.flow.instance_id === value} onclick={() => value = row.flow.instance_id}>
          <span class="name">{row.entry ?? "Flow"}</span><small>{shortId(row.flow.instance_id)}</small>
        </button>
      {:else}{#if !busy}<p class="muted">This Session has no usable Flows.</p>{/if}{/each}
    </div>
    {#if next}<button type="button" disabled={busy} onclick={() => load(next)}>Load more Flows</button>{/if}
  {/if}
  {#if busy}<p class="muted" role="status">Reading Flows…</p>{/if}
  {#if problem}<p role="alert" class="state-bad">{problem}</p>{/if}
</div>

<style>
  .pick { display: grid; gap: 4px; min-inline-size: 0; }
  .legend { color: var(--muted); }
  .chosen, p { margin: 0; overflow-wrap: anywhere; }
  .muted, small { color: var(--muted); }
  .rows { display: grid; max-block-size: calc(var(--row-h) * 4); overflow: auto; overscroll-behavior: contain; background: var(--surface); }
  .rows button { display: flex; justify-content: space-between; gap: 2ch; text-align: start; background: transparent; border-inline-start: 3px solid transparent; min-block-size: var(--row-h); }
  .rows button.picked { background: var(--row-selected); border-inline-start-color: var(--accent); }
  .name { min-inline-size: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
</style>

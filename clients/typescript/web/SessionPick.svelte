<script lang="ts">
  import { onDestroy, onMount } from "svelte";
  import { shortId, useNames } from "./names.ts";
  import { stepFocus } from "./pick-keys.ts";

  let { value = $bindable(""), label, disabled = false }: { value: string; label: string; disabled?: boolean } = $props();
  const names = useNames();
  let query = $state("");
  let rows = $state.raw<{ id: string; title: string }[]>([]);
  let busy = $state(false);
  let problem = $state("");
  let list = $state<HTMLElement>();
  let read: AbortController | undefined;
  let typing: ReturnType<typeof setTimeout> | undefined;

  async function load() {
    read?.abort();
    const call = read = new AbortController();
    busy = true; problem = "";
    try {
      const found = await names.find(query, call.signal);
      if (read === call) rows = found;
    } catch (error) {
      if (read === call) problem = error instanceof Error ? error.message : "Could not read Sessions.";
    } finally {
      if (read === call) { read = undefined; busy = false; }
    }
  }
  function search() { clearTimeout(typing); typing = setTimeout(() => void load(), 160); }
  onMount(() => { void load(); });
  onDestroy(() => { clearTimeout(typing); read?.abort(); });
</script>

<div class="pick" role="group" aria-label={label}>
  <span class="legend">{label}</span>
  <p class="chosen">{#if value}<span class="state-ok">[x]</span> {names.sessionLabel(value)} <small>{shortId(value)}</small>{:else}<span class="muted">[ ] Choose a Session</span>{/if}</p>
  <input type="search" aria-label={"Find " + label} placeholder="Find a Session by name…" maxlength="256" {disabled} bind:value={query} oninput={search}
    onkeydown={e => { if (e.key === "ArrowDown") { e.preventDefault(); stepFocus(list, 0); } }}/>
  <div class="rows" bind:this={list} role="listbox" aria-label={label + " choices"} tabindex="-1" onkeydown={e => stepFocus(list, e)}>
    {#each rows as row (row.id)}
      <button type="button" role="option" aria-selected={row.id === value} {disabled} class:picked={row.id === value} onclick={() => value = row.id}>
        <span class="name">{row.title}</span><small>{shortId(row.id)}</small>
      </button>
    {:else}{#if !busy}<p class="muted">No matching Sessions.</p>{/if}{/each}
  </div>
  {#if busy}<p class="muted" role="status">Reading Sessions…</p>{/if}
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

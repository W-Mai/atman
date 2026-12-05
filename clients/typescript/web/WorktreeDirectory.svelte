<script lang="ts">
  import { onMount } from "svelte";
  import type { Dtos, FlowClient } from "../src/index.ts";
  import WorkMark from "./WorkMark.svelte";
  import { useNames } from "./names.ts";
  const names = useNames();

  let { flow, current, changeSupported, navigateTo }: {
    flow: FlowClient;
    current: () => boolean;
    changeSupported: boolean;
    navigateTo: (session: string, flow?: Dtos["FlowAddress"]) => void;
  } = $props();

  type Source = Dtos["WorktreeSource"];
  type Entry = Dtos["WorktreeEntry"];
  type Change = Dtos["WorktreeChange"];
  let locations = $state.raw<readonly Dtos["WorktreeLocation"][]>([]);
  let errors = $state.raw<readonly string[]>([]);
  let next = $state.raw<Dtos["WorktreeScanCursor"]>();
  let selection = $state.raw<Source>();
  let registry = $state.raw<Dtos["WorktreeRegistryView"]>();
  let review = $state.raw<Entry>();
  let force = $state(false);
  let busy = $state(false);
  let changing = $state(false);
  let loaded = $state(false);
  let problem = $state("");
  let notice = $state("");
  let active: AbortController | undefined;
  let disposed = false;
  const valid = () => !disposed && current();
  const text = (value: Dtos["OverviewText"]) => value.text + (value.truncated ? "…" : "");

  async function read(source?: Source, cursor?: Dtos["WorktreeScanCursor"]) {
    if (!valid()) return;
    active?.abort();
    const request = active = new AbortController();
    selection = source;
    busy = true;
    problem = "";
    try {
      if (source) {
        const result = await flow.worktreeRegistry(source, { signal: request.signal });
        if (request === active && valid()) registry = result;
      } else {
        const result = await flow.worktreeDirectory(cursor, { signal: request.signal });
        if (request !== active || !valid()) return;
        const unique = new Map<string, Dtos["WorktreeLocation"]>();
        for (const row of [...(cursor ? locations : []), ...result.locations]) {
          const key = JSON.stringify([row.repository, row.storage]);
          if (!unique.has(key)) unique.set(key, row);
        }
        locations = [...unique.values()];
        errors = cursor ? [...errors, ...result.errors] : result.errors;
        next = result.next ?? undefined;
        loaded = true;
      }
    } catch (error) {
      if (request === active && valid()) problem = error instanceof Error ? error.message : "Could not read worktrees.";
    } finally {
      if (request === active) { active = undefined; busy = false; }
    }
  }

  async function open(source: Source) {
    registry = review = undefined;
    notice = "";
    await read(source);
  }

  function back() {
    selection = registry = review = undefined;
    notice = problem = "";
    active?.abort();
    active = undefined;
    busy = false;
    if (!loaded) void read();
  }

  async function change(row: Entry, action: Change) {
    if (!selection || changing || busy || !valid()) return;
    const source = selection;
    changing = true;
    problem = notice = "";
    try {
      const result = await flow.changeWorktree({ source, id: row.id, observed: row.observed, change: action });
      if (!valid()) return;
      notice = action.kind === "release" ? "Checkout removed." : result.retained ? "Checkout retention enabled." : "Automatic cleanup enabled.";
      review = undefined;
      // The acknowledgement stays visible during a later refresh failure.
      await read(source);
    } catch (error) {
      if (valid()) problem = error instanceof Error ? error.message : "The worktree change could not be confirmed.";
    } finally {
      changing = false;
    }
  }

  function reviewRelease(row: Entry) {
    review = row;
    force = row.pending_force ?? false;
    problem = notice = "";
  }

  onMount(() => {
    void read();
    return () => { disposed = true; active?.abort(); active = undefined; };
  });
</script>

<div class="toolbar">
  {#if selection}<button type="button" disabled={changing} onclick={back}>← All worktrees</button>
  {:else}<button type="button" disabled={changing} onclick={() => open({kind: "flow", flow: flow.address})}>Focused Flow</button>{/if}
  <button type="button" disabled={busy || changing} onclick={() => { review = undefined; void read(selection); }}>Refresh</button>
</div>

{#if selection && registry}
  <h3>{registry.location.title}</h3>
  <dl>
    <dt>Repository</dt><dd>{registry.location.repository}</dd>
    {#if registry.location.storage !== registry.location.repository}<dt>Storage</dt><dd>{registry.location.storage}</dd>{/if}
  </dl>
  {#if !registry.registry_present}<p>No registry at this location.</p>{/if}
  {#each registry.entries as row (row.id)}
    <details>
      <summary>{row.id} <span class="muted">{row.state.replaceAll("_", " ")} · {row.retained ? "Retained" : "Automatic cleanup"}</span></summary>
      <p>{row.path}</p>
      {#if row.checkout.state === "available"}
        <p>{row.checkout.branch ? text(row.checkout.branch) : "Detached HEAD"} · {text(row.checkout.head)} · {row.checkout.dirty ? "Uncommitted changes" : "Clean"}</p>
      {:else if row.checkout.state === "unavailable"}<p>{text(row.checkout.reason)}</p>
      {:else}<p>Checkout missing.</p>{/if}
      {#each row.references as reference}
        <button type="button" disabled={changing} onclick={() => navigateTo(reference.session_id, reference)}>Open {names.flowLabel(reference)}</button>
      {/each}
      {#if changeSupported}
        <div class="toolbar">
          {#if row.retention_target != null}
            {@const retained = row.retention_target}
            <button type="button" disabled={busy || changing} onclick={() => change(row, {kind: "retain", retained})}>{retained ? "Retain checkout" : "Use automatic cleanup"}</button>
          {/if}
          {#if row.releasable && review !== row}<button type="button" disabled={busy || changing} onclick={() => reviewRelease(row)}>Remove checkout…</button>{/if}
        </div>
        {#if review === row}
          <div class="review">
            <p>Remove {row.path}? Its Flow history will remain readable.</p>
            {#if row.pending_force === true}<p>Resume the recorded removal that includes uncommitted changes.</p>
            {:else if row.pending_force == null && row.checkout.state === "available" && row.checkout.dirty}
              <label><input type="checkbox" bind:checked={force} disabled={changing}/> Remove uncommitted changes</label>
            {/if}
            <div class="toolbar">
              <button type="button" disabled={busy || changing} onclick={() => change(row, {kind: "release", force})}>{changing ? "Removing…" : "Confirm removal"}</button>
              <button type="button" disabled={changing} onclick={() => review = undefined}>Keep checkout</button>
            </div>
          </div>
        {/if}
      {/if}
    </details>
  {:else}
    {#if registry.registry_present}<p>No registered checkouts.</p>{/if}
  {/each}
{:else if !selection}
  <ul aria-label="Worktree locations">
    {#each locations as location}
      <li><button type="button" onclick={() => open(location.source)}>{location.title} <span class="muted">{location.repository}{location.storage === location.repository ? "" : " · " + location.storage}</span></button></li>
    {:else}
      {#if loaded && !busy}<li>{next ? "No worktree locations in this part of the directory." : "No worktree locations found."}</li>{/if}
    {/each}
  </ul>
  {#if next}<button type="button" disabled={busy} onclick={() => read(undefined, next)}>Scan more locations</button>{/if}
  {#each errors as error}<p class="muted">{error}</p>{/each}
{/if}

{#if busy}<p role="status"><WorkMark running /> Reading worktrees…</p>{/if}
{#if notice}<p role="status">{notice}</p>{/if}
{#if problem}<p role="alert">{problem}</p>{/if}

<style>
  .toolbar { display: flex; flex-wrap: wrap; gap: .45lh 1ch; margin-block: .4lh; }
  ul { margin: 0; padding: 0; list-style: none; }
  .muted { color: var(--muted); }
  li, details { border-block-start: 1px solid var(--line); padding: .4lh 0; }
  summary { cursor: pointer; }
  summary span { margin-inline-start: 1ch; }
  dl { display: grid; grid-template-columns: max-content minmax(0, 1fr); gap: .4lh 1ch; }
  dd { margin: 0; }
  .review { padding: .5lh 1ch; border: 1px solid var(--line); }
  p, summary, dd, li { overflow-wrap: anywhere; }
</style>

<script lang="ts">
  import { onMount } from "svelte";
  import type { Dtos, FlowClient } from "../src/index.ts";
  import WorkMark from "./WorkMark.svelte";
  let { flow, current }: { flow: FlowClient; current: () => boolean } = $props();
  type Scope = Dtos["ProjectStorageScope"];
  let project = $state.raw<Dtos["ProjectStorageSetting"] | null>();
  let choice = $state<Scope>("global");
  let busy = $state(false);
  let problem = $state("");
  let saved = $state(false);
  let lifetime = new AbortController();
  const labels = { global: "Host data directory", local: "Project .atman directory" };
  async function update(save = false) {
    if (!current() || busy || (save && (!project || project.new_session_scope === choice))) return;
    busy = true; problem = ""; saved = false;
    try {
      const options = {signal: lifetime.signal};
      const result = save && project ? await flow.setProjectStorage(project, choice, options) : await flow.projectStorage(options);
      if (lifetime.signal.aborted || !current()) return;
      project = result.project ?? null;
      if (project) choice = project.new_session_scope;
      saved = save;
    } catch (error) {
      if (lifetime.signal.aborted || !current()) return;
      problem = error instanceof Error ? error.message : "Could not read the project setting.";
    } finally { if (!lifetime.signal.aborted) busy = false; }
  }
  onMount(() => { void update(); return () => lifetime.abort(); });
</script>

{#if project}
  <dl>
    <dt>Project</dt><dd>{project.project_root}</dd>
    <dt>This Session</dt><dd>{labels[project.session_scope]}<code>{project.storage_root}</code></dd>
  </dl>
  <fieldset disabled={busy || !!problem}>
    <legend>Project data for new Sessions</legend>
    {#each (["global", "local"] as const) as scope}
      <label><input type="radio" bind:group={choice} value={scope} onchange={() => saved = false} /> {labels[scope]}</label>
    {/each}
  </fieldset>
{:else if project === null}
  <p>This Session has no project.</p>
{/if}
{#if problem}<p role="alert">{problem}</p>{/if}
<div class="storage-actions">
  {#if project}<button type="button" disabled={busy || !!problem || choice === project.new_session_scope} onclick={() => update(true)}>Save</button>{/if}
  <button type="button" disabled={busy} onclick={() => update()}>Refresh</button>
  {#if busy}<span role="status"><WorkMark running /> Working…</span>{:else if saved}<span role="status">Saved for new Sessions</span>{/if}
</div>

<style>
  dl { display: grid; grid-template-columns: max-content 1fr; gap: .5lh 2ch; }
  dt, code { color: var(--work-meta); }
  dd { min-width: 0; margin: 0; overflow-wrap: anywhere; }
  code { display: block; font: inherit; }
  fieldset { margin: 1lh 0; padding: .6lh 1ch; border: 1px solid var(--line); }
  label { display: block; padding: .25lh 1ch; cursor: pointer; }
  .storage-actions { display: flex; align-items: center; gap: 1ch; }
</style>

<script lang="ts">
  import { untrack } from "svelte";
  import type { Dtos, FlowClient } from "../src/index.ts";
  import WorkMark from "./WorkMark.svelte";

  let {flow, store, current, visible}: {visible:boolean; flow:FlowClient; store:string; current:() => boolean} = $props();
  type Action = Dtos["KnowledgeOrganizationAction"];
  let page = $state.raw<Dtos["KnowledgeOrganizationPage"]>();
  let outcome = $derived(page?.outcome);
  let busy = $state(false);
  let problem = $state("");
  let query = $state("");
  let filter = $state("");
  let except = $state(false);
  let ids = $state.raw(new Set<string>());
  const count = $derived(outcome?.kind === "review" ? (except ? outcome.total - ids.size : ids.size) : 0);
  let pending: AbortController | undefined;
  let timer: ReturnType<typeof setTimeout>;
  function toggle(id: string) {
    const next = new Set(ids);
    if (!next.delete(id)) next.add(id);
    ids = next;
  }
  function selectAll() { except = count !== (outcome?.kind === "review" ? outcome.total : 0); ids = new Set(); }
  async function operate(action: Action, offset = 0) {
    if (pending || !visible || !current()) return;
    clearTimeout(timer);
    const controller = new AbortController();
    pending = controller; busy = true; problem = "";
    try {
      const result = await flow.organizeKnowledge(store, offset, filter, action, {signal:controller.signal});
      if (controller.signal.aborted || !current()) return;
      const changed = page?.revision !== result.revision;
      if (changed) { except = false; ids = new Set(); }
      page = result;
      if (changed && offset && result.outcome.kind === "review") timer = setTimeout(() => void operate({kind:"inspect"}), 0);
      else if (result.outcome.kind === "generating" || result.outcome.kind === "applying")
        timer = setTimeout(() => void operate({kind:"inspect"}), 500);
    } catch (error) {
      if (!controller.signal.aborted && current()) problem = error instanceof Error ? error.message : "Could not read organization.";
    } finally {
      if (pending === controller) { pending = undefined; busy = false; }
    }
  }
  function generate() {
    if (page) { query = filter = ""; void operate({kind:"generate",previous:page.revision,request:crypto.randomUUID()}); }
  }
  function apply() {
    if (page && count) void operate({kind:"apply",revision:page.revision,except,ids:[...ids]});
  }
  function cancel() {
    if (page) void operate({kind:"cancel",revision:page.revision});
  }
  function key(event: KeyboardEvent) {
    if (event.target instanceof HTMLInputElement && event.target.type === "search") return;
    if (busy || problem || !outcome || event.repeat || event.isComposing || event.ctrlKey || event.shiftKey || event.metaKey || event.altKey) return;
    switch (event.key.toLowerCase()) {
      case "s": if (outcome.kind !== "review" || !outcome.total) return; selectAll(); break;
      case "a": if (!count) return; apply(); break;
      case "c": if (outcome.kind !== "generating" && outcome.kind !== "review") return; cancel(); break;
      case "o": if (outcome.kind === "applying" || outcome.kind === "generating" || (outcome.kind === "review" && outcome.total)) return; generate(); break;
      default: return;
    }
    event.preventDefault(); event.stopPropagation();
  }
  $effect(() => {
    if (!visible) return;
    untrack(() => void operate({kind:"inspect"}, page?.offset ?? 0));
    return () => {clearTimeout(timer);pending?.abort();pending = undefined;busy = false;};
  });
</script>

<!-- svelte-ignore a11y_no_noninteractive_element_interactions (Panel shortcuts augment the native buttons and checkboxes.) -->
<section aria-label="Organize project records" onkeydown={key}>
  {#if problem}
    <p role="alert">{problem}</p><button disabled={busy} onclick={() => operate({kind:"inspect"})}>Check status</button>
  {:else if !outcome || outcome.kind === "generating" || outcome.kind === "applying"}
    <p role="status"><WorkMark running/> {outcome?.kind === "generating" ? "Generating suggestions…" : outcome?.kind === "applying" ? "Applying selection…" : "Reading organization…"}</p>
    {#if outcome?.kind === "generating"}
      {#if outcome.total}<progress aria-label="Records classified" value={outcome.completed} max={outcome.total}></progress> {outcome.completed} / {outcome.total}{/if}
      <button disabled={busy} onclick={cancel} aria-keyshortcuts="C">Stop</button>
    {/if}
  {:else if outcome.kind === "review" && outcome.total && page}
    <form onsubmit={e => {e.preventDefault(); filter = query.trim(); void operate({kind:"inspect"});}}>
      <input type="search" aria-label="Filter proposals" placeholder="Find by record, category or reason…" maxlength="256" bind:value={query}/>
      <button disabled={busy}>Find</button>
    </form>
    <nav aria-label="Organization actions">
      <button disabled={busy} onclick={selectAll} aria-keyshortcuts="S" title="Select across all pages and filters">{count === outcome.total ? "Clear selection" : "Select all"}</button>
      <button disabled={busy || !count} onclick={apply} aria-keyshortcuts="A">Apply selected · {count}</button>
      <button disabled={busy} onclick={cancel} aria-keyshortcuts="C">Discard</button>
    </nav>
    {#each outcome.rows as row (row.id)}
      <div class="proposal">
        <label><input type="checkbox" checked={ids.has(row.id) !== except} disabled={busy} onchange={() => toggle(row.id)}/>
          <span>{row.title || row.id}</span><strong>{row.category}</strong></label>
        <details><summary>Details</summary><small>{row.id} · Revision {row.revision}</small>
          {#if row.reason}<p>{row.reason}</p>{/if}
          {#if row.related_ids.length}<ul aria-label="Proposed related records">{#each row.related_ids as id}<li>{id}</li>{/each}</ul>{/if}
        </details>
      </div>
    {:else}<p>No matching proposals.</p>{/each}
    {#if outcome.matches > 25}<nav aria-label="Organization pages">
      <button disabled={busy || !page.offset} onclick={() => operate({kind:"inspect"},page!.offset - 25)}>Previous</button>
      <span>{page.offset + 1}–{page.offset + outcome.rows.length} / {outcome.matches}</span>
      <button disabled={busy || page.offset + 25 >= outcome.matches} onclick={() => operate({kind:"inspect"},page!.offset + 25)}>Next</button>
    </nav>{/if}
  {:else}
    {#if outcome.kind === "review"}<p role="status">No active project records to organize.</p>
    {:else if outcome.kind === "applied"}<p role="status">Applied to {outcome.count} {outcome.count === 1 ? "record" : "records"}.</p>
    {:else if outcome.kind === "cancelled"}<p role="status">Organization cancelled.</p>
    {:else if outcome.kind === "generation_failed"}<p role="alert">Could not generate proposals. Check the current model and try again.</p>
    {:else if outcome.kind === "apply_failed"}<p role="alert">Could not save the selected revisions. Refresh the project records and generate a new review.</p>{/if}
    <p>Suggest categories and related records with the current model.</p>
    <button disabled={busy} onclick={generate} aria-keyshortcuts="O">Generate suggestions</button>
  {/if}
</section>

<style>
  input[type="search"] { flex:1; min-width:12ch; }
  form, nav, label { display:flex; align-items:center; flex-wrap:wrap; gap:1ch; }
  .proposal { border-bottom:1px dotted var(--work-rail); padding:.45lh 1ch; }
  label { cursor:pointer; } label span { flex:1; min-width:12ch; } label strong { color:var(--accent); }
  details { padding-inline-start:3ch; } summary { cursor:pointer; color:var(--work-meta); }
  p, ul { margin:.5lh 0; } small { overflow-wrap:anywhere; }
</style>

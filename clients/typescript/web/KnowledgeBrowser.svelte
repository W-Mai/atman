<script lang="ts">
  import { onMount, onDestroy, tick } from "svelte";
  import type { Dtos, FlowClient } from "../src/index.ts";
  import WorkMark from "./WorkMark.svelte";

  import KnowledgeOrganization from "./KnowledgeOrganization.svelte";
  import LeaveReview from "./LeaveReview.svelte";
  import { changed, saveShortcut } from "./edit-guard.ts";

  let { flow, current, management, organize }: { flow: FlowClient; current: () => boolean; management: boolean; organize:boolean } = $props();
  type Section = Dtos["KnowledgeSection"] | "organize";
  let store = $state<string>();
  let visitedOrganization = $state(false);
  const sections = $derived<Section[]>(organize && store ? ["confessions","rules","organize"] : ["confessions","rules"]);
  const tabId = $props.id();
  let section = $state<Section>("confessions");
  let query = $state("");
  let page = $state.raw<Dtos["FlowKnowledgePage"]>();
  type DraftFields = { [K in keyof typeof labels]: string };
  let edit = $state<DraftFields>();
  let reviewing = $state(false);
  let reading = $state(false);
  let saving = $state(false);
  let problem = $state("");
  let notice = $state("");
  let firstField = $state<HTMLTextAreaElement>();
  let snapshot: DraftFields | undefined;
  let leaving = $state<() => void>();
  /** Run `then` now, or after the user decides what to do with an unsaved revision. */
  export function leave(then: () => void) {
    if (edit && snapshot && changed(snapshot, edit)) leaving = then; else then();
  }
  async function leaveSave() {
    const then = leaving;
    leaving = undefined;
    if (await submitRevision()) then?.();
  }
  function submitRevision(): Promise<boolean> {
    return record && edit ? save({kind:"revise", id:record.id, revision:record.revision, fields:edit}) : Promise.resolve(false);
  }
  let active: AbortController | undefined;
  let timer: ReturnType<typeof setTimeout>;
  const labels = {trigger: "Trigger", rule_violated: "Rule", what_i_did: "Action", why: "Reason", mitigation: "Mitigation"} as const;
  const keys = Object.keys(labels) as (keyof typeof labels)[];
  const record = $derived(page?.confession);
  const related = $derived(record?.related);
  let trail = $state.raw<{query:string; offset:number; id:string; related:number}[]>([]);
  let list = $state<HTMLDivElement>();
  function openTab(next: typeof section) {
    if (next === section || saving || edit || reviewing) return;
    section = next; trail = []; notice = "";
    if (next === "organize") { cancel(); visitedOrganization = true; } else void load();
  }
  function tabKeys(event: KeyboardEvent) {
    if (!["ArrowLeft","ArrowRight","Home","End"].includes(event.key)) return;
    event.preventDefault();
    const i = sections.indexOf(section);
    const next = sections[event.key === "Home" ? 0 : event.key === "End" ? sections.length - 1 : (i + (event.key === "ArrowRight" ? 1 : -1) + sections.length) % sections.length]!;
    openTab(next);
    document.getElementById(tabId + "-" + next)?.focus();
  }
  function moveRow(event: KeyboardEvent) {
    if (event.isComposing || !list || !["ArrowDown","ArrowUp","Home","End"].includes(event.key)) return;
    const rows = [...list.querySelectorAll<HTMLButtonElement>("button:not(:disabled)")];
    const index = rows.indexOf(event.currentTarget as HTMLButtonElement);
    const next = event.key === "Home" ? 0 : event.key === "End" ? rows.length - 1 : index + (event.key === "ArrowDown" ? 1 : -1);
    event.preventDefault();
    rows[Math.max(0, Math.min(rows.length - 1,next))]?.focus();
  }
  async function follow(id: string) {
    if (!page || !record) return;
    trail = [...trail.slice(-31), {query,offset:page.offset,id:record.id,related:related?.offset ?? 0}];
    query = id; notice = ""; await load(0,id); await focusRecord(id);
  }
  async function back() {
    const previous = trail.at(-1);
    if (!previous) return;
    trail = trail.slice(0,-1); query = previous.query;
    await load(previous.offset,previous.id,undefined,previous.related); await focusRecord(previous.id);
  }

  async function focusRecord(id: string) {
    await tick();
    if (current() && page?.selected === id) list?.querySelector<HTMLButtonElement>('button[aria-current="true"]')?.focus({preventScroll:true});
  }

  function cancel() { clearTimeout(timer); active?.abort(); active = undefined; reading = false; }
  onDestroy(cancel);
  onMount(() => { void load(); });

  async function load(offset = 0, selected?: string, historyOffset?: number, relatedOffset?: number) {
    if (!current() || saving || section === "organize") return;
    cancel();
    const controller = new AbortController();
    active = controller; reading = true; problem = ""; edit = undefined; reviewing = false;
    page = page && page.section === section && page.query === query.trim() && page.offset === offset
      ? { ...page, selected: selected ?? null, confession: null, rule_source:null, history: null, content: null } : undefined;
    try {
      const reply = await flow.knowledge({section, offset, selected: selected ?? null, query: query.trim(),
        history_offset: historyOffset ?? null, related_offset:relatedOffset ?? null}, {signal: controller.signal});
      if (controller === active && current()) { page = reply; store = reply.store ?? undefined; }
    } catch (error) {
      if (active === controller && current()) problem = error instanceof Error ? error.message : "Knowledge unavailable";
    } finally {
      if (active === controller) { active = undefined; reading = false; }
    }
  }

  function search() {
    cancel(); page = undefined; trail = []; notice = ""; problem = ""; edit = undefined; reviewing = false;
    timer = setTimeout(() => void load(), 160);
  }
  function revise() {
    if (!record?.fields) return;
    edit = {...record.fields}; snapshot = {...record.fields}; leaving = undefined; notice = ""; problem = "";
    void tick().then(() => firstField?.focus());
  }
  async function save(change: Dtos["KnowledgeChange"]): Promise<boolean> {
    if (!current() || saving || !page?.store) return false;
    cancel();
    const controller = new AbortController();
    active = controller; saving = true; problem = ""; notice = "";
    const {offset, selected, store} = page;
    try {
      await flow.editKnowledge(store, change, {signal: controller.signal});
      if (active !== controller || !current()) return false;
      saving = false;
      notice = change.kind === "reload_rules" ? "Rules reloaded." : change.kind === "archive" ? "Record archived." : "Revision saved.";
      await load(change.kind === "archive" ? 0 : offset, change.kind === "revise" && selected ? selected : undefined);
      return true;
    } catch (error) {
      if (active === controller && current()) problem = error instanceof Error ? error.message : "Change failed";
      return false;
    } finally {
      if (active === controller) { active = undefined; saving = false; }
    }
  }
</script>

<div role="tablist" aria-label="Knowledge section">
  {#each sections as tab}
    <button role="tab" id={tabId+"-"+tab} aria-controls={tabId+"-panel"} aria-selected={section === tab}
      tabindex={section === tab ? 0 : -1} disabled={saving || !!edit || reviewing} onkeydown={tabKeys} onclick={() => openTab(tab)}>
      {tab === "confessions" ? "Project confessions" : tab === "rules" ? "Loaded rules" : "Organize"}
    </button>
  {/each}
</div>
<div role="tabpanel" id={tabId+"-panel"} aria-labelledby={tabId+"-"+section}>
{#if visitedOrganization && store}
  <div hidden={section !== "organize"}><KnowledgeOrganization {flow} {store} {current} visible={section === "organize"} /></div>
{/if}
{#if section !== "organize"}
<form onsubmit={e => {e.preventDefault(); notice = ""; trail = []; void load();}}>
  <input aria-label="Filter knowledge" placeholder="Find by name or description…" maxlength="256" disabled={saving || !!edit || reviewing} bind:value={query} oninput={search}/>
  <button disabled={saving || !!edit || reviewing}>Find</button>
</form>
{#if reading || saving}<p role="status"><WorkMark running/> {saving ? "Saving…" : "Loading…"}</p>{/if}
{#if problem}<p role="alert">{problem}</p>{/if}
{#if notice}<p role="status">{notice}</p>{/if}
{#if trail.length}<button disabled={reading || saving || !!edit || reviewing} onclick={back}>‹ Back to record</button>{/if}
{#if page}
  {#if section === "rules" && management && page.store}<button disabled={saving} onclick={() => save({kind:"reload_rules"})}>Reload rules</button>{/if}
  <div class="hits" bind:this={list} aria-label="Knowledge entries">
    {#each page.rows as row}
      <button disabled={saving || !!edit || reviewing} aria-current={row.id === page.selected} onkeydown={moveRow} onclick={() => {notice = ""; void load(page!.offset, row.id);}}>
        <small>{row.scope}</small><span>{row.id === row.title || section === "confessions" ? row.title : row.id + " · " + row.title}</span>
      </button>
    {:else}<p>No matching {section}.</p>{/each}
  </div>
  {#if page.total > 48}<nav aria-label="Knowledge pages">
    <button disabled={saving || !!edit || reviewing || page.offset === 0} onclick={() => load(Math.max(0, page!.offset - 48))}>Previous</button>
    <span>{page.offset + 1}–{page.offset + page.rows.length} / {page.total}</span>
    <button disabled={saving || !!edit || reviewing || page.offset + page.rows.length >= page.total} onclick={() => load(page!.offset + 48)}>Next</button>
  </nav>{/if}
  {#if record && edit}
    {#if leaving}<LeaveReview what="this revision" busy={saving} save={leaveSave} discard={() => { const then = leaving; leaving = undefined; snapshot = edit && {...edit}; then?.(); }} cancel={() => leaving = undefined}/>{/if}
    <form class="edit" use:saveShortcut onsubmit={e => {e.preventDefault(); void submitRevision();}}>
      {#each keys as key, index}<label>{labels[key]}
        {#if index === 0}<textarea rows="2" bind:this={firstField} bind:value={edit[key]} disabled={saving}></textarea>
        {:else}<textarea rows="2" bind:value={edit[key]} disabled={saving}></textarea>{/if}
      </label>{/each}
      <nav><button type="button" disabled={saving} onclick={() => leave(() => {edit = undefined; if (problem) void load(page!.offset, record?.id);})}>Cancel</button>
        <button disabled={saving}>Save revision</button></nav>
    </form>
  {:else if page.selected}
    {#if record}
      <small>{record.category || "Uncategorized"} · Revision {record.revision} · {new Date(record.created_at).toLocaleString()}</small>
      <nav aria-label="Record actions">
        <button disabled={saving || reviewing} aria-pressed={!!page.history} onclick={() => load(page!.offset, record!.id, page!.history ? undefined : 0)}>History</button>
        {#if management && page.store}
          <button disabled={saving || reviewing || !record.fields} onclick={revise}>Edit record</button>
          <button disabled={saving || reviewing} onclick={() => {reviewing = true; problem = "";}}>Archive…</button>
        {/if}
      </nav>
      {#if reviewing}<p>Archive this revision and remove the record from the active catalog?</p>
        <nav><button disabled={saving} onclick={() => reviewing = false}>Cancel</button>
          <button disabled={saving} onclick={() => save({kind:"archive", id:record!.id, revision:record!.revision})}>Confirm archive</button></nav>
      {/if}
    {/if}
    {#if page.rule_source}
      <p class="rule-source"><strong>{page.selected}</strong> · {page.rule_source.scope} · {page.rule_source.source}<br/>{page.rule_source.path}</p>
    {/if}
    {#if related && record && !page.history && !reviewing}
      <nav aria-label="Related records"><small>Related · {related.total}</small>
        {#each related.rows as row}
          <button disabled={reading || saving || row.title == null} title={row.id} onclick={() => follow(row.id)}>{row.title ?? row.id}</button>
        {/each}
      </nav>
      {#if related.total > 24}<nav aria-label="Related record pages">
        <button disabled={reading || saving || !related.offset} onclick={() => load(page!.offset,record!.id,undefined,Math.max(0,related!.offset-24))}>Previous related</button>
        <button disabled={reading || saving || related.offset+24 >= related.total} onclick={() => load(page!.offset,record!.id,undefined,related!.offset+24)}>Next related</button>
      </nav>{/if}
    {/if}
    {#if page.history && record}
      <section class="preview" aria-label="Revision history">
        {#each page.history.entries as item, i}<pre>#{page.history.offset + i + 1} · {item}</pre>{:else}<p>No changes recorded.</p>{/each}
      </section>
      {#if page.history.total > 8}<nav aria-label="History pages">
        <button disabled={saving || reviewing || !page.history.offset} onclick={() => load(page!.offset, record!.id, Math.max(0, page!.history!.offset - 8))}>Earlier</button>
        <button disabled={saving || reviewing || page.history.offset + 8 >= page.history.total} onclick={() => load(page!.offset, record!.id, page!.history!.offset + 8)}>Later</button>
      </nav>{/if}
    {:else if !reading}<pre class="preview" aria-label="Knowledge detail">{page.content ?? "Entry unavailable."}</pre>{/if}
  {/if}
{:else if problem}<button onclick={() => load()}>Reload catalog</button>{/if}

{/if}
</div>

<style>
  [role="tab"][aria-selected="true"] { color:var(--accent); background:var(--tab-on); border-inline-start:3px solid var(--accent); }
  .rule-source { overflow-wrap:anywhere; color:var(--work-meta); }
  nav[aria-label="Related records"] button { max-width:100%; overflow:hidden; text-overflow:ellipsis; white-space:nowrap; }
  [role="tablist"], form, nav { display: flex; flex-wrap: wrap; align-items: center; gap: 1ch; margin-block: .5lh; }
  input { flex: 1; min-width: 12ch; }
  textarea { max-width: 100%; padding: .3lh .7ch; border: 1px solid var(--line); color: var(--fg); background: var(--bg); font: inherit; }
  small { color: var(--work-meta); }
  .hits, .preview { max-height: 26dvh; overflow: auto; overscroll-behavior: contain; }
  .hits button { display: flex; width: 100%; text-align: start; gap: 2ch; border: 0; background: transparent; }
  .hits button[aria-current="true"] { background: var(--work-hover); }
  .hits span { min-width: 0; overflow: hidden; white-space: nowrap; text-overflow: ellipsis; }
  .preview { border-block-start: 1px dotted var(--work-rail); padding-block-start: .7lh; }
  pre { font: inherit; white-space: pre-wrap; overflow-wrap: anywhere; }
  .edit, .edit label { display: grid; } textarea { width: 100%; resize: vertical; }
</style>

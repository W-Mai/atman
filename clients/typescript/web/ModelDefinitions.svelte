<script lang="ts">
  import { onDestroy, onMount, tick, untrack } from "svelte";
  import type { Dtos } from "../src/index.ts";
  import type { ModelDefinitionsFlow } from "./host-settings.ts";
  import { changed, saveShortcut } from "./edit-guard.ts";
  import LeaveReview from "./LeaveReview.svelte";
  import Pager from "./Pager.svelte";
  import { contextLabel, groupByProvider, isDefaultModel, reasoningLabel, smartTarget } from "./model-groups.ts";

  type Section = Dtos["DefinitionSection"];
  type Row = Dtos["ModelDefinitionRow"];
  type Reasoning = Dtos["ComposerReasoning"];
  let { initial, flow, current, refreshed, testAvailable }: { testAvailable:boolean; initial:Section; flow:ModelDefinitionsFlow; current:()=>boolean; refreshed:()=>void } = $props();
  let section = $state<Section>(untrack(() => initial));
  let query = $state("");
  let page = $state.raw<Dtos["ModelDefinitionsCatalog"]>();
  let selected = $state.raw<Row>();
  let testing = $state(false);
  let tested = $state.raw<{draft: string; status: Dtos["ModelProbeStatus"]}>();
  const probeLabels = {
    accepted: "Connection accepted", failed: "Provider request failed", unavailable: "Provider unavailable",
    unsupported_reasoning: "Unsupported reasoning settings", timed_out: "Timed out after 60 seconds", cancelled: "Test cancelled",
  } satisfies Record<Dtos["ModelProbeStatus"], string>;
  let editing = $state(false);
  let review = $state<"remove" | "default">();
  let name = $state("");
  let model = $state("");
  let provider = $state("");
  let api = $state("");
  let budget = $state<number>();
  let maxTokens = $state<number>();
  let enabled = $state(true);
  let reasoning = $state<Reasoning["type"]>("provider_default");
  let effort = $state("");
  let execution = $state("");
  let tokens = $state<number>();
  let choices = $state.raw<readonly Dtos["ComposerModelChoice"][]>([]);
  let problem = $state("");
  let notice = $state("");
  let busy = $state(false);
  let folded = $state.raw<ReadonlySet<string>>(new Set());
  let smart = $state<string>();
  const groups = $derived(section === "models" && page ? groupByProvider(page.rows) : []);
  function fold(provider: string) {
    const next = new Set(folded);
    if (!next.delete(provider)) next.add(provider);
    folded = next;
  }
  /** The default model is read from the "smart" alias; a failed read only leaves the marker off. */
  async function readDefault(call: AbortController) {
    try {
      const aliases = await flow.modelDefinitions("aliases", "smart", 0, { signal: call.signal });
      if (active === call && current()) smart = smartTarget(aliases.rows);
    } catch { /* The list stays usable without the marker. */ }
  }
  let field = $state<HTMLInputElement>();
  let base: unknown;
  let leaving = $state<() => void>();
  const fields = () => ({ name, model, provider, api, budget, maxTokens, enabled, reasoning, effort, execution, tokens });
  let active: AbortController | undefined;
  let hints: AbortController | undefined;
  let typing: ReturnType<typeof setTimeout>;
  const id = $props.id();
  const singular = $derived(section === "models" ? "model" : "alias");
  const error = (e: unknown) => e instanceof Error ? e.message : "Model catalog unavailable";
  function cancel() { clearTimeout(typing); active?.abort(); active = undefined; hints?.abort(); hints = undefined; }
  onDestroy(cancel);
  onMount(() => { void load(); });

  async function load(offset = 0) {
    if (!current()) return;
    cancel(); const call = new AbortController();
    active = call; busy = true; problem = ""; editing = false; review = undefined;
    try {
      const result = await flow.modelDefinitions(section,query.trim(),offset,{signal:call.signal});
      if (active === call && current()) page = result;
      if (section === "models") await readDefault(call);
    } catch (e) { if (active === call && current()) problem = error(e); }
    finally { if (active === call) { active = undefined; busy = false; } }
  }
  function search() {
    cancel(); busy = true; page = undefined; notice = "";
    typing = setTimeout(() => void load(),150);
  }
  function tab(next:Section) {
    section = next; query = ""; notice = ""; page = undefined; void load();
  }
  async function suggest(query: string) {
    if (!flow.composer) { choices = []; return; }
    hints?.abort(); const call = new AbortController(); hints = call;
    try {
      const {result} = await flow.composer({catalog_query:query.slice(0,256)},{signal:call.signal});
      if (hints === call && current()) choices = result.catalog?.rows ?? [];
    } catch { if (hints === call) choices = []; }
  }
  function scheduleHints(value:string) {
    clearTimeout(typing); hints?.abort(); hints = undefined;
    typing = setTimeout(() => void suggest(value),150);
  }
  function edit(row?:Row) {
    if (!page || busy) return;
    editing = true; tested = undefined; review = undefined; selected = row; problem = notice = "";
    name = row?.name ?? ""; model = row?.model ?? ""; provider = row?.options?.provider ?? "";
    api = row?.options?.api ?? ""; budget = row?.options?.context_budget ?? undefined; maxTokens = row?.options?.max_tokens ?? undefined;
    enabled = row?.options?.enabled ?? true;
    const r = row?.options?.reasoning;
    reasoning = r?.type ?? "provider_default"; tokens = r?.type === "budget_tokens" ? r.tokens : undefined;
    effort = r?.type === "effort" ? r.effort : "medium";
    execution = r?.type === "effort" || r?.type === "auto" ? r.execution_mode ?? "" : "";
    base = fields(); leaving = undefined;
    choices = []; void suggest(""); void tick().then(() => field?.focus());
  }
  /** Run `then` now, or after the user decides what to do with unsaved edits. */
  export function leave(then: () => void) {
    if (editing && !review && changed(base, fields())) leaving = then; else then();
  }
  async function leaveSave() {
    const then = leaving;
    leaving = undefined;
    if (await save()) then?.();
  }
  function selection(): Reasoning {
    switch (reasoning) {
      case "auto": return {type:"auto",execution_mode:execution.trim() || null};
      case "effort": return {type:"effort",effort:effort.trim(),execution_mode:execution.trim() || null};
      case "budget_tokens": return {type:"budget_tokens",tokens:tokens ?? 0};
      default: return {type:reasoning};
    }
  }
  const probeDraft = $derived({
    original: selected?.name ?? null, provider: provider.trim(), model: model.trim() || name.trim(),
    api: api || null, max_tokens: maxTokens ?? null, reasoning: selection(),
  });
  const probeKey = $derived(JSON.stringify(probeDraft));
  async function testConnection() {
    if (!current() || busy || !testAvailable || !flow.testModelDraft || !page || !probeDraft.provider || !probeDraft.model) return;
    cancel();
    const call = new AbortController(), draft = probeKey;
    active = call; busy = testing = true; tested = undefined; problem = notice = "";
    try {
      const result = await flow.testModelDraft({...probeDraft, scope: page.scope, revision: page.revision}, {signal: call.signal});
      if (call === active && current()) tested = {draft, status: result.status};
    } catch (e) {
      if (call === active && current()) problem = error(e);
    } finally {
      if (call === active) { active = undefined; busy = testing = false; }
    }
  }
  function save(): Promise<boolean> {
    const original = selected?.name ?? null;
    if (section === "aliases") return change({kind:"save_alias",original,name:name.trim(),model:model.trim()});
    return change({kind:"save_model",original,name:name.trim(),model:model.trim(),
      options:{provider:provider.trim() || null,api:api || null,context_budget:budget ?? null,max_tokens:maxTokens ?? null,reasoning:selection(),enabled}});
  }
  async function change(edit: Dtos["ModelDefinitionChange"]): Promise<boolean> {
    if (!current() || !page || busy) return false;
    cancel(); const call = new AbortController(); active = call; busy = true; problem = notice = "";
    try {
      await flow.editModelDefinition(page.scope,page.revision,edit,{signal:call.signal});
      if (call !== active || !current()) return false;
      notice = edit.kind === "set_default" ? "Default model saved." : edit.kind.startsWith("remove_") ? "Definition removed." : "Definition saved.";
      refreshed(); await load();
      return true;
    } catch(e) { if (call === active && current()) problem = error(e); return false; }
    finally { if (call === active) { active = undefined; busy = false; } }
  }
</script>
{#if editing}
  {#if leaving}<LeaveReview what={"this " + singular} {busy} save={leaveSave} discard={() => { const then = leaving; leaving = undefined; base = fields(); then?.(); }} cancel={() => leaving = undefined}/>{/if}
  <form class="editor" use:saveShortcut onsubmit={e => {e.preventDefault();void save();}}>
    <nav><button type="button" disabled={busy} onclick={() => leave(() => void load())}>‹ {section === "models" ? "Models" : "Aliases"}</button>
      <strong>{selected?.name ?? "Add " + singular}</strong></nav>
    {#if review && selected}
      <p>{review === "default" ? "Use this model for the smart alias in this configuration?" : "Remove " + selected.name + " from this configuration?"}</p>
      <nav><button type="button" disabled={busy} onclick={() => review = undefined}>Cancel</button>
        <button type="button" disabled={busy} onclick={() => change({kind:review === "default" ? "set_default" : section === "models" ? "remove_model" : "remove_alias",name:selected!.name})}>
          {review === "default" ? "Set default" : "Confirm removal"}</button></nav>
    {:else}
      <fieldset disabled={busy}>
        <label>Name<input bind:this={field} required maxlength="1024" bind:value={name}/></label>
        <label>{section === "models" ? "API model" : "Target model"}
          <input list={id+"-models"} required={section === "aliases"} placeholder={section === "models" ? name : ""} maxlength="1024" bind:value={model} oninput={event => scheduleHints(event.currentTarget.value)}/></label>
        <datalist id={id+"-models"}>{#each choices as c}<option value={section === "aliases" ? c.key : c.model}>{c.provider}</option>{/each}</datalist>
        {#if section === "models"}
          <div class="pair"><label>Provider<input list={id+"-providers"} bind:value={provider} oninput={event => scheduleHints(event.currentTarget.value)} /></label>
            <label>API<select aria-label="API" bind:value={api}><option value="">Provider default</option><option value="chat-completions">Chat completions</option><option value="responses">Responses</option></select></label></div>
          <datalist id={id+"-providers"}>{#each [...new Set(choices.map(c=>c.provider))] as p}<option value={p}></option>{/each}</datalist>
          <div class="pair"><label>Context budget<input type="number" min="1" step="1" placeholder="32768" bind:value={budget}/></label>
            <label>Max output tokens<input type="number" min="1" step="1" bind:value={maxTokens}/></label></div>
          <label>Default reasoning<select aria-label="Default reasoning" bind:value={reasoning}>
            <option value="provider_default">Provider default</option><option value="disabled">Disabled</option><option value="auto">Auto</option>
            <option value="effort">Effort</option><option value="budget_tokens">Token budget</option></select></label>
          {#if reasoning === "effort"}<label>Effort<input required bind:value={effort} list={id+"-effort"}/></label>
            <datalist id={id+"-effort"}>{#each ["minimal","low","medium","high","xhigh","max","ultra","persistent"] as value}<option {value}></option>{/each}</datalist>{/if}
          {#if reasoning === "effort" || reasoning === "auto"}<label>Execution mode<input placeholder="Model default" bind:value={execution}/></label>{/if}
          {#if reasoning === "budget_tokens"}<label>Reasoning tokens<input type="number" min="1" step="1" required bind:value={tokens}/></label>{/if}
          <label class="switch"><input type="checkbox" bind:checked={enabled}/>Enabled</label>
        {/if}
        <nav class="editor-actions"><button class="primary">Save {singular}</button>
          {#if section === "models" && testAvailable}
            <button type="button" disabled={!probeDraft.provider || !probeDraft.model} title="Send one test prompt using this draft" onclick={testConnection}>Test connection</button>
          {/if}
          {#if selected}
            {#if section === "models" && selected.options?.enabled}<button type="button" onclick={() => review = "default"}>Use saved model as default…</button>{/if}
            <button type="button" onclick={() => review = "remove"}>Remove…</button>
          {/if}
        </nav>
      </fieldset>
    {/if}
  </form>
{:else}
  <nav class="tabs" aria-label="Model catalog section"><button class="tab" aria-pressed={section === "models"} onclick={() => tab("models")}>Models</button>
    <button class="tab" aria-pressed={section === "aliases"} onclick={() => tab("aliases")}>Aliases</button></nav>
  <form class="bar" onsubmit={e => {e.preventDefault(); void load();}}>
    <input aria-label="Filter definitions" bind:value={query} oninput={search} placeholder="Filter by name, model or provider…" maxlength="256"/>
    <button disabled={busy}>Refresh</button><button type="button" class="primary" disabled={busy || !page} onclick={() => edit()}>Add {singular}</button>
  </form>
  {#if page}
    {#if section === "models"}
      <p class="legend"><span class="mark">◇</span> default model · <span class="state-ok">●</span> on · <span class="faint">○</span> off</p>
      <div class="groups" aria-label="Models by provider">
        {#each groups as group (group.provider)}
          {@const open = !folded.has(group.provider)}
          <section>
            <button type="button" class="group-head" aria-expanded={open} disabled={busy} onclick={() => fold(group.provider)}>
              <span class="fold">{open ? "−" : "+"}</span><strong>{group.provider}</strong><span class="count">{group.rows.length}</span>
            </button>
            {#if open}{#each group.rows as row (row.name)}
              <button type="button" class="record" disabled={busy} onclick={() => edit(row)}>
                <span class="line"><span class="mark" aria-label={isDefaultModel(row, smart) ? "Default model" : undefined}>{isDefaultModel(row, smart) ? "◇" : " "}</span><strong>{row.name}</strong>
                  <span class={row.options?.enabled === false ? "faint" : "state-ok"}>{row.options?.enabled === false ? "○ off" : "● on"}</span></span>
                <small>{row.model || row.name}{row.options?.context_budget ? " · ctx " + contextLabel(row.options.context_budget) : ""}{reasoningLabel(row.options?.reasoning) ? " · " + reasoningLabel(row.options?.reasoning) : ""}</small>
              </button>
            {/each}{/if}
          </section>
        {:else}<p>No matching models.</p>{/each}
      </div>
    {:else}
      <div class="groups" aria-label="Definitions">{#each page.rows as row (row.name)}
        <button type="button" class="record" disabled={busy} onclick={() => edit(row)}>
          <span class="line"><strong>{row.name}</strong></span><small>→ {row.model || row.name}</small>
        </button>
        {:else}<p>No matching aliases.</p>{/each}</div>
    {/if}
    <Pager offset={page.offset} count={page.rows.length} total={page.total} size={48} {busy} label="Definition pages" move={offset => void load(offset)}/>
    {#if section === "models" && page.total > page.rows.length}<p class="legend">Groups cover this page of {page.total} models.</p>{/if}
  {/if}
{/if}
{#if editing && !review && tested?.draft === probeKey}
  <p role="status">{probeLabels[tested.status]} · {probeDraft.provider} / {probeDraft.model}</p>
{/if}
{#if busy}<p role="status"><span class="loading-mark" aria-hidden="true"></span>{testing ? "Testing connection…" : editing ? "Saving…" : "Loading definitions…"}</p>{/if}
{#if problem}<p role="alert">{problem}</p>{/if}{#if notice}<p role="status">{notice}</p>{/if}
<style>
  nav, .bar, .pair, .switch { display:flex; flex-wrap:wrap; align-items:center; gap:1ch; margin-block:.35lh; }
  .bar input, .pair label { flex:1; min-width:8ch; }
  fieldset { border:0; padding:0; min-width:0; display:grid; gap:.4lh; }
  label:not(.switch) { display:grid; gap:.15lh; }
  input, select { min-width:0; font:inherit; color:var(--fg); background-color:var(--bg); }
  .groups { display:grid; gap:4px; }
  .group-head { display:flex; align-items:center; gap:1ch; width:100%; text-align:start; background:var(--band); min-block-size:var(--row-h); }
  .group-head .count, .fold { color:var(--muted); }
  .group-head .count { margin-inline-start:auto; }
  .record { display:grid; gap:2px; align-content:center; width:100%; min-block-size:56px; padding:0 2ch; text-align:start; background:var(--surface); }
  .record .line { display:flex; gap:1ch; align-items:baseline; }
  .record .line strong { flex:1; min-inline-size:0; overflow:hidden; text-overflow:ellipsis; white-space:nowrap; }
  .mark { color:var(--accent); inline-size:1ch; }
  .faint, .legend { color:var(--muted); }
  .legend { margin:0; font-size:var(--fs-xs); }
  small { color:var(--work-meta); overflow-wrap:anywhere; }
  [role=alert] { color:var(--danger); }
</style>

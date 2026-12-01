<script lang="ts">
  import { onDestroy, onMount, tick } from "svelte";
  import type { Dtos, FlowClient } from "../src/index.ts";
  type Row = Dtos["ProviderRow"];
  let { flow, current, refreshed }: { flow: FlowClient; current: () => boolean; refreshed: () => void } = $props();
  let page = $state.raw<Dtos["ProviderPage"]>();
  let selected = $state.raw<Row>();
  let view = $state<"list" | "details" | "edit">("list");
  let review = $state<"remove" | "discard">();
  let discard: (() => void) | undefined;
  let dirty = $state(false);
  let query = $state("");
  let name = $state(""), kind = $state(""), endpoint = $state(""), api = $state(""), format = $state("");
  let keyMode = $state<"keep" | "replace" | "clear">("keep"), key = $state(""), variable = $state("");
  let replaceEndpoint = $state(false), enabled = $state(true);
  let maxTokens = $state<number>(), maxTools = $state<number>();
  let busy = $state(false), problem = $state(""), notice = $state("");
  let filter = $state<HTMLInputElement>(), nameField = $state<HTMLInputElement>(), detail = $state<HTMLElement>();
  let list = $state<HTMLDivElement>();
  let selectedIndex = 0;
  let active: AbortController | undefined;
  let timer: ReturnType<typeof setTimeout>;
  const source = { config:"Configuration", sign_in:"Sign-in", environment:"Environment" };
  const openai = $derived(kind === "openai" || kind === "openai-compat");
  function cancel() { clearTimeout(timer); active?.abort(); active = undefined; }
  onDestroy(cancel);
  onMount(() => { void load(); filter?.focus(); });

  async function load(offset = 0) {
    if (!current()) return;
    cancel();
    const call = new AbortController(); active = call; busy = true; problem = "";
    try {
      const result = await flow.providers(query.trim(),offset,{signal:call.signal});
      if (active === call && current()) page = result;
    } catch (e) {
      if (active === call && current()) problem = e instanceof Error ? e.message : "Cannot read providers";
    } finally { if (active === call) { active = undefined; busy = false; } }
  }
  function search() {
    cancel(); page = undefined; notice = problem = ""; busy = true;
    timer = setTimeout(() => void load(),150);
  }
  function showList() {
    key = ""; selected = undefined; view = "list"; review = undefined; dirty = false; problem = "";
    void tick().then(() => (list?.querySelectorAll("button")[selectedIndex] ?? filter)?.focus());
  }
  function showDetails(row: Row, index: number) {
    selected = row; selectedIndex = index; view = "details"; review = undefined; problem = notice = "";
    void tick().then(() => detail?.focus());
  }
  function edit(row?: Row) {
    selected = row; const o = row?.options;
    name = row?.name ?? ""; kind = row?.kind ?? "openai-compat";
    endpoint = o?.base_url ?? ""; replaceEndpoint = false;
    api = o?.api ?? ""; format = o?.reasoning_format ?? ""; enabled = o?.enabled ?? true;
    keyMode = o?.has_key ? "keep" : "replace"; key = ""; variable = o?.api_key_env ?? "";
    maxTokens = o?.max_tokens ?? undefined; maxTools = o?.max_tools ?? undefined;
    review = undefined; dirty = false; problem = notice = ""; view = "edit";
    void tick().then(() => nameField?.focus());
  }
  function preset(value: string) {
    const p = page?.presets.find(p => p.name === value);
    if (!p) return;
    name = p.name; kind = p.kind; endpoint = p.base_url; api = kind === "openai" ? "responses" : "chat-completions"; dirty = true;
  }
  export function leave(then: () => void) {
    if (busy && view !== "list") return;
    if (view === "edit" && dirty) { review = "discard"; discard = then; } else then();
  }
  function back() {
    leave(() => {
      key = ""; dirty = false;
      if (view === "edit" && selected) showDetails(selected,selectedIndex); else showList();
    });
  }
  function save() {
    const secret = keyMode === "keep" ? null : keyMode === "clear" ? "" : key;
    void change({kind:"save",create:!selected,provider_type:kind,enabled,api_key:secret,api_key_env:variable.trim() || null,
      base_url:selected?.options?.endpoint_hidden && !replaceEndpoint ? null : endpoint.trim(),
      api:openai && api ? api : null, reasoning_format:openai ? format || null : selected?.options?.reasoning_format ?? null,
      max_tokens:maxTokens ?? null,max_tools:maxTools ?? null});
  }
  async function change(change: Dtos["ProviderChange"]) {
    if (!page || busy || !current()) return;
    const registration = change.kind === "remove" ? selected!.name : name.trim();
    const call = new AbortController(); active = call; busy = true; problem = notice = "";
    try {
      await flow.editProvider(page.scope,page.revision,registration,change,{signal:call.signal});
      if (active !== call || !current()) return;
      showList(); notice = change.kind === "remove" ? "Removed " + registration : "Saved " + registration;
      refreshed(); await load(change.kind === "remove" && page.rows.length === 1 ? Math.max(0,page.offset-48) : page.offset);
    } catch (e) {
      if (active === call && current()) problem = e instanceof Error ? e.message : "Cannot update provider";
    } finally { if (active === call) { active = undefined; busy = false; } }
  }
  function navigate(event: KeyboardEvent) {
    if (event.isComposing || event.altKey || event.ctrlKey || event.metaKey || !list) return;
    if (!["ArrowDown","ArrowUp","Home","End"].includes(event.key)) return;
    if (event.target === filter && event.key !== "ArrowDown") return;
    const buttons = [...list.querySelectorAll("button")];
    const i = buttons.indexOf(document.activeElement as HTMLButtonElement);
    const next = event.key === "Home" ? 0 : event.key === "End" ? buttons.length - 1 : i + (event.key === "ArrowUp" ? -1 : 1);
    if (buttons.length) { event.preventDefault(); buttons[Math.max(0,Math.min(buttons.length-1,next))]?.focus(); }
  }
</script>

{#if review === "discard"}
  <p>Discard unsaved provider changes?</p>
  <nav><button onclick={() => { review = undefined; discard = undefined; }}>Keep editing</button>
    <button onclick={() => { const done = discard; discard = undefined; review = undefined; dirty = false; key = ""; done?.(); }}>Discard changes</button></nav>
{:else if view === "list"}
  <form class="bar" onsubmit={e => { e.preventDefault(); void load(); }}>
    <input bind:this={filter} aria-label="Filter providers" bind:value={query} oninput={search} onkeydown={navigate} maxlength="256" placeholder="Filter providers…"/>
    <button disabled={busy}>Refresh</button><button type="button" disabled={busy || !page} onclick={() => edit()}>Add provider</button>
  </form>
  {#if page}
    <div class="rows" bind:this={list} role="group" aria-label="Providers">
      {#each page.rows as row, i}
        <button disabled={busy} onkeydown={navigate} onclick={() => showDetails(row,i)}><strong>{row.name}</strong><span>{source[row.source]} · {row.status}</span></button>
      {:else}<p>No matching providers.</p>{/each}
    </div>
    {#if page.total > 48 || page.offset}
      <nav><button disabled={busy || !page.offset} onclick={() => load(Math.max(0,page!.offset-48))}>Previous</button>
        <span>{Math.min(page.total,page.offset+1)}–{page.offset+page.rows.length} / {page.total}</span>
        <button disabled={busy || page.offset+48 >= page.total} onclick={() => load(page!.offset+48)}>Next</button></nav>
    {/if}
  {/if}
{:else if view === "details" && selected}
  <nav><button disabled={busy} onclick={back}>‹ Providers</button><strong tabindex="-1" bind:this={detail}>{selected.name}</strong></nav>
  <dl><dt>Source</dt><dd>{source[selected.source]}</dd><dt>Type</dt><dd>{selected.kind}</dd><dt>Status</dt><dd>{selected.status}</dd>
    {#if selected.models != null}<dt>Models</dt><dd>{selected.models}</dd>{/if}
    {#if selected.options}
      <dt>Endpoint</dt><dd>{selected.options.endpoint_hidden ? "Saved custom endpoint" : selected.options.base_url || "Provider default"}</dd>
      <dt>Credential</dt><dd>{[selected.options.api_key_env, selected.options.has_key ? "Saved API key" : null].filter(Boolean).join(" · ") || "Provider default"}</dd>
    {/if}
  </dl>
  {#if selected.options}
    {#if review === "remove"}
      <p>Remove {selected.name} from this configuration?</p>
      <nav><button disabled={busy} onclick={() => review = undefined}>Cancel</button><button disabled={busy} onclick={() => change({kind:"remove"})}>Confirm removal</button></nav>
    {:else}
      <nav><button onclick={() => edit(selected)}>Edit provider</button><button onclick={() => review = "remove"}>Remove…</button></nav>
    {/if}
  {/if}
{:else if view === "edit"}
  <nav><button disabled={busy} onclick={back}>‹ {selected?.name ?? "Providers"}</button><strong>{selected ? "Edit provider" : "Add provider"}</strong></nav>
  <form class="editor" oninput={() => dirty = true} onchange={() => dirty = true} onsubmit={e => { e.preventDefault(); save(); }}>
    <fieldset disabled={busy}>
      {#if !selected}<label>Preset<select onchange={e => preset(e.currentTarget.value)}><option value="">Custom</option>{#each page?.presets ?? [] as p}<option value={p.name}>{p.name}</option>{/each}</select></label>{/if}
      <div class="pair"><label>Name<input required maxlength="1024" readonly={!!selected} bind:this={nameField} bind:value={name}/></label>
        <label>Provider type<select bind:value={kind}>{#each page?.types ?? [] as t}<option value={t}>{t}</option>{/each}</select></label></div>
      {#if selected?.options?.endpoint_hidden}<label class="switch"><input type="checkbox" bind:checked={replaceEndpoint}/>Replace saved custom endpoint</label>{/if}
      {#if !selected?.options?.endpoint_hidden || replaceEndpoint}
        <label>Base URL<input type="url" placeholder="Provider default" bind:value={endpoint}/></label>{/if}
      {#if selected?.options?.has_key}<label>Saved API key<select bind:value={keyMode} onchange={() => key = ""}>
        <option value="keep">Keep saved key</option><option value="replace">Replace key</option><option value="clear">Clear key</option></select></label>{/if}
      {#if keyMode === "replace"}<label>API key<input type="password" autocomplete="new-password" bind:value={key} required={!!selected?.options?.has_key}/></label>{/if}
      <label>API key environment variable<input bind:value={variable} spellcheck="false" placeholder="Provider default"/></label>
      {#if openai}
        <div class="pair"><label>API<select bind:value={api}><option value="">Provider default</option><option value="chat-completions">Chat completions</option><option value="responses">Responses</option></select></label>
          <label>Reasoning format<select bind:value={format}><option value="">Provider default</option><option value="reasoning-effort">Reasoning effort</option><option value="thinking-toggle">Thinking toggle</option></select></label></div>
      {/if}
      <div class="pair"><label>Max output tokens<input type="number" min="1" step="1" bind:value={maxTokens}/></label>
        <label>Max tools<input type="number" min="0" step="1" bind:value={maxTools}/></label></div>
      <label class="switch"><input type="checkbox" bind:checked={enabled}/>Enabled</label>
      <nav><button>Save provider</button></nav>
    </fieldset>
  </form>
{/if}
{#if busy}<p role="status"><span class="loading-mark" aria-hidden="true"></span>{view === "list" ? "Loading providers…" : "Saving…"}</p>{/if}
{#if problem}<p role="alert">{problem}</p>{/if}{#if notice}<p role="status">{notice}</p>{/if}

<style>
  nav, .bar, .pair, .switch { display:flex; flex-wrap:wrap; align-items:center; gap:1ch; margin-block:.35lh; }
  .bar input, .pair label { flex:1; min-width:10ch; }
  fieldset { border:0; padding:0; min-width:0; display:grid; gap:.4lh; }
  label:not(.switch) { display:grid; gap:.15lh; }
  input, select { min-width:0; font:inherit; color:var(--fg); background:var(--bg); }
  .rows { max-height:42dvh; overflow:auto; }
  .rows button { display:flex; flex-wrap:wrap; gap:1ch; justify-content:space-between; text-align:start; width:100%; border:0; padding:.35lh 1ch; }
  .rows span, dt { color:var(--work-meta); }
  dl { display:grid; grid-template-columns:max-content 1fr; gap:.3lh 2ch; }
  dd { margin:0; overflow-wrap:anywhere; }
  [role=alert] { color:var(--danger); }
</style>

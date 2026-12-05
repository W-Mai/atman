<script lang="ts">
  import { onDestroy, onMount, tick } from "svelte";
  import type { Dtos, FlowClient } from "../src/index.ts";
  import { changed, saveShortcut } from "./edit-guard.ts";
  import LeaveReview from "./LeaveReview.svelte";

  let { flow, current }: { flow: FlowClient; current: () => boolean } = $props();
  type Row = Dtos["McpConfigRow"];
  let page = $state.raw<Dtos["McpConfigPage"]>();
  let query = $state("");
  let row = $state.raw<Row>();
  let editing = $state(false);
  let removing = $state(false);
  let name = $state("");
  let transport = $state<Row["transport"]>("stdio");
  let endpoint = $state("");
  let args = $state("[]");
  let tier = $state(3);
  let timeout = $state(30000);
  let enabled = $state(true);
  let connection = $state(false);
  let retainSecrets = $state(false);
  let replaceEnv = $state(false);
  let replaceHeaders = $state(false);
  let replaceToken = $state(false);
  let env = $state("{}");
  let headers = $state("{}");
  let token = $state("");
  let busy = $state(false);
  let error = $state("");
  let notice = $state("");
  let originalScope = "";
  let snapshot: unknown;
  let leaving = $state<() => void>();
  const fields = () => ({ name, transport, endpoint, args, tier, timeout, enabled, connection, retainSecrets,
    replaceEnv, replaceHeaders, replaceToken, env, headers, token });
  let nameInput = $state<HTMLInputElement>();
  let active: AbortController | undefined;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const secrets = $derived(row && (row.env_count || row.header_count || row.has_token));
  function cancelRead() { clearTimeout(timer); active?.abort(); active = undefined; }
  onDestroy(cancelRead);
  onMount(() => { void load(); });

  async function load(offset = 0) {
    if (!current()) return;
    cancelRead();
    const call = new AbortController();
    active = call; busy = true; error = "";
    try {
      const result = await flow.mcpConfig(query.trim(), offset, {signal:call.signal});
      if (active === call && current()) page = result;
    } catch (e) { if (active === call && current()) error = message(e); }
    finally { if (active === call) { active = undefined; busy = false; } }
  }
  function search() {
    cancelRead(); page = undefined; busy = true; notice = "";
    timer = setTimeout(() => void load(), 150);
  }
  function open(selected?: Row) {
    if (!page || busy) return;
    originalScope = page.scope;
    row = selected; editing = true; removing = false; error = notice = "";
    name = selected?.name ?? ""; enabled = !selected?.disabled;
    tier = selected?.tier ?? 3; timeout = selected?.timeout_ms ?? 30000;
    transport = selected?.transport ?? "stdio"; connection = !selected; endpoint = ""; args = "[]";
    replaceEnv = replaceHeaders = replaceToken = retainSecrets = false;
    env = headers = "{}"; token = "";
    snapshot = fields(); leaving = undefined;
    void tick().then(() => nameInput?.focus());
  }
  /** Run `then` now, or after the user decides what to do with unsaved edits. */
  export function leave(then: () => void) {
    if (editing && !removing && changed(snapshot, fields())) leaving = then; else then();
  }
  async function leaveSave() {
    const then = leaving;
    leaving = undefined;
    if (await save()) then?.();
  }
  function message(e: unknown) { return e instanceof Error ? e.message : "MCP settings unavailable"; }
  function dictionary(text: string, label: string): Record<string,string> {
    let value: unknown;
    try { value = JSON.parse(text); } catch { /* Report only the field, never the pasted values. */ }
    if (!value || typeof value !== "object" || Array.isArray(value) || Object.values(value).some(v => typeof v !== "string")) {
      throw new Error(label + " requires a JSON object of string values.");
    }
    return value as Record<string,string>;
  }
  function destination(): Dtos["McpDestination"] | null {
    if (!connection) return null;
    if (transport !== "stdio") return {kind:transport, url:endpoint};
    let values: unknown;
    try { values = JSON.parse(args); } catch { /* Report the field below. */ }
    if (!Array.isArray(values) || values.some(v => typeof v !== "string")) throw new Error("Arguments must be a JSON array of strings.");
    return {kind:"stdio", command:endpoint, args:values};
  }
  function save(): Promise<boolean> {
    try {
      return apply({kind:"save", name:name.trim(), tier, timeout_ms:timeout, disabled:!enabled,
        destination:destination(), keep_credentials:!!row && retainSecrets,
        env:replaceEnv ? dictionary(env, "Environment") : null,
        headers:replaceHeaders ? dictionary(headers, "Headers") : null, token:replaceToken ? token : null});
    } catch (e) { error = message(e); return Promise.resolve(false); }
  }
  async function apply(change: Dtos["McpConfigChange"]): Promise<boolean> {
    if (!current() || !page || busy) return false;
    cancelRead();
    const call = new AbortController();
    active = call; busy = true; error = "";
    try {
      await flow.editMcpConfig(originalScope, row?.name ?? name.trim(), row?.revision ?? null, change, {signal:call.signal});
      if (active !== call || !current()) return false;
      editing = removing = false; token = env = headers = endpoint = args = ""; row = undefined;
      notice = change.kind === "remove" ? "Registration removed." : "Registration saved.";
      await load();
      return true;
    } catch (e) { if (active === call && current()) error = message(e); return false; }
    finally { if (active === call) { active = undefined; busy = false; } }
  }
  async function testSaved() {
    if (!current() || !row || busy) return;
    cancelRead();
    const call = new AbortController();
    active = call; busy = true; error = notice = "";
    try {
      const receipt = await flow.testMcp(originalScope, row.name, row.revision, {signal:call.signal});
      if (active === call && current()) notice = "Connected · " + receipt.tools + " tools";
    } catch (e) { if (active === call && current()) error = message(e); }
    finally { if (active === call) { active = undefined; busy = false; } }
  }
  function back() {
    editing = removing = false; env = headers = token = endpoint = args = ""; row = undefined;
    void load();
  }
</script>

{#if editing}
  {#if leaving}<LeaveReview what="this registration" {busy} save={leaveSave} discard={() => { const then = leaving; leaving = undefined; snapshot = fields(); then?.(); }} cancel={() => leaving = undefined}/>{/if}
  <form class="editor" use:saveShortcut onsubmit={e => { e.preventDefault(); void save(); }}>
    <nav><button type="button" disabled={busy} onclick={() => leave(back)}>‹ Registrations</button>
      <strong>{row ? row.name : "Add MCP server"}</strong>
    </nav>
    {#if removing && row}
      <p>{row.json && row.toml ? "Remove the JSON override and restore the config.toml registration?" : "Remove this server from the configuration?"}</p>
      <nav><button type="button" disabled={busy} onclick={() => removing = false}>Cancel</button>
        <button type="button" disabled={busy} onclick={() => apply({kind:"remove"})}>Confirm removal</button></nav>
    {:else}
      <fieldset disabled={busy}>
        <label>Name<input bind:this={nameInput} required maxlength="1024" bind:value={name}/></label>
        {#if row}<small>{row.transport} · {row.destination} · {row.arg_count} arguments · {row.json ? "mcp_servers.json" : "config.toml"}</small>
          <label class="switch"><input type="checkbox" bind:checked={connection}/>Replace connection</label>
        {/if}
        {#if connection}
          <label>Transport<select aria-label="Transport" bind:value={transport}><option value="stdio">stdio</option><option value="http">HTTP</option><option value="sse">SSE</option></select></label>
          <label>{transport === "stdio" ? "Executable" : "Server URL"}<input required type={transport === "stdio" ? "text" : "url"} bind:value={endpoint} autocomplete="off"/></label>
          {#if transport === "stdio"}<label>Arguments (JSON array)<textarea rows="2" bind:value={args} spellcheck="false"></textarea></label>{/if}
          {#if secrets}<label class="switch"><input type="checkbox" bind:checked={retainSecrets}/>Use the saved credentials with this connection</label>{/if}
        {/if}
        <div class="pair"><label>Approval tier<select aria-label="Approval tier" bind:value={tier}>{#each [0,1,2,3,4] as n}<option value={n}>{n}</option>{/each}</select></label>
          <label>Timeout (ms)<input type="number" min="1" step="1" required bind:value={timeout}/></label></div>
        <label class="switch"><input type="checkbox" bind:checked={enabled}/>Enabled</label>
        <details><summary>Environment and credentials</summary>
          <label class="switch"><input type="checkbox" bind:checked={replaceEnv}/>Replace environment ({row?.env_count ?? 0})</label>
          {#if replaceEnv}<label>Environment (JSON object)<textarea spellcheck="false" bind:value={env}></textarea></label>{/if}
          <label class="switch"><input type="checkbox" bind:checked={replaceHeaders}/>Replace HTTP headers ({row?.header_count ?? 0})</label>
          {#if replaceHeaders}<label>HTTP headers (JSON object)<textarea spellcheck="false" bind:value={headers}></textarea></label>{/if}
          <label class="switch"><input type="checkbox" bind:checked={replaceToken}/>{row?.has_token ? "Replace saved bearer token" : "Set bearer token"}</label>
          {#if replaceToken}<label>Bearer token<input type="password" autocomplete="new-password" bind:value={token} placeholder="Empty clears the stored token"/></label>{/if}
        </details>
        <nav>
          <button type="submit">Save registration</button>
          {#if row}<button type="button" onclick={testSaved}>Test saved connection</button><button type="button" onclick={() => apply({kind:"set_enabled",enabled:row!.disabled})}>{row.disabled ? "Enable" : "Disable"}</button>
            <button type="button" onclick={() => {removing = true; error = "";}}>Remove…</button>{/if}
        </nav>
      </fieldset>
    {/if}
  </form>
{:else}
  <form class="bar" onsubmit={e => {e.preventDefault(); void load();}}>
    <input aria-label="Find MCP registrations" placeholder="Filter registrations…" maxlength="256" bind:value={query} oninput={search}/>
    <button disabled={busy}>Refresh</button><button type="button" disabled={!page || busy} onclick={() => open()}>Add server</button>
  </form>
  <p><small>Changes apply to Sessions using this configuration. Use Reload servers in the live catalog to reconnect this Flow.</small></p>
  {#if page}<div class="rows">
    {#each page.rows as item}<button disabled={busy} onclick={() => open(item)}><strong>{item.name}</strong><small>{item.transport} · {item.disabled ? "Disabled" : "Enabled"} · {item.destination}</small></button>
    {:else}<p>No matching registrations.</p>{/each}
  </div>
    {#if page.total > 48 || page.offset}<nav aria-label="Registration pages">
      <button disabled={busy || !page.offset} onclick={() => load(Math.max(0,page!.offset-48))}>Previous</button>
      <span>{Math.min(page.total,page.offset+1)}–{page.offset+page.rows.length} / {page.total}</span>
      <button disabled={busy || page.offset+48 >= page.total} onclick={() => load(page!.offset+48)}>Next</button>
    </nav>{/if}
  {/if}
{/if}
{#if busy}<p role="status"><span class="loading-mark" aria-hidden="true"></span>{editing ? "Working…" : "Reading configuration…"}</p>{/if}
{#if notice}<p role="status">{notice}</p>{/if}
{#if error}<p role="alert">{error}</p>{/if}
<style>
  .bar, nav, .pair, .switch { display: flex; align-items: center; flex-wrap: wrap; gap: 1ch; }
  .bar input, .pair label { flex: 1; min-width: 8ch; }
  fieldset { border: 0; padding: 0; min-width: 0; }
  .editor, fieldset, details[open] { display: grid; gap: .45lh; }
  label:not(.switch) { display: grid; gap: .15lh; min-width: 0; }
  input, select, textarea { min-width: 0; font: inherit; color: var(--fg); background: var(--bg); }
  textarea { resize: vertical; }
  small, summary { color: var(--work-meta); } summary { cursor: pointer; }
  .rows { overflow: auto; max-height: 42dvh; }
  .rows button { display: grid; width: 100%; padding: .35lh 1ch; text-align: start; border: 0; overflow-wrap: anywhere; }
  [role=alert] { color: var(--danger); }
</style>

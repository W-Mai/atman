<script lang="ts">
  import { onMount, onDestroy } from "svelte";
  import type { Dtos, FlowClient } from "../src/index.ts";

  import McpSettings from "./McpSettings.svelte";
  import { safeText } from "./tool-safe.ts";
  import { parameterRows } from "./mcp-params.ts";
  let configuring = $state(false);
  let settings = $state<McpSettings>();
  /** Closing the window or switching tab asks first when the configuration form has unsaved edits. */
  export function leave(then: () => void) {
    if (configuring && settings) settings.leave(then); else then();
  }
  let { flow, current, management }: { flow: FlowClient; current: () => boolean; management: boolean } = $props();
  let server = $state<string>();
  let listing = $state<Dtos["McpListing"]>("tools");
  let query = $state("");
  let page = $state.raw<Dtos["McpBrowsePage"]>();
  let busy = $state(false);
  let problem = $state("");
  let notice = $state("");
  let offset = 0;
  let read: AbortController | undefined;
  let typing: ReturnType<typeof setTimeout> | undefined;
  const labels = { tools: "Tools", resources: "Resources", prompts: "Prompts" } as const;

  function cancel() {
    clearTimeout(typing);
    read?.abort(); read = undefined; busy = false;
  }
  onDestroy(cancel);
  onMount(() => { void load(); });

  async function load(reload = false) {
    if (!current()) return;
    cancel();
    const controller = new AbortController();
    read = controller; busy = true; problem = ""; notice = "";
    try {
      if (reload) {
        await flow.reloadMcp({ signal: controller.signal });
        if (read !== controller || !current()) return;
        notice = "Reload requested.";
      }
      const reply = await flow.browseMcp({ offset, query, target: server === undefined ? { kind: "servers" }
        : { kind: "entries", server, listing } }, { signal: controller.signal });
      if (read === controller && current()) page = reply;
    } catch (e) {
      if (read === controller && current()) problem = e instanceof Error ? e.message : "MCP catalog unavailable";
    } finally {
      if (read === controller) { read = undefined; busy = false; }
    }
  }
  function select(name?: string, section: Dtos["McpListing"] = "tools") {
    server = name; listing = section; query = ""; offset = 0; page = undefined;
    void load();
  }
  function search() {
    cancel(); page = undefined; offset = 0;
    typing = setTimeout(() => void load(), 160);
  }
  function move(by: number) { offset = Math.max(0, offset + by); void load(); }
</script>
{#if management}
  <nav aria-label="MCP views">
    <button aria-pressed={!configuring} onclick={() => { if (configuring) leave(() => { configuring = false; select(); }); }}>Live catalog</button>
    <button aria-pressed={configuring} onclick={() => { cancel(); configuring = true; }}>Configuration</button>
  </nav>
{/if}
{#if configuring}
  <McpSettings bind:this={settings} {flow} {current}/>
{:else}
{#if server !== undefined}
  <nav aria-label="MCP server catalog">
    <button type="button" onclick={() => select()}>‹ Servers</button><strong>{server}</strong>
  </nav>
  <nav aria-label="Server entries">
    {#each Object.entries(labels) as [key,label]}
      <button aria-pressed={listing === key} onclick={() => select(server, key as Dtos["McpListing"])}>{label}</button>
    {/each}
  </nav>
{/if}
<form onsubmit={event => { event.preventDefault(); void load(); }}>
  <input aria-label={server === undefined ? "Filter MCP servers" : "Filter server entries"} placeholder="Filter…" maxlength="256" bind:value={query} oninput={search}/>
  <button disabled={busy}>Refresh</button>
  {#if server === undefined}<button type="button" disabled={busy} title="Reconnect configured MCP servers" onclick={() => void load(true)}>Reload servers</button>{/if}
</form>
{#if busy}<p role="status"><span class="loading-mark"></span> Loading…</p>{/if}
{#if problem}<p class="dialog-error" role="alert">{problem}</p>{/if}
{#if notice}<p role="status">{notice}</p>{/if}
{#if page?.rows.kind === "servers"}
  <div class="rows" aria-label="MCP server list">
    {#each page.rows.servers as item}
      <button disabled={item.state !== "connected" || item.name.truncated} onclick={() => select(item.name.text)}>
        <strong>{item.name.text}</strong><small>{item.transport} · {item.state}{item.tool_count == null ? "" : " · " + item.tool_count + " tools"}</small>
        {#if item.message}<small class="reason" title="Why this server is not connected">{safeText(item.message.text)}{item.message.truncated ? "…" : ""}</small>{/if}
      </button>
    {:else}<p>No matching servers.</p>{/each}
  </div>
{:else if page?.rows.kind === "entries"}
  <div class="rows" aria-label={labels[listing]}>
    {#each page.rows.entries as item}
      {@const params = parameterRows(item.input_schema)}
      <article>
        <strong>{item.name}{#if item.read_only} <small class="hint" title="The server says this tool only reads">[read-only]</small>{/if}{#if item.destructive} <small class="hint destructive" title="The server says this tool can destroy data">[destructive]</small>{/if}</strong>
        {#if item.detail}<small>{item.detail}</small>{/if}{#if item.description}<p>{item.description}</p>{/if}
        {#if params.length}
          <details class="params">
            <summary>Parameters <small>{params.length}</small></summary>
            <table aria-label="Parameters of {item.name}">
              <thead><tr><th scope="col">name</th><th scope="col">type</th><th scope="col">req</th><th scope="col">note</th></tr></thead>
              <tbody>
                {#each params as row}
                  <tr><th scope="row">{row.name}</th><td>{row.type}</td><td title={row.required ? "required" : "optional"}>{row.required ? "[x]" : "[ ]"}</td><td>{row.note}</td></tr>
                {/each}
              </tbody>
            </table>
          </details>
        {/if}
      </article>
    {:else}<p>No matching {listing}.</p>{/each}
  </div>
{/if}
{#if page && (page.total > 48 || page.offset > 0)}
  <nav aria-label="MCP pages">
    <button disabled={busy || !page.offset} onclick={() => move(-48)}>Previous</button>
    <small>{Math.min(page.total, page.offset + 1)}–{Math.min(page.total, page.offset + 48)} / {page.total}</small>
    <button disabled={busy || page.offset + 48 >= page.total} onclick={() => move(48)}>Next</button>
  </nav>
{/if}
{/if}
<style>
  nav, form { display: flex; align-items: center; flex-wrap: wrap; gap: .5ch; margin-block: .4lh; }
  input { flex: 1; min-width: 8ch; }
  .rows { max-height: 45dvh; overflow: auto; }
  .rows button, article { width: 100%; display: grid; text-align: start; border: 0; padding: .35lh 1ch; overflow-wrap: anywhere; }
  small { color: var(--work-meta); }
  small.reason { color: var(--danger); }
  small.hint { color: var(--faint); }
  small.hint.destructive { color: var(--danger); }
  .params table { border-collapse: collapse; inline-size: 100%; font-size: var(--fs-xs); }
  .params th, .params td { text-align: start; padding: 0 1ch; font-weight: normal; vertical-align: baseline; }
  .params thead th { color: var(--faint); }
  .params tbody th { color: var(--fg); overflow-wrap: anywhere; }
  .params td { overflow-wrap: anywhere; }
  button[aria-pressed="true"] { color: var(--accent); background: var(--tab-on); border-inline-start: 2px solid var(--accent); }
</style>

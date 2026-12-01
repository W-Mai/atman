<script lang="ts">
  import { onMount } from "svelte";
  import type { Dtos, FlowClient } from "../src/index.ts";
  let {flow, head, current}: {flow: FlowClient; head: Dtos["HistoryHead"]; current: () => boolean} = $props();
  let receipt = $state.raw<Dtos["FlowSuggestionResponse"]>();
  const outcome = $derived(receipt?.outcome);
  let busy = $state(false);
  let problem = $state("");
  let pending: AbortController | undefined;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const labels = {
    idle:"", generating:"Examining recent Flow messages…", installing:"Installing the reviewed command…",
    none_found:"No reusable pattern in recent Flow messages.", expired:"This proposal expired.", discarded:"Suggestion discarded.",
    failed:"The suggestion could not be completed. Check the suggestion model, configuration and source Flow.",
  };
  async function operate(action: Dtos["FlowSuggestionAction"], generateIfIdle = false) {
    if (pending) return;
    clearTimeout(timer);
    if (!current()) {problem = "The source Flow changed. Reopen the panel."; return;}
    const request = pending = new AbortController();
    busy = true; problem = "";
    try {
      const result = await flow.suggestion(head, action, {signal:request.signal});
      if (request.signal.aborted) return;
      if (!current()) {problem = "The source Flow changed. Reopen the panel."; return;}
      receipt = result;
      if (generateIfIdle && result.outcome.state === "idle") {
        timer = setTimeout(() => void generate(), 0);
      } else if (result.outcome.state === "generating" || result.outcome.state === "installing") {
        timer = setTimeout(() => void operate({kind:"inspect"}), 500);
      } else if (result.outcome.state === "review") {
        timer = setTimeout(() => void operate({kind:"inspect"}), result.outcome.remaining_ms + 10);
      }
    } catch (error) {
      if (!request.signal.aborted) problem = error instanceof Error ? error.message : "Could not confirm the suggestion.";
    } finally {
      if (pending === request) { pending = undefined; busy = false; }
    }
  }
  function generate() {
    if (receipt) void operate({kind:"generate", revision:receipt.revision, request_id:crypto.randomUUID()});
  }
  onMount(() => {
    void operate({kind:"inspect"}, true);
    return () => {clearTimeout(timer); pending?.abort();};
  });
</script>
{#if problem}
  <p role="status">{problem}</p><button onclick={() => operate({kind:"inspect"})}>Check status</button>
{:else if outcome?.state === "review"}
  <p>Install <strong>/{outcome.name}</strong> in <code>{outcome.directory}</code>?</p>
  <pre aria-label="Proposed Flow source">{outcome.source}</pre>
  <p>Installation adds a command route. Run the command separately to execute it.</p>
  <div class="actions">
    <button disabled={busy} onclick={() => receipt && operate({kind:"install",revision:receipt.revision})}>Install reviewed Flow</button>
    <button disabled={busy} onclick={() => receipt && operate({kind:"discard",revision:receipt.revision})}>Discard</button>
  </div>
{:else}
  <p role="status">
    {#if outcome?.state === "installed"}Installed <strong>/{outcome.name}</strong> at <code>{outcome.path}</code>.
    {:else if outcome}{labels[outcome.state]}{:else}Reading suggestion…{/if}
  </p>
  {#if outcome && outcome.state !== "generating" && outcome.state !== "installing"}
    <button disabled={busy} onclick={generate}>{outcome.state === "idle" ? "Generate suggestion" : "Generate again"}</button>
  {/if}
{/if}
<style>
  p { margin: .45lh 0; overflow-wrap: anywhere; }
  pre { margin: .65lh 0; padding: .8lh 2ch; max-height: 48vh; overflow: auto; font: inherit; background: var(--code-bg); white-space: pre; }
  code { font: inherit; } .actions { display: flex; gap: 1ch; }
</style>

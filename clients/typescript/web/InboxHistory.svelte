<script lang="ts">
  import { onMount } from "svelte";
  import type { Dtos, FlowClient } from "../src/index.ts";
  import WorkMark from "./WorkMark.svelte";
  import { useNames } from "./names.ts";
  const names = useNames();

  let { flow, current }: { flow: FlowClient; current: () => boolean } = $props();
  let side = $state<Dtos["InboxHistoryDirection"]>("received");
  let items = $state.raw<readonly Dtos["InboxHistoryRow"][]>([]);
  let next = $state.raw<Dtos["InboxHistoryPosition"] | null>();
  let busy = $state(false);
  let problem = $state("");
  let active: AbortController | undefined;
  const sides = { received: "Received", sent: "Sent" } as const;
  let loaded = $state(false);

  async function load(before?: Dtos["InboxHistoryPosition"]) {
    if (!current()) return;
    active?.abort();
    const read = active = new AbortController();
    busy = true;
    problem = "";
    try {
      const { result } = await flow.inboxHistory({ side, limit: 24, ...(before ? { before } : {}) }, { signal: read.signal });
      if (active !== read || !current()) return;
      items = before ? [...items, ...result.items] : result.items;
      next = result.next;
      loaded = true;
    } catch (error) {
      if (active === read && current()) problem = error instanceof Error ? error.message : "Could not read Inbox History.";
    } finally {
      if (active === read) { active = undefined; busy = false; }
    }
  }

  function select(direction: Dtos["InboxHistoryDirection"]) {
    if (direction === side) return;
    side = direction;
    items = [];
    next = undefined;
    loaded = false;
    void load();
  }

  onMount(() => {
    void load();
    return () => { active?.abort(); active = undefined; };
  });
</script>

<div class="inbox-toolbar" aria-label="Delivery direction">
  <button type="button" aria-pressed={side === "received"} onclick={() => select("received")}>Received</button>
  <button type="button" aria-pressed={side === "sent"} onclick={() => select("sent")}>Sent</button>
  <button type="button" disabled={busy} onclick={() => load()}>Refresh</button>
</div>

{#each items as item (item.id)}
  <details>
    <summary><span>{item.kind}</span><span class="status">{item.status} · {item.timestamp.slice(0, 10)}</span></summary>
    <p>{sides[side]} · {item.delivery === "redirect" ? "Redirect" : item.delivery === "course_correct" ? "Course correction" : item.delivery === "at_boundary" ? "At model boundary" : "Next turn"}</p>
    <p>{item.sender} → <span title={item.recipient.session_id + " / " + item.recipient.instance_id}>{names.flowLabel(item.recipient)}</span></p>
    <p><time datetime={item.timestamp}>{item.timestamp}</time></p>
    {#if item.text}<pre>{item.text}{item.text_truncated ? "…" : ""}</pre>{/if}
  </details>
{:else}
  {#if loaded && !busy}<p>No {side} deliveries.</p>{/if}
{/each}
{#if next}<button type="button" disabled={busy} onclick={() => load(next ?? undefined)}>Load older</button>{/if}
{#if busy}<p role="status"><WorkMark running /> Reading Inbox History…</p>{/if}
{#if problem}<p role="alert">{problem}</p>{/if}

<style>
  .inbox-toolbar { display: flex; flex-wrap: wrap; gap: 1ch; margin-bottom: .8lh; }
  button[aria-pressed="true"] { color: var(--accent); }
  details { padding: .4lh 0; border-block-start: 1px solid var(--line); }
  summary { cursor: pointer; }
  .status { margin-inline-start: 1ch; color: var(--muted); }
  p, pre { overflow-wrap: anywhere; white-space: pre-wrap; }
</style>

<script lang="ts">
  import { tick } from "svelte";
  import type { Dtos } from "../src/index.ts";
  import type { InteractionKind, InteractionView } from "./interaction-activity.ts";
  import FlowFormReply from "./FlowFormReply.svelte";

  let { view, refresh, startCompact, check, dismissUnknown, issue, wide = false }: {
    wide?: boolean;
    view: InteractionView;
    refresh: () => void;
    startCompact: (view: InteractionView, trigger: HTMLButtonElement) => void;
    check: (view: InteractionView) => void;
    dismissUnknown: (view: InteractionView) => void;
    issue: (view: InteractionView, id: string, kind: InteractionKind, reply: Dtos["FlowInteractionReply"]) => void;
  } = $props();

  const receipts: Record<NonNullable<InteractionView["notice"]>, string> = {
    pending: "Waiting for the owner…", unknown: "Reply unconfirmed.", not_sent: "Reply wasn’t sent.",
    resumed: "Reply delivered to the waiting Flow.", deferred: "Answer accepted into the Flow’s inbox.",
    dismissed: "Form dismissed.", decided: "Decision delivered.",
    invalid_answer: "The owner rejected this answer. Review the choices and try again.",
    unavailable: "This request has expired or was handled elsewhere.",
  };
  let ready = $derived(view.snapshot?.state === "ready" ? view.snapshot : undefined);
  let compact = $derived(ready?.compact ?? undefined);
  let edit = $state<{ id: string; summary: string }>();
  let summary = $derived(edit && edit.id === compact?.id ? edit.summary : compact?.summary ?? "");
  let feedback = $derived(view.attempt?.busy ? "Contacting the owner…"
    : view.attempt ? receipts[view.attempt.state] : view.notice ? receipts[view.notice]
      : view.compactResult && view.compactResult.state !== "unconfirmed" ? receipts.decided : undefined);
  let region = $state<HTMLElement>();
  let heading = $state<HTMLHeadingElement>();

  $effect.pre(() => {
    const observed = view;
    const focused = document.activeElement;
    if (!focused || !region?.contains(focused)) return;
    void tick().then(() => {
      if (view === observed && document.activeElement === document.body && !region?.closest("[hidden], [inert]"))
        heading?.focus({ preventScroll: true });
    });
  });

  /** In the wide block a and d answer a compact review from inside it; typing in a field is left alone. */
  function reviewKeys(event: KeyboardEvent) {
    if (!wide || !compact || !view.writable || event.defaultPrevented || event.isComposing || event.ctrlKey || event.metaKey || event.altKey || event.shiftKey) return;
    if (event.target instanceof Element && event.target.closest("input, textarea, select, [contenteditable]")) return;
    if (event.key !== "a" && event.key !== "d") return;
    if (event.key === "a" && new TextEncoder().encode(summary).length > 65536) return;
    // Handled here, so the approval review's window-level keys do not also act on this press.
    event.preventDefault();
    event.stopPropagation();
    decide(event.key === "a");
  }

  function decide(accept: boolean) {
    if (!compact || !view.writable) return;
    const reply = !accept ? { kind: "reject_summary" } as const
      : summary === compact.summary ? { kind: "accept_summary" } as const
      : { kind: "edit_summary", summary } as const;
    issue(view, compact.id, "compact_review", reply);
  }
</script>

{#if view.attention || feedback || view.error || view.compactResult || view.manual}
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions (Keys act only on the compact review inside this block.) -->
  <section class="interactions" class:wide aria-label="Flow requests" bind:this={region} onkeydown={reviewKeys}>
    <header>
      <h3 title={view.label} tabindex="-1" bind:this={heading}>Requests</h3>
      {#if view.error}<button type="button" aria-label="Refresh requests" title="Refresh requests" onclick={refresh}>↻</button>{/if}
    </header>
    {#if view.manual}
      {@const receipt = view.manual.receipt}
      <div class="actions">
        <button disabled={!view.manual.available} onclick={e => startCompact(view, e.currentTarget)}>Compact context</button>
        {#if view.manual.sending || receipt.outcome.state === "running"}<span role="status"><span class="loading-mark"></span> Compacting context…</span>{/if}
      </div>
      {#if view.manual.error}<p role="status">{view.manual.error} <button onclick={refresh}>Check status</button></p>{/if}
      {#if ready && receipt.head?.branch === ready.head.branch && receipt.head.version === ready.head.version}
        {#if receipt.outcome.state === "applied"}<p role="status">Compacted context · {receipt.outcome.before_tokens.toLocaleString()} → {receipt.outcome.after_tokens.toLocaleString()} tokens</p>
        {:else if receipt.outcome.state === "unchanged"}<p role="status">Context unchanged.</p>
        {:else if receipt.outcome.state === "rejected"}<p role="status">Original context kept.</p>
        {:else if receipt.outcome.state === "failed"}<p role="status">Compaction failed. Check the model configuration and current Flow.</p>{/if}
      {/if}
    {/if}
    {#if view.error}<p role="status">Couldn’t read requests.</p>{/if}
    {#if feedback}<p role="status">{feedback}</p>{/if}
    {#if view.compactResult}
      {#if view.compactResult.state === "applying"}<p role="status">Applying checkpoint…</p>
      {:else if view.compactResult.state === "applied"}
        <p role="status" title={`Journal position ${view.compactResult.checkpoint.sequence}`}>Checkpoint saved.</p>
      {:else if view.compactResult.state === "retained"}<p role="status">Context kept.</p>
      {:else}<p role="status">Checkpoint unconfirmed.</p>{/if}
    {/if}
    {#if (view.attempt && !view.attempt.busy) || view.compactResult?.state === "unconfirmed"}
      <div class="actions">
        <button type="button" onclick={() => check(view)}>Check status</button>
        {#if view.attempt?.state === "unknown"}
          <button type="button" onclick={() => dismissUnknown(view)}>Dismiss status</button>
        {/if}
      </div>
    {/if}
    {#if ready}
      {#each ready.forms as form (`${ready.host_generation}/${form.id}/${form.timing}`)}
        <div class="request">
          <FlowFormReply {form} writable={view.writable}
            issue={(reply) => issue(view, form.id, form.timing === "waiting" ? "waiting_form" : "deferred_form", reply)} />
        </div>
      {/each}
      {#if compact}
        {#key `${ready.host_generation}/${compact.id}`}
          <section class="request compact" aria-label="Compact review">
            <h4>Compact review</h4>
            <p title="Messages included and context tokens before compaction">{compact.slice_count} messages · {compact.tokens_before.toLocaleString()} tokens before</p>
            {#if compact.slice_preview}
              <details><summary>Source preview</summary><pre>{compact.slice_preview}</pre></details>
            {/if}
            <textarea aria-label="Proposed summary" rows={wide ? 10 : 6} spellcheck="false" maxlength="65536"
              value={summary} readonly={!view.writable}
              oninput={(event) => { if (compact) edit = { id: compact.id, summary: event.currentTarget.value }; }}></textarea>
            <div class="actions">
              <button type="button" class="primary" disabled={!view.writable || new TextEncoder().encode(summary).length > 65536}
                onclick={() => decide(true)}>{wide ? "[a] " : ""}{summary === compact.summary ? "Accept summary" : "Apply edited summary"}</button>
              <button type="button" disabled={!view.writable} onclick={() => decide(false)}>{wide ? "[d] " : ""}Keep context</button>
            </div>
          </section>
        {/key}
      {/if}
      {#if ready.omitted}<p>Open the Flow in the terminal to review additional requests.</p>{/if}
    {/if}
  </section>
{/if}

<style>
  .interactions { display: grid; gap: .45rem; padding: .7rem .55rem; font-size: var(--fs-xs); overflow-wrap: anywhere; }
  header, .actions { display: flex; gap: .35rem; align-items: center; flex-wrap: wrap; }
  header { justify-content: space-between; }
  h3, h4, p { margin: 0; }
  h3, h4 { font-size: inherit; }
  p { color: var(--muted); }
  .request { min-inline-size: 0; border-inline-start: 1px dotted var(--line); padding: .4rem .5rem; }
  .compact { display: grid; gap: .4rem; }
  .compact textarea { min-inline-size: 0; resize: vertical; }
  .actions button, header button { padding: .25rem .55rem; }
  pre { white-space: pre-wrap; }
  /* Wide: a block at reading width over the conversation, like the approval review. */
  .wide { inline-size: min(100%, var(--read-width)); max-block-size: 100%; overflow: auto; pointer-events: auto; padding: 12px; gap: 12px; background: var(--panel);
    border-inline-start: 3px solid var(--warn); font-size: var(--fs); }
  .wide .request { padding: 12px; border-inline-start: 0; background: var(--surface); }
  .wide textarea { inline-size: 100%; box-sizing: border-box; }
</style>

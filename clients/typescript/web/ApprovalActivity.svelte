<script lang="ts">
  import type { ApprovalAction, ApprovalSelection, PendingApproval } from "../src/approvals.ts";
  import type { ApprovalView } from "./approval-activity.ts";
  import { reviewTrigger } from "./approval-focus.ts";

  let { view, refresh, review, check, dismissPending }: {
    view: ApprovalView;
    refresh: () => void;
    review: (view: ApprovalView, selection: ApprovalSelection) => boolean;
    check: (view: ApprovalView) => void;
    dismissPending: (view: ApprovalView) => void;
  } = $props();

  const results: Readonly<Record<ApprovalAction, string>> = {
    allow_once: "Approval recorded · Call may now execute",
    allow_tool: "Same-tool approval recorded · Current run only",
    allow_path: "Same-path approval recorded · Current run only",
    deny: "Denial recorded",
    cancel_request: "Approval request cancelled",
  };
  const label = (row: PendingApproval) => row.review.intent || row.tool || "Tool call";
  let requests = $derived(view.snapshot?.requests ?? []);
  let groups = $derived(view.snapshot?.groups ?? []);
  let selected = $derived(view.review);
  let feedback = $derived(view.sending ? "Sending decision…"
    : view.checking ? "Checking decision…"
    : view.pending ? "Decision unconfirmed."
    : view.notice?.state === "settled" ? results[view.notice.receipt.action]
    : view.notice?.state === "unknown" ? "Decision unconfirmed. Review the current queue."
    : view.notice?.state === "not_sent" ? "Decision wasn’t sent."
    : view.notice?.state === "capacity" ? "Check earlier decisions before sending another."
    : undefined);
  let failure = $derived(view.failed ? "Can’t read approvals."
    : view.snapshot?.state === "capacity" ? "This queue exceeds the Web review limit."
    : view.snapshot?.state === "unavailable" ? "The Flow owner is unavailable."
    : undefined);
  let empty = $derived(view.currentCallOnly && view.snapshot?.state === "ready" && !requests.length && !feedback && !failure);

  /** Opens the review at reading width (ApprovalReview.svelte) and remembers the row so focus can return to it. */
  function show(selection: ApprovalSelection, button: HTMLButtonElement) {
    if (review(view, selection)) reviewTrigger.element = button;
  }
</script>

{#if requests.length || feedback || failure || empty || (view.reading && !view.snapshot)}
  <section class="approval-activity" aria-label="Approvals" data-approval-region tabindex="-1">
    <header>
      <h3 title={view.label}><span aria-hidden="true">⚑</span> Approvals{#if requests.length}<span class="count">{requests.length}</span>{/if}</h3>
      {#if failure || (!view.pending && view.notice?.state === "unknown") || view.notice?.state === "not_sent"}
        <button type="button" class="queue-refresh" aria-label="Refresh approvals" title="Refresh approvals" onclick={refresh}>↻</button>
      {/if}
    </header>
    {#if failure}<p class="feedback" role="status">{failure}</p>{/if}
    <p class="feedback" class:visually-hidden={!feedback} role="status">{feedback ?? ""}</p>
    {#if empty}<p class="feedback">No pending approvals.</p>{/if}
    {#if view.pending && !view.sending && !view.checking}
      <div class="decision-bar">
        <button type="button" onclick={() => check(view)}>Check receipt</button>
        <button type="button" aria-label="Stop checking this receipt" title="Stop checking this receipt" onclick={() => dismissPending(view)}>×</button>
      </div>
    {/if}
    {#if !view.snapshot && view.reading && !view.sending && !view.checking}<p class="feedback"><span class="loading-mark" aria-hidden="true"></span> Checking approvals…</p>{/if}
    {#if requests.length}
      <ul class="approval-queue" aria-label="Pending requests and groups"
        aria-busy={view.sending || view.checking || view.reading}>
        {#each groups as group (group.id)}
          <li>
            <button type="button" class="review-button" title={group.label || "Approval group"}
              aria-pressed={selected?.selection.kind === "group" && selected.selection.id === group.id}
              aria-disabled={view.failed}
              onclick={(event) => show({ kind: "group", id: group.id }, event.currentTarget)}>
              <span class="row-mark" aria-hidden="true">⊞</span><span class="row-title">{group.label || "Group"}</span><span class="row-meta">{group.members.length}</span>
            </button>
          </li>
        {/each}
        {#each requests as request (request.id)}
          <li>
            <button type="button" class="review-button" title={label(request)}
              aria-pressed={selected?.selection.kind === "requests" && selected.selection.ids[0] === request.id}
              aria-disabled={view.failed}
              onclick={(event) => show({ kind: "requests", ids: [request.id] }, event.currentTarget)}>
              <span class="row-mark" aria-hidden="true">›</span><span class="row-title">{label(request)}</span>
              {#if request.review.execution_boundary === "direct"}<span class="row-meta direct">Direct</span>{/if}
            </button>
          </li>
        {/each}
      </ul>
    {/if}
  </section>
{/if}

<style>
  .approval-activity { display: grid; gap: .55rem; border-block-start: 1px solid var(--line); padding: .7rem .55rem; font-size: var(--fs-xs); }
  p, h3 { margin: 0; }
  h3 { font-size: inherit; }
  header { display: flex; align-items: center; justify-content: space-between; gap: .45rem; min-inline-size: 0; }
  h3 span:first-child { color: var(--accent); margin-inline-end: .2rem; }
  .count { margin-inline-start: .45rem; color: var(--muted); font-family: var(--atman-mono); }
  ul { list-style: none; padding: 0; margin: 0; }
  .approval-queue { display: grid; gap: .12rem; }
  button { padding: .25rem .5rem; }
  .review-button { display: flex; align-items: center; inline-size: 100%; text-align: start; gap: .35rem; border-color: transparent; }
  .review-button[aria-pressed="true"] { background: var(--surface); color: var(--accent); border-inline-start-color: var(--accent); }
  .row-title { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .row-meta { margin-inline-start: auto; color: var(--muted); }
  .queue-refresh { flex: none; border-color: transparent; }
  .decision-bar { display: flex; align-items: center; flex-wrap: wrap; gap: .28rem; }
  .direct { color: var(--danger); }
  .row-mark, .feedback { color: var(--muted); }
  button[aria-disabled="true"] { color: var(--muted); opacity: .55; cursor: default; }
</style>

<script lang="ts">
  import { onDestroy } from "svelte";
  import type { ApprovalView } from "./approval-activity.ts";
  import { decisionFeedback } from "./approval-review.ts";

  /**
   * What became of the last decision, drawn beside the review dock so it is seen when the rail is
   * behind a tab. A recorded decision hides itself after a few seconds; anything unconfirmed stays
   * until the user checks the receipt or hides it.
   */
  let { view, check, dismissPending }: {
    view: ApprovalView;
    check: (view: ApprovalView) => void;
    dismissPending: (view: ApprovalView) => void;
  } = $props();

  const SETTLED_MS = 8000;
  let hidden = $state.raw<object>();
  const feedback = $derived(decisionFeedback(view));
  const shown = $derived(feedback !== undefined && !(view.notice && hidden === view.notice));
  const waiting = $derived(view.sending || view.checking);
  const askCheck = $derived(view.pending && !waiting);

  let timer: ReturnType<typeof setTimeout> | undefined;
  $effect(() => {
    const notice = view.notice;
    clearTimeout(timer);
    if (notice?.state === "settled" && !view.pending) timer = setTimeout(() => { hidden = notice; }, SETTLED_MS);
    return () => clearTimeout(timer);
  });
  onDestroy(() => clearTimeout(timer));
</script>

{#if shown}
  <section class="receipt" aria-label="Approval receipt" data-tone={view.notice?.state === "settled" ? "ok" : waiting ? "run" : "warn"}>
    <p role="status"><span aria-hidden="true">{view.notice?.state === "settled" ? "[x]" : waiting ? "◐" : "Ⅱ"}</span> {feedback}</p>
    {#if askCheck}
      <button type="button" onclick={() => check(view)}>Check receipt</button>
      <button type="button" aria-label="Stop checking this receipt" title="Stop checking this receipt" onclick={() => dismissPending(view)}>× Stop</button>
    {:else if view.notice && !waiting}
      <button type="button" aria-label="Hide receipt" title="Hide receipt" onclick={() => { hidden = view.notice; }}>× Hide</button>
    {/if}
  </section>
{/if}

<style>
  .receipt { inline-size: min(100%, var(--read-width)); pointer-events: auto; display: flex; flex-wrap: wrap; align-items: center; gap: 12px;
    padding: 0 12px; min-block-size: var(--row-h); background: var(--panel); border-inline-start: 3px solid var(--warn); font-size: var(--fs); }
  .receipt[data-tone="ok"] { border-inline-start-color: var(--success); }
  .receipt[data-tone="run"] { border-inline-start-color: var(--accent); }
  p { margin: 0; flex: 1; min-inline-size: 0; overflow-wrap: anywhere; }
  [data-tone="ok"] span { color: var(--success); }
  [data-tone="warn"] span { color: var(--warn); }
  [data-tone="run"] span { color: var(--accent); }
  button { min-block-size: var(--row-h); background: transparent; color: var(--muted); }
</style>

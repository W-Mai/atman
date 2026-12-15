<script lang="ts">
  import type { Snippet } from "svelte";
  import type { Dtos } from "../src/index.ts";
  import type { Row } from "./live-projection.ts";
  import type { DiffTarget, ReadDiff } from "./work-diff.ts";
  import type { LogTarget, ReadLog } from "./work-log.ts";
  import type { UsageObservation } from "./work-usage.ts";
  import WorkDiff from "./WorkDiff.svelte";
  import WorkLog from "./WorkLog.svelte";
  import WorkflowPanel from "./WorkflowPanel.svelte";
  import type { WorkflowObservation, WorkflowReview } from "./workflow.ts";
  import WorkUsage from "./WorkUsage.svelte";
  import { workFoldMotion } from "./work-fold-motion.ts";
  import { redact } from "./tool-safe.ts";

  let { row, hideSummary = false, open, active, failed = 0, patches, logs, usage, workflow, workflowReview, readDiff, readLog, anchor, toggle, children }: {
    row: Extract<Row, { kind: "work" }>;
    hideSummary?: boolean;
    open: boolean; active: boolean; failed?: number;
    patches: readonly DiffTarget[]; logs: readonly LogTarget[];
    workflow: WorkflowObservation | undefined; workflowReview: WorkflowReview;
    usage: UsageObservation | undefined; readDiff: ReadDiff | undefined; readLog: ReadLog | undefined;
    anchor: (node: HTMLElement) => void; toggle: (node: HTMLElement) => void; children: Snippet<[visible: boolean]>;
  } = $props();

  let block: HTMLElement;
  let retained = $state(false);
  let visitedWorkflow = $state(false);
  $effect(() => { if (workflow && open && active) visitedWorkflow = true; });
  let visible = $derived(open || retained);
  let reported = $state.raw<{ key: string; edits: Dtos["ConversationUsageEdits"] }>();
  const edits = $derived(reported?.key === usage?.key ? reported?.edits : undefined);
  const meta = $derived.by(() => {
    let steps = 0;
    const intents = new Set<string>();
    for (const unit of row.units) for (const part of unit.parts) {
      if (part.kind !== "tool_call") continue;
      steps++;
      if (part.intent && part.intent !== part.name && intents.size < 3) intents.add(redact(part.intent));
    }
    return { toolSteps: steps, summary: row.summary || Array.from(intents).join(" · ") ||
      (row.folded && !row.running && steps > 0 ? "Completed work." : "") };
  });
  function fold(node: HTMLElement, expanded: boolean) {
    return workFoldMotion(node, expanded, value => { retained = value; }, row.arriving === true);
  }
</script>

<article bind:this={block} data-conversation-item data-reading-key={row.key} class="entry work">
  <button class="work-toggle" type="button" aria-expanded={open} aria-keyshortcuts="Alt+O" onclick={() => toggle(block)}>
    <span class="title"><span class="mark" aria-hidden="true">∴</span><span>work{row.folded && row.completeStart && meta.toolSteps > 0 ? ` · ${meta.toolSteps}/${meta.toolSteps}` : ""}</span>
      {#if failed > 0}<span class="failed" title="Failed tool calls">✗ {failed}</span>{/if}
      {#if edits?.applied}<span class="stats">{edits.files} {edits.files === 1 ? "file" : "files"} · +{edits.insertions} −{edits.deletions}</span>{/if}
    </span>
    {#if meta.summary && !(hideSummary && !open)}<span class="summary">{meta.summary}</span>{/if}
  </button>
  <div class="work-fold work-clip" class:open data-expanded={open} inert={!open} use:fold={open}>
    <div class="work-body">
      {#if workflow && (open || visitedWorkflow)}{#key workflow.key}
        <WorkflowPanel observation={workflow} {workflowReview} {active} visible={open} {anchor} />
      {/key}{/if}
      {@render children(visible)}
      {#if usage}{#key usage.key}
        <WorkUsage observation={usage} prefetch={open && row.folded} visible={visible && active} {anchor} onEdits={(key, edits) => { reported = { key, edits }; }} />
      {/key}{/if}
      {#if readDiff}{#each patches as target (target.key)}
        <WorkDiff {target} read={readDiff} {active} {visible} {anchor} />
      {/each}{/if}
      {#if readLog}{#each logs as target (target.key)}
        <WorkLog {target} read={readLog} visible={visible && active} {anchor} />
      {/each}{/if}
    </div>
  </div>
</article>

<style>
  .work { min-width: 0; font: var(--fs)/1.45 var(--atman-mono); }
  .work-toggle {
    display: block; width: 100%; border: 0; text-align: start;
    padding: 1lh 2ch; color: var(--work-title); background: var(--work-bg); font: inherit;
  }
  .work-toggle:is(:hover, :focus-visible) { background: var(--work-hover); }
  .title { display: flex; align-items: baseline; column-gap: 2ch; }
  .mark { color: var(--accent); }
  .stats, .summary { color: var(--work-meta); }
  .failed { color: var(--danger); margin-inline-start: auto; }
  .failed + .stats { margin-inline-start: 2ch; }
  .stats { margin-inline-start: auto; text-align: end; }
  .summary { display: block; padding-inline-start: 3ch; margin-block-start: 1lh; overflow-wrap: anywhere; }
  .work-fold { position: relative; height: 0; overflow: clip; }
  .work-fold[data-expanded="true"] { height: auto; }
  .work-fold::after {
    content: ""; pointer-events: none; position: absolute; inset: 0;
    border: 2px dotted var(--work-rail); border-block-start: 0;
  }
  .work-body {
    position: relative; display: flow-root; min-width: 0;
    padding: 1lh 3ch; overflow-wrap: anywhere;
  }
  .work-body :global(:is(.usage, .work-diff, .work-log, .thinking, .tool-group, .tool-preview)) {
    border: 0; padding-inline: 0; background: transparent;
  }
  .work-body :global(:is(.conversation-unit, .read-part) > p) { white-space: pre-wrap; }
  .work-body :global(summary) { padding-inline: 1ch; }
  .work-body :global(:is(.work-diff, .usage) > summary) { list-style: none; }
  .work-body :global(:is(.work-diff, .usage) > summary::-webkit-details-marker) { display: none; }
</style>

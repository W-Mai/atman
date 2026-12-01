<script lang="ts">
  import { leaseKey, type Lease, type Part, type Row, type Unit } from "./live-projection.ts";
  import type { Dtos } from "../src/index.ts";
  import type { PendingApproval } from "../src/approvals.ts";
  import type { ApprovalView } from "./approval-activity.ts";
  import ToolOutput from "./ToolOutput.svelte";
  import AnswerText from "./AnswerText.svelte";
  import ConversationImage from "./ConversationImage.svelte";
  import WorkDiff from "./WorkDiff.svelte";
  import WorkLog from "./WorkLog.svelte";
  import WorkUsage from "./WorkUsage.svelte";
  import type { ArtifactTargets, ReadArtifact } from "./tool-output.ts";
  import type { ImageObservation } from "./conversation-image.ts";
  import type { DiffTargets, ReadDiff } from "./work-diff.ts";
  import type { LogObservation, LogTargets, ReadLog } from "./work-log.ts";
  import type { UsageObservation } from "./work-usage.ts";
  import { maxWorkOverrides, type WorkOverrides } from "./conversation-reading.ts";

  type View = {
    rows: readonly Row[];
    placeholder: string;
    hasEarlier: boolean;
    loading: boolean;
    readProblem?: string;
    history?: { canRevert: (item: Dtos["ConversationItem"]) => boolean;
      canForkBefore: (item: Dtos["ConversationItem"]) => boolean;
      review: (item: Dtos["ConversationItem"], trigger: HTMLButtonElement) => void };
    fork?: (trigger: HTMLButtonElement) => void;
    branches?: (trigger: HTMLButtonElement) => void;
    openForkSource?: (origin: Dtos["ForkRecordSource"]) => void;
    artifacts?: { targets: ArtifactTargets; read: ReadArtifact };
    images?: (part: Part) => ImageObservation | undefined;
    diffs?: { targets: DiffTargets; read: ReadDiff; clipped: boolean };
    logs?: { targets: LogTargets; read: ReadLog; clipped: boolean };
    inheritedLogs?: LogObservation & { clipped: boolean; loading: boolean; error: string;
      more?: (trigger: HTMLButtonElement) => void };
    usage?: (lease: Lease) => UsageObservation | undefined;
    bring?: (answer: string) => void;
  };

  let { loadEarlier, refresh, anchor, reviewApproval }: {
    loadEarlier: () => void;
    refresh: () => void;
    anchor: (node: HTMLElement) => void;
    reviewApproval: (view: ApprovalView, request: PendingApproval, trigger: HTMLButtonElement) => void;
  } = $props();

  let view: View = $state.raw({
    rows: [],
    placeholder: "Loading conversation",
    hasEarlier: false,
    loading: true,
  });

  export function update(next: View): void {
    view = next;
  }

  let artifactActive = $state(false);
  let inheritedLogsOpen = $state(false);
  export function updateArtifactFocus(active: boolean): void {
    artifactActive = active;
  }

  let approvals = $state.raw<ApprovalView | undefined>(undefined);
  export function updateApprovals(next: ApprovalView | undefined): void {
    approvals = next;
  }

  const toolApprovals = $derived.by(() => {
    const requests = new Map<string, PendingApproval>();
    if (approvals?.snapshot?.state !== "ready" || approvals.failed) return requests;
    const seen = new Set<string>();
    for (const { units } of view.rows) for (const { parts } of units) for (const part of parts) {
      if (part.kind !== "tool_call" || !part.approval_key) continue;
      if (seen.has(part.approval_key)) requests.delete(part.approval_key);
      else {
        seen.add(part.approval_key);
        const matches = approvals.snapshot.requests.filter(({ toolCallKey }) => toolCallKey === part.approval_key);
        if (matches.length === 1) requests.set(part.approval_key, matches[0]!);
      }
    }
    return requests;
  });

  let overrides = $state.raw<WorkOverrides>(new Map());

  export function workOverrides(): WorkOverrides {
    return overrides;
  }

  export function restoreWorkOverrides(next: WorkOverrides): void {
    overrides = next;
  }

  function isOpen(row: Extract<Row, { kind: "work" }>): boolean {
    const override = overrides.get(row.key);
    return override?.folded === row.folded ? override.open : !row.folded;
  }

  let root: HTMLElement;
  export function toggleLatestWork(): void {
    for (let i = view.rows.length - 1; i >= 0; i--) {
      const row = view.rows[i]!;
      if (row.kind !== "work") continue;
      toggle(row, root.querySelector<HTMLElement>(`[data-reading-key="${CSS.escape(row.key)}"]`));
      return;
    }
  }

  function toggle(row: Extract<Row, { kind: "work" }>, block: HTMLElement | null) {
    if (block) anchor(block);
    const next = new Map(overrides);
    next.delete(row.key);
    next.set(row.key, { folded: row.folded, open: !isOpen(row) });
    if (next.size > maxWorkOverrides) next.delete(next.keys().next().value!);
    overrides = next;
  }

  function completeAnswer(row: Extract<Row, { kind: "final" }>): string {
    if (row.units.some(({ origin, truncated }) => origin !== "durable" || truncated)) return "";
    return row.units.flatMap(({ parts }) => parts.flatMap(part => part.kind === "text" ? [part.text] : [])).join("\n\n");
  }

  function workSummary(units: readonly Unit[]): string {
    const tools = new Map<string, number>();
    let lastText = "";
    let thought = false;
    for (const unit of units) for (const part of unit.parts) {
      if (part.kind === "tool_call") tools.set(part.name, (tools.get(part.name) ?? 0) + 1);
      else if (part.kind === "text" && unit.assistantText) lastText = part.text;
      else if (part.kind === "thinking") thought = true;
    }
    if (tools.size) return Array.from(tools, ([name, count]) => count > 1 ? name + " ×" + count : name).join("  ·  ");
    return lastText.trimStart().split("\n", 1)[0] || (thought ? "Thinking" : "");
  }
</script>

{#snippet present(part: Part, visible: boolean, markdown = false)}
  {#if part.kind === "text"}
    {#if markdown}<AnswerText text={part.text} />{:else}<p>{part.text}</p>{/if}
  {:else if part.kind === "quote"}
    <blockquote>{part.text}</blockquote>
  {:else if part.kind === "thinking"}
    <details class="thinking">
      <summary onclick={(event) => anchor(event.currentTarget)}><span aria-hidden="true">⣿</span> Thinking</summary>
      <p>{part.text}</p>
    </details>
  {:else if part.kind === "tool_call"}
    <p class="entry-muted">{part.name}</p>
  {:else if part.kind === "tool_result"}
    <ToolOutput {part} {anchor} {visible} active={artifactActive}
      target={view.artifacts?.targets.get(part)} read={view.artifacts?.read} />
  {:else if part.kind === "image"}
    <ConversationImage {anchor} {visible} active={artifactActive}
      target={view.images?.(part)} />
  {/if}
{/snippet}

{#snippet units(parts: readonly Unit[], visible: boolean, author?: Dtos["ConversationItem"])}
  {#each parts as unit, index (unit.key)}
    {@const first = unit.parts[0]}
    {@const authored = unit.authoredItem ?? (index === 0 ? author : undefined)}
    <div class="conversation-unit" data-unit={unit.key} data-origin={unit.origin}>
      {#if first?.kind === "tool_call"}
        <details class="tool-group">
          <summary onclick={(event) => anchor(event.currentTarget)}>
            <span aria-hidden="true">⣿</span>
            {unit.parts.every((part) => part.kind === "tool_call" && part.name === first.name) ? first.name : "Tools"}
            {#if unit.parts.length > 1}<span class="tool-count">×{unit.parts.length}</span>{/if}
          </summary>
          {#each unit.parts as part}
            {@const request = part.kind === "tool_call" && part.approval_key ? toolApprovals.get(part.approval_key) : undefined}
            {#if part.kind === "tool_call"}
              <div class="tool-member">
                {@render present(part, visible)}
                {#if request && approvals}
                  {@const displayed = approvals}
                  <button type="button" class="tool-approval" aria-label={`Review approval for ${part.name}`}
                    title="Review approval" disabled={displayed.reading || displayed.sending}
                    onclick={(event) => reviewApproval(displayed, request, event.currentTarget)}>◇</button>
                {/if}
              </div>
            {:else}{@render present(part, visible)}{/if}
          {/each}
        </details>
      {:else}
        {#each unit.parts as part, partIndex}
          {@const revert = authored && partIndex === 0 && view.history?.canRevert(authored)}
          {#if authored && partIndex === 0 && (revert || view.history?.canForkBefore(authored))}
            <div class="authored-first">
              <button type="button" class="history-turn" aria-label={revert ? "Review revert to before this turn" : "Fork this turn"}
                title={revert ? "Review revert" : "Fork this turn"} onclick={(event) => view.history?.review(authored, event.currentTarget)}>{revert ? "↶" : "⑂"}</button>
              {@render present(part, visible)}
            </div>
          {:else}{@render present(part, visible, unit.assistantText)}{/if}
        {/each}
      {/if}
      {#if unit.truncated}<small class="entry-muted">Preview clipped</small>{/if}
    </div>
  {/each}
{/snippet}

<section bind:this={root} class="transcript" aria-label="Conversation" aria-busy={view.loading}>
  <div class="transcript-nav">
    {#if view.hasEarlier}
      <button type="button" class="earlier" onclick={loadEarlier} disabled={view.loading}>
        <span aria-hidden="true">↑</span> {view.readProblem ? "Retry earlier" : "Earlier"}
      </button>
    {/if}
    {#if view.fork}
      <button type="button" class="fork" aria-label="Fork Session" title="Fork Session" disabled={view.loading}
        onclick={(event) => view.fork?.(event.currentTarget)}>⑂ Fork</button>
    {/if}
    {#if view.branches}
      <button type="button" disabled={view.loading} onclick={(event) => view.branches?.(event.currentTarget)}>Branches</button>
    {/if}
    {#if view.rows.length || !view.readProblem}
      <button type="button" class="refresh" aria-label="Refresh conversation" title="Refresh conversation"
        onclick={refresh} disabled={view.loading}>↻</button>
    {/if}
  </div>

  {#if view.rows.length === 0 && !view.inheritedLogs?.targets.length}
    {#if view.readProblem}
      <div class="transcript-placeholder read-problem">
        <div role="alert"><strong>Could not open conversation</strong><p>{view.readProblem}</p></div>
        <button type="button" onclick={refresh}>Retry</button>
      </div>
    {:else}
      <p class="transcript-placeholder" role="status">
        {#if view.loading}<span class="loading-mark" aria-hidden="true"></span>{/if}
        {view.placeholder}
      </p>
    {/if}
  {:else}
    {#if view.readProblem}<p class="entry-muted earlier-problem" role="alert">{view.readProblem}</p>{/if}
    {#if view.diffs?.clipped}<p class="entry-muted" role="status">Some Work diffs are outside the read limit.</p>{/if}
    {#if view.logs?.clipped}<p class="entry-muted" role="status">Some Work logs are outside the read limit.</p>{/if}
    <div class="transcript-items">
      {#if view.inheritedLogs}
        {@const logs = view.inheritedLogs}
        <details class="fork-logs" data-conversation-item bind:open={inheritedLogsOpen} aria-busy={logs.loading}>
          <summary onclick={(event) => anchor(event.currentTarget)}>Inherited logs <span>{logs.targets.length}{logs.clipped ? "+" : ""}</span></summary>
          {#each logs.targets as target (target.key)}
            <WorkLog {target} read={logs.read} visible={inheritedLogsOpen && artifactActive} {anchor} />
          {/each}
          {#if logs.more}
            <button type="button" aria-disabled={logs.loading} onclick={(event) => logs.more?.(event.currentTarget)}>
              {logs.loading ? "Loading…" : logs.error ? "Retry" : "More logs"}
            </button>
          {/if}
          {#if logs.error}<p class="entry-muted" role="status">{logs.error}</p>{/if}
        </details>
      {/if}
      {#each view.rows as row, index (row.key)}
        {#if index === 0 && row.kind === "item" && row.item.imported_from}
          {@const original = row.item.imported_from}
          <aside class="fork-origin" aria-label="Inherited conversation">
            <span aria-hidden="true">⑂</span>
            {#if view.openForkSource}
              <button type="button" title="Open source conversation" aria-label="Open source conversation"
                onclick={() => view.openForkSource?.(original)}>Source</button>
            {:else}<span>Inherited history</span>{/if}
          </aside>
        {/if}
        {#if row.kind === "work"}
          {@const open = isOpen(row)}
          {@const diffs = view.diffs?.targets.get(leaseKey(row.lease)) ?? []}
          {@const logs = view.logs?.targets.get(leaseKey(row.lease)) ?? []}
          {@const usage = view.usage?.(row.lease)}
          {@const count = row.units.length + diffs.length + logs.length}
          {@const summary = workSummary(row.units) || diffs[0]?.title || (logs.length ? "Logs" : "")}
          <article data-conversation-item data-reading-key={row.key} class="entry work" style:--work-duration={`${Math.min(700, 400 + count * 40)}ms`}>
            <button type="button" class="work-toggle" aria-expanded={open} aria-keyshortcuts="Alt+O" onclick={(event) => toggle(row, event.currentTarget.closest("[data-conversation-item]"))}>
              <span class="work-mark" aria-hidden="true">∴</span><span>Work <span class="work-count">· {count}</span></span>
              <span class="disclosure" aria-hidden="true">{open ? "▾" : "▸"}</span>
              {#if summary}<span class="work-summary">{summary}</span>{/if}
            </button>
            <div class="work-fold" class:open>
              <div class="work-clip" inert={!open}>
                <div class="work-body">
                  {@render units(row.units, open)}
                  {#if usage}
                    {#key usage.key}<WorkUsage observation={usage} visible={open && artifactActive} {anchor} />{/key}
                  {/if}
                  {#if view.diffs}
                    {#each diffs as target (target.key)}
                      <WorkDiff {target} read={view.diffs.read} active={artifactActive} visible={open} {anchor} />
                    {/each}
                  {/if}
                  {#if view.logs}
                    {#each logs as target (target.key)}
                      <WorkLog {target} read={view.logs.read} visible={open && artifactActive} {anchor} />
                    {/each}
                  {/if}
                </div>
              </div>
            </div>
          </article>
        {:else if row.kind === "final"}
          {@const answer = view.bring ? completeAnswer(row) : ""}
          <article data-conversation-item data-reading-key={row.key} class="entry final">
            {#if answer.trim()}
              <button type="button" class="bring-answer" aria-label="Bring answer to source" title="Bring answer to source"
                onclick={() => view.bring?.(answer)}>↩</button>
            {/if}
            {@render units(row.units, true)}
          </article>
        {:else}
          {@const body = row.item.body}
          {#if body.kind === "deferred"}
            <article data-conversation-item data-reading-key={row.key} class="entry entry-muted">Message exceeds the browser page limit.</article>
          {:else if row.units.length > 0}
            <article data-conversation-item data-reading-key={row.key} class="entry" class:authored={body.role === "user"}
              class:entry-muted={body.role === "system" || body.role === "tool"}>
              {@render units(row.units, true, body.role === "user" ? row.item : undefined)}
            </article>
          {/if}
        {/if}
      {/each}
    </div>
  {/if}
</section>

<style>
  .transcript {
    max-inline-size: 112ch;
    min-inline-size: 0;
    min-block-size: 100%;
    margin-inline: auto;
    display: flex;
    flex-direction: column;
  }

  .transcript-nav {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    min-block-size: 1.9rem;
    margin-block-end: .65rem;
    gap: .3rem;
  }

  .fork-origin {
    display: flex;
    align-items: center;
    gap: .4rem;
    margin-block-end: .65rem;
    color: var(--muted);
    font-size: .8rem;
  }
  .fork-origin button {
    padding: .05rem .4rem;
    color: inherit;
  }
  .fork-logs {
    padding-inline: .55rem;
    color: var(--muted);
    margin-block-end: .65rem;
    font-size: .83rem;
  }
  .fork-logs summary { cursor: pointer; }
  .fork-logs summary span { margin-inline-start: .3rem; }
  .fork-logs > button { margin-block-start: .35rem; padding: .25rem .55rem; }

  .transcript-nav button {
    border: 0;
    min-block-size: 1.9rem;
    padding: 0.25rem 0.55rem;
    border-radius: 0;
    color: var(--muted);
    font: 0.82rem var(--atman-mono);
  }

  .transcript-nav button:not(:disabled):hover {
    color: var(--fg);
  }

  .earlier { margin-inline-end: auto; }

  .earlier span {
    margin-inline-end: 0.2ch;
  }

  .transcript-placeholder {
    align-self: center;
    margin-block: auto;
    color: var(--muted);
    text-align: center;
    font: 0.85rem/1.6 var(--atman-mono);
  }

  .read-problem { display: grid; justify-items: center; gap: .75rem; padding-inline: 1rem; }
  .read-problem strong { color: var(--fg); }
  .read-problem p, .earlier-problem { margin: .3rem 0; }

  .transcript-items {
    display: grid;
    align-content: start;
    gap: .7lh;
  }

  .entry {
    min-inline-size: 0;
    margin: 0;
    padding-inline: 2ch;
    font: 1rem/1.6 var(--atman-mono);
    overflow-wrap: anywhere;
  }

  .entry p, .entry blockquote { white-space: pre-wrap; }
  .entry p + p {
    margin-block-start: 0.5rem;
  }

  .conversation-unit + .conversation-unit {
    margin-block-start: 0.4rem;
  }

  .authored {
    position: relative;
    padding: .72lh 2ch .72lh 5ch;
    background: var(--user-bg);
  }
  .authored::before {
    position: absolute;
    inset-inline-start: 2ch;
    content: "❯";
    color: var(--accent);
  }
  .final { padding-block: .4lh .8lh; }

  .authored-first, .final:has(.bring-answer) { display: flow-root; }

  .history-turn, .bring-answer {
    float: inline-end;
    inline-size: 3ch;
    margin-inline-start: .5ch;
    padding: 0 1ch;
    border: 0;
    border-radius: 0;
    color: var(--muted);
    background: transparent;
    font: 1em / 1.65 var(--atman-mono);
    opacity: 0;
  }

  .authored-first:hover .history-turn,
  .authored-first:focus-within .history-turn,
  .final:hover .bring-answer, .final:focus-within .bring-answer { opacity: 1; }
  .history-turn:hover, .history-turn:focus-visible,
  .bring-answer:hover, .bring-answer:focus-visible { background: var(--surface); color: var(--fg); }
  @media (hover: none) { .history-turn, .bring-answer { opacity: 1; } }

  .entry-muted {
    color: var(--muted);
    font-size: 0.83rem;
  }

  .work {
    padding-inline: 1.5ch;
    border-inline: 1px dotted var(--line);
  }

  .work-toggle {
    display: grid;
    grid-template-columns: 2ch minmax(0, 1fr) auto;
    align-items: center;
    gap: .25lh 1ch;
    width: 100%;
    padding: .72lh 1.5ch;
    border: 0;
    border-radius: 0;
    color: var(--muted);
    background: var(--work-bg);
    text-align: start;
    font: .92rem/1.45 var(--atman-mono);
  }

  .work-toggle:hover, .work-toggle:focus-visible { background: var(--hover); color: var(--fg); }
  .work-mark { color: var(--accent); }
  .disclosure, .work-count { color: var(--muted); }
  .work-summary { grid-column: 2 / -1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--muted); font-size: .85rem; }
  .work-fold {
    display: grid;
    grid-template-rows: 0fr;
    transition: grid-template-rows var(--work-duration, 400ms) cubic-bezier(.22, 1, .36, 1);
  }
  .work-fold.open { grid-template-rows: 1fr; }
  .work-clip { min-block-size: 0; overflow: hidden; }
  .work-body { padding: .25lh 1.5ch .75lh; background: var(--work-bg); }

  blockquote {
    margin: 0.35rem 0;
    padding-inline-start: 0.75rem;
    border-inline-start: 1px dashed var(--line);
    color: var(--muted);
  }

  .thinking,
  .tool-group {
    padding: 0.2rem 0.75rem;
    border-inline-start: 1px dashed var(--line);
    color: var(--muted);
  }

  .thinking summary,
  .tool-group summary {
    list-style: none;
    cursor: pointer;
    padding: 0.2rem 0.35rem;
    font: 0.83rem/1.45 var(--atman-mono);
  }

  .thinking summary::-webkit-details-marker,
  .tool-group summary::-webkit-details-marker {
    display: none;
  }

  .thinking summary:hover,
  .tool-group summary:hover {
    background: var(--hover);
  }

  .thinking summary span,
  .tool-group summary span:first-child {
    margin-inline-end: 0.25rem;
    color: var(--success, var(--accent));
  }

  .thinking p {
    margin-block: 0.35rem 0.55rem;
  }

  .tool-member { display: flex; align-items: baseline; justify-content: space-between; gap: 0.5rem; }
  .tool-approval {
    flex: none;
    padding: 0.1rem 0.5rem;
    color: var(--warn);
    background: transparent;
    border: 0;
    cursor: pointer;
  }
  .tool-approval:hover, .tool-approval:focus-visible { background: var(--hover); }
  .tool-approval:disabled { opacity: 0.5; cursor: default; }

  .tool-count { margin-inline-start: 0.35rem; color: var(--faint); }

</style>

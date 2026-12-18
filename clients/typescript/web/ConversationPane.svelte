<script lang="ts">
  import { leaseKey, type Lease, type Part, type Row, type Unit, type ToolResultLink } from "./live-projection.ts";
  import type { Dtos } from "../src/index.ts";
  import type { PendingApproval } from "../src/approvals.ts";
  import type { ApprovalView } from "./approval-activity.ts";
  import { tick } from "svelte";
  import TranscriptReader from "./TranscriptReader.svelte";
  import ToolOutput from "./ToolOutput.svelte";
  import MessagePages, {type MessageReader} from "./MessagePages.svelte";
  import AnswerText from "./AnswerText.svelte";
  import ConversationImage from "./ConversationImage.svelte";
  import ViewLoading from "./ViewLoading.svelte";
  import WorkMark from "./WorkMark.svelte";
  import OperatorPanels, { type OperatorPanelsTarget } from "./OperatorPanels.svelte";
  import WorkFold from "./WorkFold.svelte";
  import WorkLog from "./WorkLog.svelte";
  import PreviewCard from "./PreviewCard.svelte";
  import type { ArtifactTargets, ReadArtifact } from "./tool-output.ts";
  import type { ReadMedia } from "./media-files.ts";
  import { previewBlockRef, type InteractPreviewBlock, type PreviewBlockRef, type ReadPreviewBlock } from "./preview-blocks.ts";
  import type { ImageObservation } from "./conversation-image.ts";
  import type { DiffTargets, ReadDiff } from "./work-diff.ts";
  import type { LogObservation, LogTargets, ReadLog } from "./work-log.ts";
  import type { WorkflowObservation } from "./workflow.ts";
  import type { UsageObservation } from "./work-usage.ts";
  import { maxWorkOverrides, type WorkOverrides } from "./conversation-reading.ts";
  import { callStatus, resultFailure } from "./tool-status.ts";
  import { redact } from "./tool-safe.ts";
  import { classifyRuntimeUserMessage } from "./delivery.ts";
  import { inputRows } from "./tool-input.ts";
  import { collectProblems, isNextKey, nextKeyContext, problemKey, stepProblem, type Filter } from "./tool-problems.ts";

  type View = {
    rows: readonly Row[];
    placeholder: string;
    hasEarlier: boolean;
    loading: boolean;
    operator?: OperatorPanelsTarget;
    readProblem?: string;
    history?: { canRevert: (item: Dtos["ConversationItem"]) => boolean;
      canForkBefore: (item: Dtos["ConversationItem"]) => boolean;
      review: (item: Dtos["ConversationItem"], trigger: HTMLButtonElement) => void };
    fork?: (trigger: HTMLButtonElement) => void;
    branches?: (trigger: HTMLButtonElement) => void;
    openForkSource?: (origin: Dtos["ForkRecordSource"]) => void;
    artifacts?: { targets: ArtifactTargets; read: ReadArtifact };
    messages?: {targets: WeakMap<Dtos["ConversationItem"], Dtos["ConversationMessageLocator"]>; read: MessageReader};
    images?: (part: Part) => ImageObservation | undefined;
    media?: ReadMedia;
    previewScope?: string;
    previewBlock?: ReadPreviewBlock;
    previewInteract?: InteractPreviewBlock;
    diffs?: { targets: DiffTargets; read: ReadDiff; clipped: boolean };
    logs?: { targets: LogTargets; read: ReadLog; clipped: boolean };
    inheritedLogs?: LogObservation & { clipped: boolean; loading: boolean; error: string;
      more?: (trigger: HTMLButtonElement) => void };
    workflow?: (lease: Lease) => WorkflowObservation | undefined;
    usage?: (lease: Lease) => UsageObservation | undefined;
    bring?: (answer: string) => void;
  };

  let { loadEarlier, refresh, anchor, reviewApproval }: {
    loadEarlier: () => void;
    refresh: () => void;
    anchor: (node: HTMLElement) => void;
    reviewApproval: (view: ApprovalView, request: PendingApproval, trigger: HTMLButtonElement, source: "tool" | "workflow") => void;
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
    if (!active) toolRead?.abort();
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
    for (const row of view.rows) {
      if (row.kind === "delivery") continue;
      for (const { parts } of row.units) for (const part of parts) {
        if (part.kind !== "tool_call" || !part.approval_key) continue;
        if (seen.has(part.approval_key)) requests.delete(part.approval_key);
        else {
          seen.add(part.approval_key);
          const matches = approvals.snapshot.requests.filter(({ toolCallKey }) => toolCallKey === part.approval_key);
          if (matches.length === 1) requests.set(part.approval_key, matches[0]!);
        }
      }
    }
    return requests;
  });

  // Problems: failed results (the tool's own error or a soft failure), a filter that shows only them, and `n` to step through.
  let filter = $state<Filter>("all");
  let currentProblem = $state<string>();
  const problems = $derived(collectProblems(view.rows));
  const problemKeys = $derived(new Set(problems.map(problem => problem.key)));
  const problemRows = $derived(new Set(problems.map(problem => problem.row)));
  async function gotoProblem(direction: 1 | -1 = 1) {
    const target = stepProblem(problems, currentProblem, direction);
    if (!target || !root) return;
    currentProblem = target.key;
    const row = view.rows.find(candidate => candidate.key === target.row);
    if (row?.kind === "work" && !isOpen(row)) {
      toggle(row, root.querySelector<HTMLElement>(`[data-reading-key="${CSS.escape(row.key)}"]`));
      await tick();
    }
    await tick();
    const summary = root.querySelector<HTMLElement>(`[data-problem="${CSS.escape(target.key)}"] .tool-preview > summary`);
    // A folded tool group around the result is opened by hand: the filter itself does not force it open.
    for (let group = summary?.closest("details.tool-group"); group instanceof HTMLDetailsElement; group = group.parentElement?.closest("details.tool-group")) group.open = true;
    summary?.focus({ preventScroll: true });
    summary?.scrollIntoView({ block: "center" });
  }
  function transcriptKey(event: KeyboardEvent) {
    if (!artifactActive || event.defaultPrevented || !(event.target instanceof Element)) return;
    if (!isNextKey(event, nextKeyContext(event.target, document))) return;
    event.preventDefault();
    void gotoProblem(1);
  }

  // The call each linked result belongs to, so a card knows which tool made it.
  const resultTools = $derived.by(() => {
    const names = new WeakMap<object, { name: string; input: Readonly<Record<string, unknown>> | undefined }>();
    for (const row of view.rows) {
      if (row.kind !== "work") continue;
      for (const { parts } of row.units) for (const part of parts) {
        const link = part.kind === "tool_call" && part.approval_key ? row.results?.get(part.approval_key) : undefined;
        if (link && part.kind === "tool_call") names.set(link.part, { name: part.name, input: part.input });
      }
    }
    return names;
  });

  function workflowReview(id: string) {
    const view = approvals;
    if (!view || view.failed || view.reading || view.sending || view.snapshot?.state !== "ready") return;
    const request = view.snapshot.requests.find(row => row.id === id);
    if (request) return (trigger: HTMLButtonElement) => reviewApproval(view, request, trigger, "workflow");
  }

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
      if (row.kind !== "work" || (!row.folded && row.units.length > 0)) continue;
      toggle(row, root.querySelector<HTMLElement>(`[data-reading-key="${CSS.escape(row.key)}"]`));
      return;
    }
  }

  let selection = $state.raw<Range>();
  $effect(() => {
    if (!artifactActive) { selection = undefined; return; }
    const inspect = () => {
      const range = window.getSelection();
      const inBody = (node: Node | null) => node && root.contains(node) && (node instanceof Element ? node : node.parentElement)?.closest("[data-unit]");
      selection = range && range.rangeCount === 1 && !range.isCollapsed && inBody(range.anchorNode) && inBody(range.focusNode) ? range.getRangeAt(0).cloneRange() : undefined;
    };
    document.addEventListener("selectionchange", inspect);
    return () => document.removeEventListener("selectionchange", inspect);
  });
  function quoteSelection() {
    if (!selection || !artifactActive || !root.contains(selection.commonAncestorContainer)) return;
    root.dispatchEvent(new CustomEvent("atman-quote-selection", {bubbles:true, detail:selection.toString()}));
  }
  let reader = $state<TranscriptReader>();
  export function inputHistory(): string[] {
    const values: string[] = [];
    const append = (item?: Dtos["ConversationItem"]) => {
      if (item?.body.kind !== "message" || item.body.role !== "user") return;
      if (classifyRuntimeUserMessage(item).kind !== "normal") return;
      const value = item.body.parts.flatMap(part => part.kind === "text" ? [part.text] : []).join("\n");
      if (value.trim() && values.at(-1) !== value) values.push(value);
    };
    for (const row of view.rows) {
      if (row.kind === "item") append(row.item);
      else if (row.kind === "work" || row.kind === "final") for (const unit of row.units) append(unit.authoredItem);
    }
    return values;
  }
  let toolRead: AbortController | undefined;
  export async function toggleLatestTool() {
    toolRead?.abort();
    toolNotice = "";
    const request = new AbortController();
    toolRead = request;
    try {
      for (let i = view.rows.length - 1; i >= 0 && artifactActive && !request.signal.aborted; i--) {
        const row = view.rows[i]!;
        const article = root.querySelector<HTMLElement>(`[data-reading-key="${CSS.escape(row.key)}"]`);
        if (!article) continue;
        const workflow = row.kind === "work" && view.workflow?.(row.lease);
        if (workflow) {
          try {
            const reply = await workflow.read({locator: workflow.locator, structure:false, compact:true, expanded_groups:[], offset:0}, request.signal);
            if (request.signal.aborted || !article.isConnected || !artifactActive) return;
            if (reply.state === "ready") {
              const node = reply.last_tool ?? [...reply.rows].reverse().find(node => node.kind === "ToolCall" && !node.completed_group);
              if (node) {
                if (row.kind === "work" && !isOpen(row)) { toggle(row, article); await tick(); }
                if (!request.signal.aborted) article.querySelector("[data-workflow-slot]")?.dispatchEvent(new CustomEvent("atman-workflow-tool",
                  { detail:{node, digest: reply.locator.source.cursor.digest} }));
                return;
              }
            }
          } catch (error) {
            if (request.signal.aborted || !article.isConnected || !artifactActive) return;
            // Fall through to local tool cards when workflow outline is unavailable on older hosts.
            if (!(error instanceof Error && (error.message.includes("not found") || error.name === "ClientError" || error.name === "RemoteError"))) {
              throw error;
            }
          }
        }
        if (row.kind !== "work" && row.kind !== "final" && row.kind !== "item") continue;
        const unit = [...row.units].reverse().find(unit => unit.parts.some(part => part.kind === "tool_call" ||
          (part.kind === "tool_result" && (part.preview || view.artifacts?.targets.has(part)))));
        if (!unit) continue;
        if (row.kind === "work" && !isOpen(row)) { toggle(row, article); await tick(); }
        if (artifactActive && article.isConnected) article.querySelector<HTMLElement>(
          `[data-unit="${CSS.escape(unit.key)}"] :is(.tool-group, .tool-preview) > summary`)?.click();
        return;
      }
    } catch (error) {
      if (!request.signal.aborted && artifactActive) toolNotice = error instanceof Error ? error.message : "Tool unavailable.";
    } finally {
      if (toolRead === request) toolRead = undefined;
    }
  }
  let turns: HTMLDialogElement;
  let pickTurn = $state(false);
  let turnQuery = $state("");
  const historyTurns = $derived.by(() => {
    if (!pickTurn || !view.history) return [];
    const items = view.rows.flatMap(row => row.kind === "item" ? [row.item] : row.kind === "delivery" ? [] : row.units.flatMap(unit => unit.authoredItem ?? []));
    return items.flatMap(item => {
      if (item.body.kind !== "message" || item.body.role !== "user" || !view.history?.canRevert(item)) return [];
      const text = item.body.parts.flatMap(part => part.kind === "text" ? [part.text] : []).join(" ");
      return text.toLowerCase().includes(turnQuery.trim().toLowerCase()) ? [{item, text}] : [];
    }).reverse();
  });
  async function openTurns() {
    if (!view.history || !artifactActive || turns.open) return;
    pickTurn = true; turnQuery = ""; turns.showModal(); await tick(); turns.querySelector("input")?.focus();
  }
  function reviewPicked(item: Dtos["ConversationItem"], trigger: HTMLButtonElement) {
    if (!artifactActive || !view.history?.canRevert(item)) return;
    turns.close();
    view.history.review(item, trigger);
  }
  let toolNotice = $state("");
  const emptyStarters = [
    { label: "Explore codebase", prompt: "Explore this repository and summarize the architecture and key files." },
    { label: "Trace a bug", prompt: "Help me trace the root cause of an issue and verify a clean fix." },
    { label: "Run tests & review", prompt: "Check git status and test health, and point out anything broken." },
  ] as const;

  function fillComposer(prompt: string) {
    const editor = root?.closest(".workspace")?.querySelector<HTMLTextAreaElement>("form.input-console textarea[aria-label='Message']");
    if (!editor) return;
    if (!editor.readOnly) {
      const existing = editor.value.trim();
      editor.value = existing ? `${editor.value.trimEnd()}\n\n${prompt}` : prompt;
      editor.dispatchEvent(new Event("input", { bubbles: true }));
    }
    editor.focus({ preventScroll: true });
    const end = editor.value.length;
    editor.setSelectionRange(end, end);
  }
  function readUnit(event: MouseEvent) {
    if (!artifactActive || !event.shiftKey || event.button !== 0 || !(event.target instanceof Element)) return;
    if (event.target.closest("button, a, input, textarea")) return;
    const unit = event.target.closest<HTMLElement>("[data-unit]");
    if (!unit?.dataset.unit) return;
    // Shift+mousedown would extend the document selection before the click opens the reader.
    event.preventDefault();
    if (event.type === "click") {
      event.stopPropagation();
      const part = event.target.closest<HTMLElement>("[data-read-part]")?.dataset.readPart;
      void reader?.open(unit.dataset.unit, part === undefined ? undefined : Number(part));
    }
  }
  function reviewTurn(event: MouseEvent) {
    if (!(event.target instanceof Element) || window.getSelection()?.toString()) return;
    const trigger = event.target.closest(".authored-first")?.querySelector<HTMLButtonElement>(".history-turn");
    if (trigger) { event.preventDefault(); trigger.click(); }
  }

  function toggle(row: Extract<Row, { kind: "work" }>, block: HTMLElement | null) {
    if (block) anchor(block);
    const next = new Map(overrides);
    next.delete(row.key);
    next.set(row.key, { folded: row.folded, open: !isOpen(row) });
    if (next.size > maxWorkOverrides) next.delete(next.keys().next().value!);
    overrides = next;
  }

  type ToolCall = Extract<Part, {kind: "tool_call"}>;
  // A call carries its name, intent and action label, and for an operator the audited input fields (`inputRows`).
  // They are model-written text, so credentials in them are hidden like in a result.
  const intent = (call: ToolCall) => redact(call.intent && call.intent !== call.name ? call.intent : call.action_label || call.name);
  const action = (call: ToolCall) => call.action_label && call.action_label !== call.intent && call.action_label !== call.name ? redact(call.action_label) : "";
  function toolHeader(parts: readonly Part[], results?: ReadonlyMap<string, ToolResultLink | undefined>) {
    const intents: string[] = [];
    let completed = 0, waiting = 0, failures = 0;
    let correlated = true;
    for (const part of parts) {
      if (part.kind !== "tool_call") continue;
      correlated &&= !!part.approval_key && part.action_label != null;
      const label = intent(part);
      if (label && label !== intents.at(-1)) intents.push(label);
      const result = part.approval_key && results?.get(part.approval_key);
      if (result) { completed++; if (resultFailure(part.name, result.part) !== undefined) failures++; }
      else if (part.approval_key && toolApprovals.has(part.approval_key)) waiting++;
    }
    return {intents, completed, failures, correlated, waiting: waiting > 0 && completed + waiting === parts.length};
  }
  function openToolOutput(result: ToolResultLink) {
    const node = root?.querySelector<HTMLElement>(`[data-unit="${CSS.escape(result.unit)}"] .tool-preview`);
    if (!(node instanceof HTMLDetailsElement)) return;
    node.open = true;
    node.querySelector("summary")?.focus({preventScroll: true});
    node.scrollIntoView({block: "nearest"});
    anchor(node);
  }

  /** A Work whose summary is the answer drawn right below it does not say it twice. */
  function sayingAnswer(row: Extract<Row, { kind: "work" }>, next: Row | undefined): boolean {
    if (next?.kind !== "final" || !row.summary) return false;
    const text = next.units.flatMap(({ parts }) => parts.flatMap(part => part.kind === "text" ? [part.text] : [])).join("\n\n");
    return text.replace(/\s+/g, " ").trim() === row.summary.replace(/\s+/g, " ").trim();
  }

  function completeAnswer(row: Extract<Row, { kind: "final" }>): string {
    if (row.units.some(({ origin, truncated }) => origin !== "durable" || truncated)) return "";
    return row.units.flatMap(({ parts }) => parts.flatMap(part => part.kind === "text" ? [part.text] : [])).join("\n\n");
  }

  /** Extract verified `preview.push` block references inside a Work row so pushed artifacts stay visible even when Work folds. */
  function workPreviewRefs(row: Extract<Row, { kind: "work" }>): PreviewBlockRef[] {
    if (!view.previewBlock) return [];
    const seen = new Set<string>();
    const refs: PreviewBlockRef[] = [];
    for (const unit of row.units) {
      for (const part of unit.parts) {
        if (part.kind !== "tool_result" || !part.preview) continue;
        const tool = resultTools.get(part)?.name ?? part.tool ?? undefined;
        const ref = previewBlockRef(tool, part.preview);
        if (!ref) continue;
        const key = `${ref.projectId}/${ref.topicId}/${ref.blockId}`;
        if (seen.has(key)) continue;
        seen.add(key);
        refs.push(ref);
      }
    }
    return refs;
  }

</script>

{#snippet problemBar(rowKey?: string)}
  {@const here = rowKey === undefined ? problems.length : problems.filter(problem => problem.row === rowKey).length}
  <div class="problem-filter" role="group" aria-label="Show tool results">
    <button type="button" class="tab" aria-pressed={filter === "all"} onclick={() => { filter = "all"; }}>all</button>
    <button type="button" class="tab" aria-pressed={filter === "problems"} onclick={() => { filter = "problems"; }}>problems <span class="count">{here}</span></button>
    <button type="button" aria-keyshortcuts="n" disabled={problems.length === 0} onclick={() => gotoProblem(1)}>[n] next problem</button>
  </div>
{/snippet}

{#snippet mark(running: boolean)}
  <WorkMark {running} />
{/snippet}

{#snippet present(part: Part, visible: boolean, markdown = false, running = false)}
  {#if part.kind === "text"}
    {#if markdown}<AnswerText text={part.text} streaming={running} />{:else}<p>{part.text}</p>{/if}
  {:else if part.kind === "quote"}
    <blockquote>{part.text}</blockquote>
  {:else if part.kind === "thinking"}
    <details class="thinking">
      <summary onclick={(event) => anchor(event.currentTarget)}>{@render mark(running)} {running ? "thinking…" : "thinking"}</summary>
      <p>{part.text}</p>
    </details>
  {:else if part.kind === "tool_call"}
    <p class="entry-muted">{part.name}</p>
  {:else if part.kind === "tool_result"}
    <ToolOutput {part} tool={resultTools.get(part)?.name} input={resultTools.get(part)?.input} {anchor} {visible} active={artifactActive}
      target={view.artifacts?.targets.get(part)} read={view.artifacts?.read} media={view.media} previewScope={view.previewScope} previewBlock={view.previewBlock} previewInteract={view.previewInteract} />
  {:else if part.kind === "image"}
    <ConversationImage {visible} active={artifactActive}
      target={view.images?.(part)} />
  {/if}
{/snippet}

{#snippet units(parts: readonly Unit[], visible: boolean, author?: Dtos["ConversationItem"], running = false, results?: ReadonlyMap<string, ToolResultLink | undefined>)}
  {#each parts as unit, index (unit.key)}
    {@const live = running && visible && artifactActive && unit.origin === "live"}
    {@const first = unit.parts[0]}
    {@const authored = unit.authoredItem ?? (index === 0 ? author : undefined)}
    <div class="conversation-unit" data-unit={unit.key} data-origin={unit.origin}>
      {#if unit.deferred}
        {@const locator = view.messages?.targets.get(unit.deferred)}
        {#key locator?.source.cursor.digest}
          <MessagePages {locator} read={view.messages?.read} active={visible && artifactActive} />
        {/key}
      {:else if first?.kind === "tool_call"}
        {@const summary = toolHeader(unit.parts, results)}
        {@const groupLive = running && visible && artifactActive && (unit.origin === "live" || summary.completed < unit.parts.length)}
        {#if filter === "all" || summary.failures > 0}
        <details class="tool-group">
          <summary class="dispatch-heading" class:failed={summary.failures > 0} class:done={summary.completed === unit.parts.length}
            onclick={(event) => anchor(event.currentTarget)}>
            {#if summary.waiting}<span aria-hidden="true">Ⅱ</span>{:else}{@render mark(groupLive)}{/if}
            <strong>{summary.waiting ? "waiting" : running && summary.completed < unit.parts.length ? "working" : summary.failures > 0 ? "failed" : "worked"}</strong>
            <span class="intents" class:multi={summary.intents.length > 1} title={summary.intents.join(" → ")}>
              <span class="trail">{#each summary.intents as label, i}<span class:latest={i === summary.intents.length - 1}>{i ? " → " : " · "}{label}</span>{/each}</span>
            </span>
            {#if summary.failures > 0}<span class="tool-count tool-failures" title="Failed tool calls">✗ {summary.failures} failed</span>{/if}
            {#if summary.correlated}<span class="tool-count" title="Recorded results / tool calls">{summary.completed}/{unit.parts.length}</span>
            {:else if unit.parts.length > 1}<span class="tool-count" title="Tool calls">×{unit.parts.length}</span>{/if}
          </summary>
          {#each unit.parts as part, partIndex}
            {@const request = part.kind === "tool_call" && part.approval_key ? toolApprovals.get(part.approval_key) : undefined}
            {#if part.kind === "tool_call"}
              {@const result = part.approval_key ? results?.get(part.approval_key) : undefined}
              {@const status = callStatus({ tool: part.name, result: result?.part, waiting: !!request, running, linked: !!part.approval_key })}
              {#if filter === "all" || status.tone === "bad"}
              <div class="tool-member" data-read-part={partIndex}>
                <span class="tool-state" data-tone={status.tone}>
                  <span aria-hidden="true">{status.glyph}</span> {status.word}
                </span>
                <span class="tool-info"><strong>{part.name}</strong>{#if intent(part) !== part.name}<span>{intent(part)}</span>{/if}{#if action(part)}<span class="tool-action">{action(part)}</span>{/if}
                  {#each inputRows(part.name, part.input) as row}<span class="tool-input"><span class="tool-input-label">{row.label}</span> <code>{row.value}</code></span>{/each}</span>
                {#if result && (result.part.preview || view.artifacts?.targets.has(result.part))}
                  <button class="tool-output-link" type="button" title="Go to recorded output" aria-label={"Go to output for " + part.name}
                    onclick={() => openToolOutput(result)}>↳</button>
                {/if}
                {#if request && approvals}
                  {@const displayed = approvals}
                  <button type="button" class="tool-approval" aria-label={`Review approval for ${part.name}`}
                    title="Review approval" disabled={displayed.reading || displayed.sending}
                    onclick={(event) => reviewApproval(displayed, request, event.currentTarget, "tool")}>◇</button>
                {/if}
              </div>
              {/if}
            {:else}{@render present(part, visible)}{/if}
          {/each}
        </details>
        {/if}
      {:else}
        {#each unit.parts as part, partIndex}
          {@const revert = authored && partIndex === 0 && view.history?.canRevert(authored)}
          {@const problem = problemKeys.has(problemKey(unit.key, partIndex)) ? problemKey(unit.key, partIndex) : undefined}
          {#if filter === "problems" && part.kind === "tool_result" && !problem}
            <!-- filtered -->
          {:else if authored && partIndex === 0 && (revert || view.history?.canForkBefore(authored))}
            <div class="authored-first" data-read-part={partIndex}>
              <button type="button" class="history-turn" aria-label={revert ? "Review revert to before this turn" : "Fork this turn"}
                title={revert ? "Review revert" : "Fork this turn"} onclick={(event) => view.history?.review(authored, event.currentTarget)}>{revert ? "↶" : "⑂"}</button>
              {@render present(part, visible)}
            </div>
          {:else}<div class="read-part" data-read-part={partIndex} data-problem={problem}>{@render present(part, visible, unit.assistantText, live && !unit.thinkingDone && partIndex === unit.parts.length - 1)}</div>{/if}
        {/each}
      {/if}
      {#if unit.truncated}<small class="entry-muted">Preview clipped</small>{/if}
    </div>
  {/each}
{/snippet}

<svelte:window onkeydown={transcriptKey} />
<section bind:this={root} class="transcript" onmousedowncapture={readUnit} onclickcapture={readUnit} oncontextmenu={reviewTurn} aria-label="Conversation" aria-busy={view.loading}>
  {#if selection}<div class="selection-tools"><button type="button" onmousedown={e => e.preventDefault()} onclick={quoteSelection}>Quote selection</button></div>{/if}
  <!-- Session actions: one fixed bar above the scrolling document, as the terminal keeps them in its header and input frame, never inside the transcript. -->
  <div class="transcript-nav" role="toolbar" aria-label="Session actions">
    {#if toolNotice}<small role="status">{toolNotice}</small>{/if}
    {#if view.rows.length}<TranscriptReader bind:this={reader} rows={view.rows} active={artifactActive} artifacts={view.artifacts} />{/if}
    {#if view.history}<button type="button" class="command-action" data-command="revert" onclick={openTurns}>Revert to a user turn</button>{/if}
    {#if view.operator}<OperatorPanels target={view.operator} />{/if}
    {#if view.fork}
      <button type="button" data-command="fork" aria-label="Fork Session" title="Fork Session" disabled={view.loading}
        onclick={(event) => view.fork?.(event.currentTarget)}><span aria-hidden="true">⑂</span><span class="bar-label">fork</span></button>
    {/if}
    {#if view.branches}
      <button type="button" aria-label="Branches" title="Branches" disabled={view.loading}
        onclick={(event) => view.branches?.(event.currentTarget)}><span aria-hidden="true">⑂</span><span class="bar-label">branches</span></button>
    {/if}
    {#if view.rows.length || !view.readProblem}
      <button type="button" aria-label="Refresh conversation" title="Refresh conversation"
        onclick={refresh} disabled={view.loading}><span aria-hidden="true">↻</span><span class="bar-label">refresh</span></button>
    {/if}
  </div>
  {#if view.hasEarlier}
    <!-- The row keeps its height while older history is read: the sweep replaces the label in place, so nothing below it moves. -->
    <button type="button" class="earlier" onclick={loadEarlier} disabled={view.loading} aria-busy={view.loading}>
      {#if view.loading}<span class="loading-mark" aria-hidden="true"></span><span role="status">Reading history…</span>
      {:else}<span aria-hidden="true">↑</span> {view.readProblem ? "Retry earlier" : "Earlier"}{/if}
    </button>
  {/if}

  {#if view.rows.length === 0 && !view.inheritedLogs?.targets.length}
    {#if view.readProblem}
      <div class="transcript-placeholder read-problem">
        <div role="alert"><strong>Could not open conversation</strong><p>{view.readProblem}</p></div>
        <button type="button" onclick={refresh}>Retry</button>
      </div>
    {:else if view.loading}
      <ViewLoading title="Conversation" phase="Reading history" />
    {:else}
      <div class="transcript-empty">
        <p class="transcript-placeholder" role="status">{view.placeholder}</p>
        {#if view.placeholder === "No messages yet"}
          <div class="empty-starters" role="group" aria-label="Suggested prompts">
            {#each emptyStarters as item (item.label)}
              <button type="button" onclick={() => fillComposer(item.prompt)}>{item.label}</button>
            {/each}
          </div>
        {/if}
      </div>
    {/if}
  {:else}
    {#if view.readProblem}<p class="entry-muted earlier-problem" role="alert">{view.readProblem}</p>{/if}
    {#if view.diffs?.clipped}<p class="entry-muted" role="status">Some Work diffs are outside the read limit.</p>{/if}
    {#if view.logs?.clipped}<p class="entry-muted" role="status">Some Work logs are outside the read limit.</p>{/if}
    <div class="transcript-items">
      {#if filter === "problems" && problems.length === 0}
        <div class="entry">{@render problemBar()}<small role="status">No failed tool results.</small></div>
      {/if}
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
        {#if row.kind === "work" && filter === "problems" && !problemRows.has(row.key)}
          <!-- filtered -->
        {:else if row.kind === "work" && !row.folded && row.units.length > 0}
          <!-- Before the first final-answer preview the steps stream flat, in order; Work appears with the answer (flow_view/live.rs). -->
          <article data-conversation-item data-reading-key={row.key} class="entry work-flat">
            {#if problemRows.has(row.key)}{@render problemBar(row.key)}{/if}
            {@render units(row.units, true, undefined, row.running, row.results)}
          </article>
        {:else if row.kind === "work"}
          {@const lease = leaseKey(row.lease)}
          {@const expanded = isOpen(row)}
          {@const pushedPreviews = !expanded && filter === "all" ? workPreviewRefs(row) : []}
          <WorkFold {row} hideSummary={sayingAnswer(row, view.rows[index + 1])} open={expanded} active={artifactActive} failed={problems.filter(problem => problem.row === row.key).length}
            patches={view.diffs?.targets.get(lease) ?? []} readDiff={view.diffs?.read}
            logs={view.logs?.targets.get(lease) ?? []} readLog={view.logs?.read} usage={view.usage?.(row.lease)} workflow={view.workflow?.(row.lease)}
            {anchor} {workflowReview} toggle={(node) => toggle(row, node)}>
            {#snippet children(visible)}{#if problemRows.has(row.key)}{@render problemBar(row.key)}{/if}{@render units(row.units, visible, undefined, row.running, row.results)}{/snippet}
          </WorkFold>
          {#if pushedPreviews.length > 0 && view.previewBlock}
            <div class="work-preview-shelf" data-conversation-item>
              {#each pushedPreviews as ref (`${ref.projectId}/${ref.topicId}/${ref.blockId}`)}
                <PreviewCard {ref} scope={view.previewScope} read={view.previewBlock} interact={view.previewInteract} active={artifactActive} visible={true} />
              {/each}
            </div>
          {/if}
        {:else if row.kind === "final"}
          {@const answer = view.bring ? completeAnswer(row) : ""}
          <article data-conversation-item data-reading-key={row.key} class="entry final">
            {#if answer.trim()}
              <button type="button" class="bring-answer" aria-label="Bring answer to source" title="Bring answer to source"
                onclick={() => view.bring?.(answer)}>↩</button>
            {/if}
            {@render units(row.units, true, undefined, true)}
          </article>
        {:else if row.kind === "delivery"}
          <article data-conversation-item data-reading-key={row.key} class="entry">
            <details class="delivery-card" data-delivery-kind={row.delivery.kind}>
              <summary>
                <span class="delivery-glyph" aria-hidden="true">{row.delivery.kind === "child" ? "↳" : row.delivery.kind === "process" ? "⚙" : row.delivery.kind === "preview" ? "▣" : "◎"}</span>
                <span class="delivery-label">{row.delivery.label}</span>
                {#if row.delivery.time}<span class="delivery-time">{row.delivery.time}</span>{/if}
              </summary>
              <div class="delivery-body">
                {#if row.delivery.kind === "child"}<AnswerText text={row.delivery.body} />
                {:else}<pre>{row.delivery.body}</pre>{/if}
              </div>
            </details>
          </article>
        {:else}
          {@const body = row.item.body}
          {#if body.kind === "deferred"}
            <article data-conversation-item data-reading-key={row.key} class="entry">{@render units(row.units, true)}</article>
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
<dialog bind:this={turns} class="turn-picker" aria-label="Revert to a user turn" onclose={() => { if (!turns.open) pickTurn = false; }}>
  {#if pickTurn}
    <header><strong>Revert to a user turn</strong><button aria-label="Close" onclick={() => turns.close()}>×</button></header>
    <input aria-label="Find a loaded user turn" placeholder="Find a loaded user turn…" bind:value={turnQuery} />
    {#each historyTurns as turn}
      <button class="turn" onclick={e => reviewPicked(turn.item, e.currentTarget)}>{turn.text}</button>
    {:else}<p>No matching user turns in the loaded history.</p>{/each}
  {/if}
</dialog>

<style>
  .read-part { display: contents; }
  .work-preview-shelf { display: grid; gap: .5rem; min-width: 0; }
  .turn-picker { background: var(--bg); color: var(--fg); border: 1px solid var(--console-border); width: min(68ch,95vw); max-height: 75dvh; overflow: auto; }
  .turn-picker header { display: flex; justify-content: space-between; align-items: center; }
  .turn { display: block; width: 100%; text-align: start; text-overflow: ellipsis; overflow: hidden; white-space: nowrap; border: 0; }
  .selection-tools { position: sticky; top: calc(var(--row-h) + .25lh); z-index: 2; height: 0; text-align: end; }
  .selection-tools button { background: var(--bg); color: var(--accent); }
  .transcript {
    inline-size: 100%;
    min-inline-size: 0;
    min-block-size: 100%;
    margin-inline: auto;
    display: flex;
    flex-direction: column;
  }

  /* Session actions stay where they are while the document scrolls under them: one flat bar, equal text buttons
     (glyph and label), hover is the Work hover block as in the terminal (work_hover_bg). Below 80 columns only the glyphs show. */
  .transcript-nav {
    position: sticky;
    /* The scroll area pads its top; the bar sticks to the real edge, so the text scrolls under it, not above it. */
    inset-block-start: calc(-1 * var(--content-pad, 0px));
    margin-block-start: calc(-1 * var(--content-pad, 0px));
    padding-block-start: var(--content-pad, 0px);
    z-index: 3;
    display: flex;
    align-items: stretch;
    justify-content: flex-end;
    min-block-size: calc(var(--row-h) + var(--content-pad, 0px));
    background: var(--surface);
  }
  .transcript-nav > small { align-self: center; margin-inline-end: auto; color: var(--warn); }
  .transcript-nav :global(button:not(.command-action)) {
    display: inline-flex;
    align-items: center;
    gap: 1ch;
    min-block-size: var(--row-h);
    /* Every button is the same width: the longest label ("branches") plus its glyph and padding fits. */
    inline-size: 14ch;
    justify-content: center;
    padding: 0 1ch;
    border: 0;
    background: transparent;
    color: var(--muted);
    font: var(--fs-xs) var(--atman-mono);
  }
  .transcript-nav :global(button:not(.command-action):not(:disabled):is(:hover, :focus-visible)) { background: var(--work-hover); color: var(--fg); }
  @media (width < 624px) {
    .transcript-nav :global(.bar-label) { display: none; }
    /* Glyphs only: still equal, and a 44px touch target. */
    .transcript-nav :global(button:not(.command-action)) { inline-size: 44px; }
  }

  .fork-origin {
    display: flex;
    align-items: center;
    gap: .4rem;
    margin-block-end: .65rem;
    color: var(--muted);
    font-size: var(--fs-xs);
  }
  .fork-origin button {
    padding: .05rem .4rem;
    color: inherit;
  }
  .fork-logs {
    padding-inline: .55rem;
    color: var(--muted);
    margin-block-end: .65rem;
    font-size: var(--fs-xs);
  }
  .fork-logs summary { cursor: pointer; }
  .fork-logs summary span { margin-inline-start: .3rem; }
  .fork-logs > button { margin-block-start: .35rem; padding: .25rem .55rem; }

  /* Older history loads in the document flow, above the first turn. */
  .earlier { align-self: flex-start; display: inline-flex; align-items: center; min-block-size: var(--row-h); margin-block-end: .35rem; padding: 0 1.5ch; border: 0; background: transparent; color: var(--muted); font: var(--fs-xs) var(--atman-mono); }
  .earlier:not(:disabled):is(:hover, :focus-visible) { background: var(--work-hover); color: var(--fg); }
  .problem-filter { display: flex; flex-wrap: wrap; gap: 1ch; margin-block-end: .5lh; font: var(--fs-xs) var(--atman-mono); }
  .problem-filter button { border: 0; border-radius: 0; min-block-size: var(--row-h); padding-inline: 2ch; color: var(--muted); font: inherit; }
  .problem-filter button:not(:disabled):hover { color: var(--fg); }
  .problem-filter .count { margin-inline-start: 1ch; color: var(--danger); }
  .work-flat { display: grid; gap: .4rem; }

  .earlier span {
    margin-inline-end: 0.2ch;
  }

  .transcript-empty {
    margin: auto;
    display: grid;
    justify-items: center;
    gap: 0.9rem;
    padding: 1.5rem 1rem;
    max-inline-size: min(46ch, 100%);
  }

  .transcript-placeholder {
    align-self: center;
    margin-block: 0;
    color: var(--muted);
    text-align: center;
    font: var(--fs-xs)/1.6 var(--atman-mono);
  }

  .empty-starters {
    display: flex;
    flex-wrap: wrap;
    justify-content: center;
    gap: 0.45rem;
  }

  .empty-starters button {
    padding: 0.35rem 1ch;
    border: 0;
    border-inline-start: 2px solid var(--line);
    background: var(--band);
    color: var(--fg);
    font: var(--fs-xs) var(--atman-mono);
  }

  .empty-starters button:hover,
  .empty-starters button:focus-visible {
    background: var(--hover);
    border-inline-start-color: var(--accent);
  }

  .read-problem { display: grid; justify-items: center; gap: .75rem; padding-inline: 1rem; }
  .read-problem strong { color: var(--fg); }
  .read-problem p, .earlier-problem { margin: .3rem 0; }

  .transcript-items {
    display: grid;
    align-content: start;
    padding-block-start: .65rem;
    gap: .7lh;
  }

  .entry {
    min-inline-size: 0;
    margin: 0;
    padding-inline: 2ch;
    font: var(--fs)/1.6 var(--atman-mono);
    overflow-wrap: anywhere;
    contain: style;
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
    font-size: var(--fs-xs);
  }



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
    font: var(--fs-xs)/1.45 var(--atman-mono);
  }

  .thinking summary::-webkit-details-marker,
  .tool-group summary::-webkit-details-marker {
    display: none;
  }

  .thinking summary:hover,
  .tool-group summary:hover {
    background: var(--hover);
  }

  .thinking summary :global(.braille) {
    margin-inline-end: 0.25rem;
    color: var(--success, var(--accent));
  }

  .thinking p {
    margin-block: 0.35rem 0.55rem;
  }

  .tool-group { padding: 0; border: 0; background: var(--work-bg); }
  .tool-group .dispatch-heading {
    display: flex; align-items: baseline; gap: 1ch; min-width: 0; padding: 1lh 2ch; font: inherit;
    background: var(--work-bg); color: var(--work-title);
  }
  .tool-group .dispatch-heading:is(:hover,:focus-visible) { background: var(--work-hover); }
  .dispatch-heading > strong { flex: none; }
  .dispatch-heading .intents { flex: 1; min-width: 0; overflow: hidden; white-space: pre; display: flex; }
  .intents:not(.multi) .trail { min-width: 0; overflow: hidden; text-overflow: ellipsis; }
  .intents.multi { justify-content: flex-end; }
  .intents.multi .trail { flex: none; min-width: 100%; text-align: start; }
  .delivery-card { border-inline-start: 2px solid var(--accent); background: var(--work-bg); padding: 0.25rem 0.75rem; }
  .delivery-card summary { display: flex; align-items: baseline; gap: 1ch; list-style: none; cursor: pointer; padding: 0.35rem 0.25rem; font: var(--fs-xs)/1.45 var(--atman-mono); color: var(--work-title); }
  .delivery-card summary::-webkit-details-marker { display: none; }
  .delivery-card summary:is(:hover, :focus-visible) { background: var(--work-hover); }
  .delivery-glyph { color: var(--accent); flex: none; }
  .delivery-label { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .delivery-time { flex: none; color: var(--muted); font-variant-numeric: tabular-nums; }
  .delivery-body { padding: 0.35rem 0.25rem 0.5rem 2ch; }
  .delivery-body pre { margin: 0; white-space: pre-wrap; overflow-wrap: anywhere; font: var(--fs-xs)/1.45 var(--atman-mono); color: var(--muted); }
  .intents .latest { color: var(--fg); font-weight: bold; }
  .dispatch-heading.done :global(.braille) { color: var(--success); }
  .dispatch-heading.failed :global(.braille), .tool-failures { color: var(--danger); }
  .tool-state { flex: none; min-inline-size: 11ch; white-space: nowrap; }
  .tool-state[data-tone="ok"] { color: var(--success); }
  .tool-state[data-tone="bad"] { color: var(--danger); }
  .tool-state[data-tone="run"] { color: var(--accent); }
  .tool-state[data-tone="wait"] { color: var(--warn); }
  .tool-state[data-tone="idle"] { color: var(--muted); }
  .tool-count { flex: none; font-variant-numeric: tabular-nums; }
  .tool-member { display: flex; align-items: baseline; gap: 1ch; padding: .3lh 2ch; min-block-size: var(--row-h); }
  .tool-info { display: flex; align-items: baseline; flex: 1; flex-wrap: wrap; gap: 0 2ch; min-width: 0; overflow-wrap: anywhere; }
  .tool-action { color: var(--faint); }
  .tool-input { flex-basis: 100%; min-width: 0; font-size: var(--fs-xs); color: var(--muted); }
  .tool-input code { font: inherit; color: var(--fg); white-space: pre-wrap; }
  .tool-input-label { color: var(--faint); display: inline-block; min-inline-size: 8ch; }
  .tool-output-link { background: transparent; border: 0; padding: 0 1ch; color: var(--accent); cursor: pointer; }
  .tool-output-link:is(:hover,:focus-visible) { background: var(--work-hover); }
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



</style>

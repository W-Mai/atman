<script lang="ts">
  import { onDestroy } from "svelte";
  import { ClientError, type Dtos } from "../src/index.ts";
  import { safeText } from "./tool-safe.ts";
  import { buildCard, resolveTool } from "./tool-card.ts";
  import { resultStatus } from "./tool-status.ts";
  import ToolCard from "./ToolCard.svelte";
  import MediaFile from "./MediaFile.svelte";
  import PreviewCard from "./PreviewCard.svelte";
  import { mediaFiles, type ReadMedia } from "./media-files.ts";
  import { previewBlockRef, type InteractPreviewBlock, type ReadPreviewBlock } from "./preview-blocks.ts";
  import { describeArtifact, type ArtifactTarget, type OutputPage, type ReadArtifact } from "./tool-output.ts";

  type Progress = Extract<Dtos["ReadConversationArtifactResponse"], { state: "verifying" }>;
  type Notice = { text: string; retry: boolean };

  let { part, tool, input, target, read, media, previewScope, previewBlock, previewInteract, active, visible, anchor }: {
    part: Extract<Dtos["ConversationPart"], { kind: "tool_result" }>;
    /** Name of the call this result belongs to, when the transcript links them. */
    tool?: string | undefined;
    /** The audited input of that call (path, pattern), when the daemon sent it. */
    input?: Readonly<Record<string, unknown>> | undefined;
    target: ArtifactTarget | undefined;
    read: ReadArtifact | undefined;
    /** Reads a saved media file. Only operator tokens have it. */
    media?: ReadMedia | undefined;
    /** Flow-scoped cache namespace so capability tokens never bleed across sessions/hosts. */
    previewScope?: string | undefined;
    /** Reads a pushed `preview.push` block inline in the conversation stream. */
    previewBlock?: ReadPreviewBlock | undefined;
    /** Dispatches validated `preview.push` interactive control actions back to the Flow inbox. */
    previewInteract?: InteractPreviewBlock | undefined;
    active: boolean;
    visible: boolean;
    anchor: (node: HTMLElement) => void;
  } = $props();

  // A card is the result itself, so it is open; the raw text of a full output is read on request.
  let open = $state(true);
  const name = $derived(resolveTool(tool, part.preview, part.tool));
  const status = $derived(resultStatus(name, part));
  const card = $derived(part.preview ? buildCard(name, { failed: part.failed, preview: part.preview, clipped: part.preview_truncated === true, tool: part.tool, soft_failed: part.soft_failed }, input as Record<string, unknown> | undefined) : undefined);
  const files = $derived(media ? mediaFiles(name, part.preview) : []);
  const previewRef = $derived(previewBlock ? previewBlockRef(name, part.preview) : undefined);
  let full = $state(false);
  let page = $state.raw<OutputPage>();
  let notice = $state.raw<Notice>();
  let pending = $state.raw<AbortController>();
  let progress = $state.raw<Progress>();
  let region = $state<HTMLDivElement>();
  let heading = $state<HTMLElement>();
  let modeButton = $state<HTMLButtonElement>();
  let source: ArtifactTarget | undefined;
  let observation: AbortController | undefined;
  let offsets = [0];
  let position = $state(0);
  let failed = $state.raw<{ index: number; offset: number }>();
  const targetKey = $derived(target?.key);
  // Control codes and credentials never reach the page, in the preview or in a full-output page.
  const shown = $derived(safeText((full ? page?.content ?? part.preview : part.preview) ?? ""));
  const number = new Intl.NumberFormat();

  function stop(): void {
    observation?.abort();
    observation = undefined;
    pending = undefined;
    progress = undefined;
  }

  function reset(): void {
    stop();
    full = false;
    page = undefined;
    notice = undefined;
    source = undefined;
    failed = undefined;
    offsets = [0];
    position = 0;
  }

  $effect(() => {
    if (open && visible && targetKey !== undefined) return reset;
  });
  $effect(() => {
    if (!active) {
      const reading = pending !== undefined;
      stop();
      if (reading) notice = { text: "Reading paused.", retry: true };
    }
  });
  onDestroy(stop);

  async function load(index: number, offset: number): Promise<void> {
    if (!open || !visible || !active || pending || !target || !read || !heading) return;
    const captured = source ?? target;
    const controller = observation ??= new AbortController();
    const current = () => pending === controller && !controller.signal.aborted &&
      open && visible && active && targetKey === captured.key;
    anchor(heading);
    source = captured;
    pending = controller;
    full = true;
    notice = undefined;
    failed = { index, offset };
    try {
      const result = await read(captured, offset, controller.signal, value => {
        if (current()) progress = value;
      });
      if (!current()) return;
      if (result.state !== "ready") {
        notice = describeArtifact(result);
        return;
      }
      if (result.total_bytes !== captured.bytes) {
        notice = { text: "Output size changed.", retry: false };
        return;
      }
      position = index;
      if (offsets[index] !== offset) offsets = [...offsets.slice(0, index), offset];
      page = result;
      failed = undefined;
      if (region) region.scrollTop = 0;
    } catch (error) {
      if (!current()) return;
      notice = error instanceof ClientError && error.kind === "capability"
        ? { text: "Full output is unavailable on this host.", retry: false }
        : { text: "Could not read output.", retry: true };
    } finally {
      if (pending === controller) {
        pending = undefined;
        progress = undefined;
      }
    }
  }

  function showPreview(): void {
    if (heading) anchor(heading);
    reset();
  }
</script>

{#if part.preview || target}
  <details class="tool-preview" bind:open>
    <summary bind:this={heading} onclick={(event) => anchor(event.currentTarget)}>
      <span class="state" data-tone={status.tone}><span aria-hidden="true">{status.glyph}</span> {status.word}</span>
      <span>{name ?? "result"}</span>
      {#if part.preview_truncated}
        <span class="clipped" title="Preview clipped" aria-hidden="true">…</span>
        <span class="visually-hidden"> (preview clipped)</span>
      {/if}
    </summary>
    {#if target}
      <div class="tool-output-bar">
        <button bind:this={modeButton} type="button" aria-disabled={!full && !active}
          onclick={() => { if (full) showPreview(); else void load(0, 0); }}>{full ? "Preview" : "Full output"}</button>
        {#if full}
          <span class="tool-output-status" role={progress ? undefined : "status"}>
            {#if progress}
              <progress aria-label="Verifying output" value={progress.verified_bytes} max={progress.total_bytes}></progress>
              {Math.floor(100 * progress.verified_bytes / progress.total_bytes)}%
            {:else if pending}<span class="loading-mark" style="--travel: 2" aria-hidden="true"></span>Reading…
            {:else if page}{number.format(page.offset + Number(page.content.length > 0))}–{number.format(page.next_offset)} / {number.format(page.total_bytes)} B
            {/if}
          </span>
          <button type="button" aria-label="Previous output page" title="Previous page"
            aria-disabled={!active || !!pending || position === 0}
            onclick={() => { if (position > 0) void load(position - 1, offsets[position - 1]!); }}>‹</button>
          <button type="button" aria-label="Next output page" title="Next page"
            aria-disabled={!active || !!pending || !page?.has_more}
            onclick={() => { if (page?.has_more) void load(position + 1, page.next_offset); }}>›</button>
        {:else}
          <span>{number.format(target.bytes)} B</span>
        {/if}
      </div>
    {/if}
    {#if full && notice}
      <div class="tool-output-notice">
        <span role="status">{notice.text}</span>
        {#if notice.retry && failed}
          <button type="button" aria-disabled={!active || !!pending}
            onclick={() => {
              if (!active || pending || !failed) return;
              modeButton?.focus({ preventScroll: true });
              void load(failed.index, failed.offset);
            }}>Retry</button>
        {/if}
      </div>
    {/if}
    {#if previewRef && previewBlock && !full}
      {#key `${previewScope ?? ""}:${previewRef.projectId}/${previewRef.topicId}/${previewRef.blockId}`}
        <PreviewCard ref={previewRef} scope={previewScope} read={previewBlock} interact={previewInteract} {active} {visible} />
      {/key}
    {:else if card && !full}
      <ToolCard {card} />
      {#if media}{#each files as file (file.name)}<MediaFile {file} read={media} {active} {visible} />{/each}{/if}
    {:else if full || !part.preview}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex (The bounded output region supports keyboard scrolling.) -->
      <div bind:this={region} class="tool-preview-text" class:full role="region"
        aria-label="Tool output" aria-busy={pending !== undefined} tabindex="0">
        <pre>{shown}</pre>
      </div>
    {/if}
  </details>
{:else}
  <p class="clipped">{part.failed ? "Tool failed" : "Tool completed"}</p>
{/if}

<style>
  .clipped { color: var(--muted); font-size: var(--fs-xs); }
  .state { margin-inline-end: 1ch; }
  .state[data-tone="ok"] { color: var(--success); }
  .state[data-tone="bad"] { color: var(--danger); }
  .tool-preview {
    padding: 0.2rem 0.75rem;
    border-inline-start: 1px dashed var(--line);
    color: var(--muted);
  }
  summary {
    cursor: pointer;
    padding: 0.2rem 0.35rem;
    font: var(--fs-xs)/1.45 var(--atman-mono);
  }
  summary:hover { background: var(--hover); }
  .tool-output-bar, .tool-output-notice {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 0.25rem 0.45rem;
    font: var(--fs-xs)/1.4 var(--atman-mono);
  }
  .tool-output-bar > span { flex: 1; }
  .tool-output-status { display: flex; align-items: center; gap: 0.4rem; }
  progress { inline-size: min(5rem, 100%); block-size: 0.4rem; accent-color: var(--accent); }
  .tool-output-notice { color: var(--warn); padding-block: 0.25rem; }
  button {
    min-block-size: 1.65rem;
    padding-inline: 0.55rem;
    border: 1px solid transparent;
    color: var(--fg);
    background: var(--surface);
    font: inherit;
    cursor: pointer;
  }
  button[aria-disabled="true"] { opacity: 0.5; cursor: default; }
  button:not([aria-disabled="true"]):is(:hover, :focus-visible) { border-color: var(--accent); }
  .tool-preview-text {
    box-sizing: border-box;
    max-block-size: 14rem;
    overflow: auto;
    overscroll-behavior-x: contain;
    overscroll-behavior-y: auto;
    margin-block: 0.2rem 0.4rem;
    padding: 0.55rem 0.65rem;
    border: 1px solid var(--line);
    background: var(--surface);
    color: var(--fg);
  }
  .tool-preview-text.full { block-size: 14rem; }
  .tool-preview-text:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
  pre {
    margin: 0;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    font: var(--fs-xs)/1.5 var(--atman-mono);
  }
</style>

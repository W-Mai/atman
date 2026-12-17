<script lang="ts">
  import { onDestroy, untrack } from "svelte";
  import {
    downloadDiagramSvg,
    inlineStageHeight,
    mountMermaidStage,
    type DiagramMode,
    type DiagramStageHandle,
    type DiagramStageState,
    type DiagramZoomAction,
  } from "./diagram-renderer.ts";

  let {
    source,
    dark,
    mode = "inline",
    title = "mermaid",
    showHeader = true,
    onexpand,
    onnodeclick,
  }: {
    source: string;
    dark: boolean;
    mode?: DiagramMode;
    title?: string;
    showHeader?: boolean;
    onexpand?: (() => void) | undefined;
    onnodeclick?: ((node: { nodeId: string; label: string }) => void) | undefined;
  } = $props();

  let host = $state<HTMLDivElement>();
  let stage: DiagramStageHandle | undefined;
  let stageState = $state.raw<DiagramStageState>({ status: "loading" });
  let showSource = $state(false);
  let copied = $state(false);
  let copyTimer: ReturnType<typeof setTimeout> | undefined;

  const scaleLabel = $derived(stageState.status === "ready" ? `${Math.round(stageState.scale * 100)}%` : "100%");
  const stageHeight = $derived(
    mode === "fullscreen"
      ? undefined
      : stageState.status === "ready"
        ? `${inlineStageHeight(stageState.height)}px`
        : "220px",
  );

  $effect(() => {
    if (!host) return;
    const handle = mountMermaidStage(host, {
      source: untrack(() => source),
      dark: untrack(() => dark),
      mode,
      onState(next) { stageState = next; },
      onNodeClick(node) { onnodeclick?.(node); },
    });
    stage = handle;
    return () => {
      if (stage === handle) stage = undefined;
      handle.destroy();
    };
  });

  $effect(() => {
    stage?.update(source, dark);
  });

  onDestroy(() => {
    if (copyTimer) clearTimeout(copyTimer);
  });

  function zoom(action: DiagramZoomAction) {
    stage?.zoom(action);
  }

  async function copySource() {
    try {
      await navigator.clipboard.writeText(source);
      copied = true;
      if (copyTimer) clearTimeout(copyTimer);
      copyTimer = setTimeout(() => { copied = false; }, 1600);
    } catch { /* Clipboard optional. */ }
  }

  async function exportSvg() {
    try {
      const svg = await stage?.exportSvg();
      if (svg) downloadDiagramSvg(svg);
    } catch { /* Export optional. */ }
  }
</script>

<div class="mermaid-viewer" class:fullscreen={mode === "fullscreen"}>
  {#if showHeader}
    <div class="mermaid-bar">
      <span class="mermaid-title">◇　{title}</span>
      <span class="mermaid-controls">
        {#if stageState.status === "ready"}
          <button type="button" onclick={() => zoom("out")} aria-label="Zoom out" title="Zoom out">−</button>
          <span class="mermaid-scale" aria-live="polite">{scaleLabel}</span>
          <button type="button" onclick={() => zoom("in")} aria-label="Zoom in" title="Zoom in">+</button>
          <button type="button" onclick={() => zoom("fit")} aria-label="Fit diagram" title="Fit diagram">Fit</button>
          <button type="button" onclick={() => zoom("reset")} aria-label="Reset zoom" title="Actual size">1:1</button>
        {/if}
        {#if mode === "inline"}
          <button type="button" aria-pressed={showSource} onclick={() => { showSource = !showSource; }}>
            {showSource ? "Diagram" : "Source"}
          </button>
        {/if}
        <button type="button" onclick={copySource}>{copied ? "Copied" : "Copy"}</button>
        {#if stageState.status === "ready"}
          <button type="button" onclick={exportSvg} title="Download SVG">SVG</button>
        {/if}
        {#if onexpand}
          <button type="button" onclick={onexpand} aria-label="Expand Mermaid diagram" title="Expand diagram">⤢</button>
        {/if}
      </span>
    </div>
  {/if}

  <div class="mermaid-stage-wrap" class:hidden={showSource || stageState.status === "error"} style:height={stageHeight}>
    <div class="mermaid-host" bind:this={host}></div>
    {#if stageState.status === "loading"}
      <div class="mermaid-status" role="status">Rendering diagram…</div>
    {/if}
  </div>

  {#if stageState.status === "error"}
    <div class="mermaid-error" role="status">Mermaid syntax error: {stageState.message}</div>
  {/if}

  {#if showSource || stageState.status === "error"}
    <pre class="mermaid-source"><code>{source}</code></pre>
  {/if}
</div>

<style>
  .mermaid-viewer { display: grid; grid-template-rows: auto minmax(0, 1fr); min-width: 0; background: var(--code-bg); border: 1px solid var(--line); }
  .mermaid-viewer.fullscreen { height: 100%; border: 0; }
  .mermaid-bar { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: .5ch 1ch; padding: .3lh 1ch .3lh 1.5ch; border-bottom: 1px solid var(--line); color: var(--muted); font-size: var(--fs-xs); user-select: none; }
  .mermaid-title { color: var(--heading); }
  .mermaid-controls { display: flex; flex-wrap: wrap; align-items: center; gap: .25ch; }
  .mermaid-controls button { padding: .1lh .7ch; border: 0; border-radius: 0; background: transparent; color: var(--muted); font: inherit; cursor: pointer; }
  .mermaid-controls button:is(:hover, :focus-visible), .mermaid-controls button[aria-pressed="true"] { color: var(--accent); background: var(--work-hover); }
  .mermaid-scale { min-inline-size: 5ch; text-align: center; color: var(--fg); }
  .mermaid-stage-wrap { position: relative; min-height: 180px; width: 100%; overflow: hidden; background: var(--code-bg); }
  .mermaid-viewer.fullscreen .mermaid-stage-wrap { height: 100%; min-height: 0; }
  .mermaid-stage-wrap.hidden { display: none; }
  .mermaid-host { width: 100%; height: 100%; }
  .mermaid-host :global(iframe.diagram-stage) { display: block; width: 100%; height: 100%; border: 0; background: transparent; }
  .mermaid-status { position: absolute; inset: 0; display: grid; place-items: center; color: var(--muted); font-size: var(--fs-xs); pointer-events: none; }
  .mermaid-error { padding: .5lh 1.5ch; border-bottom: 1px solid var(--line); color: var(--danger); font-size: var(--fs-xs); background: var(--panel); }
  .mermaid-source { margin: 0; padding: .75lh 1.5ch; overflow: auto; max-height: 24lh; background: var(--code-bg); font-size: var(--fs-xs); white-space: pre; }
</style>

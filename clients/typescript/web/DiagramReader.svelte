<script lang="ts">
  import { tick } from "svelte";
  import MermaidViewer from "./MermaidViewer.svelte";

  let { source, dark, close, onnodeclick, notice }: {
    source: string;
    dark: boolean;
    close: () => void;
    onnodeclick?: ((node: { nodeId: string; label: string }) => void) | undefined;
    notice?: { tone: "ok" | "error"; text: string } | undefined;
  } = $props();
  let dialog: HTMLDialogElement;
  let viewport: HTMLDivElement;
  let split = $state(false);
  let numbers = $derived(Array.from({ length: source.replace(/\n$/, "").split("\n").length }, (_, i) => i + 1).join("\n"));

  $effect(() => {
    dialog.showModal();
    viewport.focus({ preventScroll: true });
    return () => dialog.close();
  });

  function keys(event: KeyboardEvent) {
    if (event.target !== viewport || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey || event.key !== "Tab") return;
    event.preventDefault();
    split = !split;
    // After selecting the layout, Tab from the control continues through the dialog.
    void tick().then(() => dialog.querySelector<HTMLButtonElement>("[data-split]")?.focus());
  }
</script>

<dialog bind:this={dialog} aria-label="Mermaid diagram" onclose={close} onkeydown={keys}>
  <header>
    <strong>◇　Mermaid diagram</strong>
    <div class="header-actions">
      {#if notice}
        <span class="notice" data-tone={notice.tone} role="status">{notice.text}</span>
      {/if}
      <span class="hint">Drag to pan · Scroll to zoom · Double-click to fit</span>
      <button type="button" data-split aria-pressed={split} onclick={() => { split = !split; }}>
        {split ? "Diagram only" : "Split source"}
      </button>
      <button type="button" aria-label="Close diagram" onclick={() => dialog.close()}>×</button>
    </div>
  </header>
  <div class="panes" class:split>
    {#if split}
      <pre aria-label="Diagram source"><span aria-hidden="true">{numbers}</span><code>{source}</code></pre>
    {/if}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex (keyboard users focus the viewport and switch to split view) -->
    <div class="viewport" role="region" aria-label="Diagram view" tabindex="0" bind:this={viewport}>
      <MermaidViewer {source} {dark} mode="fullscreen" title="interactive" {onnodeclick} />
    </div>
  </div>
</dialog>

<style>
  dialog { width: min(86rem, 96vw); max-width: 96vw; padding: 0; color: var(--fg); background: var(--bg); border: 1px solid var(--console-border); }
  header, .header-actions { display: flex; align-items: center; gap: 1ch; }
  header { justify-content: space-between; padding: .5lh 1ch .5lh 2ch; border-bottom: 1px solid var(--line); }
  header strong { color: var(--heading); }
  .hint { color: var(--muted); font-size: var(--fs-xs); }
  .notice { font-size: var(--fs-xs); color: var(--success); }
  .notice[data-tone="error"] { color: var(--danger); }
  .panes { display: grid; height: min(76vh, 52rem); min-height: 0; }
  .panes.split { grid-template-columns: minmax(28ch, 0.9fr) minmax(0, 1.5fr); }
  .viewport { min-width: 0; min-height: 0; overflow: hidden; }
  .viewport:focus-visible { outline-offset: -2px; }
  .split > pre { display: flex; gap: 2ch; min-width: 0; margin: 0; overflow: auto; padding: 1lh 2ch; border-right: 1px solid var(--line); background: var(--code-bg); }
  pre, code { font: inherit; white-space: pre; }
  pre span { user-select: none; text-align: end; color: var(--muted); }
  @media (max-width: 720px) {
    .hint { display: none; }
    .panes.split { grid-template-columns: 1fr; grid-template-rows: minmax(0, 1fr) minmax(0, 1.4fr); }
    .split > pre { border-right: 0; border-bottom: 1px solid var(--line); }
  }
</style>

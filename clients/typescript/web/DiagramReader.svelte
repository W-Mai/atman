<script lang="ts">
  import { tick } from "svelte";
  import type { DiagramPreviews } from "./diagram-previews.ts";
  let {previews, source, dark, close}: {previews: DiagramPreviews; source: string; dark: boolean; close: () => void} = $props();
  let dialog: HTMLDialogElement;
  let viewport: HTMLDivElement;
  let split = $state(false);
  let result = $derived(previews.read(source, dark));
  let numbers = $derived(Array.from({length: source.replace(/\n$/, "").split("\n").length}, (_, i) => i + 1).join("\n"));

  $effect(() => {
    dialog.showModal();
    viewport.focus({preventScroll:true});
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
  <header><strong>◇　Mermaid diagram</strong><div>
    <button data-split aria-pressed={split} onclick={() => split = !split}>{split ? "Diagram only" : "Split source"}</button>
    <button aria-label="Close diagram" onclick={() => dialog.close()}>×</button>
  </div></header>
  <div class="panes" class:split>
    {#if split}<pre aria-label="Diagram source"><span aria-hidden="true">{numbers}</span><code>{source}</code></pre>{/if}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex (keyboard users scroll the diagram and switch to split view) -->
    <div class="viewport" role="region" aria-label="Diagram view" tabindex="0" bind:this={viewport}>
      {#await result}<small role="status">Rendering diagram…</small>
      {:then image}
        {#if image.url}<img alt="Mermaid diagram" src={image.url} />
        {:else}<small role="status">{image.error}</small>{#if !split}<pre>{source}</pre>{/if}{/if}
      {/await}
    </div>
  </div>
</dialog>
<style>
  dialog { width: min(80rem,96vw); max-width: 96vw; padding: 0; color: var(--fg); background: var(--bg); border: 1px solid var(--console-border); }
  header, header div { display: flex; align-items: center; gap: 1ch; }
  header { justify-content: space-between; padding: .5lh 1ch .5lh 2ch; border-bottom: 1px solid var(--line); }
  header strong { color: var(--heading); }
  .panes { display: grid; height: min(72vh,48rem); min-height: 0; }
  .panes.split { grid-template-columns: repeat(2,minmax(0,1fr)); }
  .viewport, pre { min-width: 0; margin: 0; overflow: auto; padding: 1lh 2ch; }
  .viewport:focus-visible { outline-offset: -2px; }
  img { display: block; max-width: none; }
  .split > pre { display: flex; gap: 2ch; border-right: 1px solid var(--line); background: var(--code-bg); }
  pre, code { font: inherit; white-space: pre; }
  pre span { user-select: none; text-align: end; color: var(--muted); }
  @media (max-width: 600px) {
    .panes.split { grid-template-columns: 1fr; grid-template-rows: repeat(2,minmax(0,1fr)); }
    .split > pre { border-right: 0; border-bottom: 1px solid var(--line); }
  }
</style>

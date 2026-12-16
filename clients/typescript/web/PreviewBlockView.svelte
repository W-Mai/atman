<script lang="ts">
  import { onDestroy, untrack } from "svelte";
  import type { Dtos } from "../src/index.ts";
  import AnswerText from "./AnswerText.svelte";
  import DiagramReader from "./DiagramReader.svelte";
  import ImageZoom from "./ImageZoom.svelte";
  import MermaidViewer from "./MermaidViewer.svelte";
  import { readDiagramPalette } from "./diagram-renderer.ts";
  import {
    decodePreviewImageBlob,
    mountHtmlPreviewStage,
    splitUnifiedDiff,
    type HtmlPreviewStageHandle,
  } from "./preview-blocks.ts";
  import { observeTheme } from "./theme.ts";

  let {
    block,
    title = "preview",
  }: {
    block: Dtos["PreviewBlockDto"];
    title?: string;
  } = $props();

  let dark = $state(false);
  let openDiagram = $state(false);
  let openHtmlModal = $state(false);
  let htmlDialog = $state<HTMLDialogElement>();
  let htmlShowSource = $state(false);
  let htmlTall = $state(false);
  let htmlCopied = $state(false);
  let htmlInlineHost = $state<HTMLDivElement>();
  let htmlModalHost = $state<HTMLDivElement>();
  let htmlMeasuredHeight = $state<number>();
  let htmlInlineStage: HtmlPreviewStageHandle | undefined;
  let htmlModalStage: HtmlPreviewStageHandle | undefined;
  let diffMode = $state<"unified" | "split">("unified");
  let diffFileIndex = $state(0);
  let imageActual = $state(false);
  let imageZoom = $state(false);
  let imageOpener: HTMLElement | undefined;
  let imageUrl = $state<string>();
  let imageError = $state<string>();
  let copyTimer: ReturnType<typeof setTimeout> | undefined;

  $effect(() => observeTheme((_choice, theme) => { dark = theme === "dark"; }));

  const payload = $derived((block.payload ?? {}) as Record<string, unknown>);
  const markdownText = $derived(block.kind === "markdown" && typeof payload.content === "string" ? payload.content : "");
  const mermaidSource = $derived(block.kind === "mermaid" && typeof payload.source === "string" ? payload.source : "");
  const htmlFragment = $derived(block.kind === "html" && typeof payload.fragment === "string" ? payload.fragment : "");
  const htmlInlineHeight = $derived(
    htmlTall
      ? "min(68vh, 44rem)"
      : htmlMeasuredHeight
        ? `${Math.max(140, Math.min(380, htmlMeasuredHeight + 8))}px`
        : "16rem",
  );
  const diffPatch = $derived(block.kind === "diff" && typeof payload.patch_text === "string" ? payload.patch_text : "");
  const diffFiles = $derived(diffPatch ? splitUnifiedDiff(diffPatch) : []);
  const activeDiff = $derived(diffFiles[Math.min(diffFileIndex, Math.max(0, diffFiles.length - 1))]);

  $effect(() => {
    if (block.kind !== "image") {
      imageUrl = undefined;
      imageError = undefined;
      return;
    }
    const b64 = typeof payload.image_base64 === "string" ? payload.image_base64 : "";
    const mime = typeof payload.media_type === "string" ? payload.media_type : undefined;
    if (!b64) {
      imageError = "Image payload is missing.";
      return;
    }
    try {
      const blob = decodePreviewImageBlob(b64, mime);
      const url = URL.createObjectURL(blob);
      imageUrl = url;
      imageError = undefined;
      return () => {
        URL.revokeObjectURL(url);
        if (imageUrl === url) imageUrl = undefined;
      };
    } catch {
      imageError = "Image data could not be decoded.";
    }
  });

  $effect(() => {
    if (block.kind !== "html" || htmlShowSource || !htmlFragment || !htmlInlineHost) return;
    const initialDark = untrack(() => dark);
    const handle = mountHtmlPreviewStage(htmlInlineHost, {
      fragment: htmlFragment,
      dark: initialDark,
      palette: readDiagramPalette(initialDark),
      title: untrack(() => title),
      onHeight(h) { htmlMeasuredHeight = h; },
    });
    htmlInlineStage = handle;
    return () => {
      if (htmlInlineStage === handle) htmlInlineStage = undefined;
      handle.destroy();
    };
  });

  $effect(() => {
    if (block.kind === "html" && htmlFragment) {
      htmlInlineStage?.update(htmlFragment, dark, readDiagramPalette(dark));
      htmlModalStage?.update(htmlFragment, dark, readDiagramPalette(dark));
    }
  });

  $effect(() => {
    if (!openHtmlModal || block.kind !== "html" || !htmlFragment || !htmlModalHost) return;
    const initialDark = untrack(() => dark);
    const handle = mountHtmlPreviewStage(htmlModalHost, {
      fragment: htmlFragment,
      dark: initialDark,
      palette: readDiagramPalette(initialDark),
      title: untrack(() => title),
    });
    htmlModalStage = handle;
    return () => {
      if (htmlModalStage === handle) htmlModalStage = undefined;
      handle.destroy();
    };
  });

  $effect(() => {
    if (openHtmlModal && htmlDialog && !htmlDialog.open) {
      htmlDialog.showModal();
    }
  });

  onDestroy(() => {
    if (copyTimer) clearTimeout(copyTimer);
  });

  async function copyHtml() {
    if (!htmlFragment) return;
    try {
      await navigator.clipboard.writeText(htmlFragment);
      htmlCopied = true;
      if (copyTimer) clearTimeout(copyTimer);
      copyTimer = setTimeout(() => { htmlCopied = false; }, 1600);
    } catch { /* Clipboard optional. */ }
  }
</script>

<div class="preview-block" data-kind={block.kind}>
  {#if block.kind === "markdown"}
    <div class="preview-markdown">
      <AnswerText text={markdownText} />
    </div>
  {:else if block.kind === "mermaid"}
    <MermaidViewer source={mermaidSource} {dark} mode="inline" title={title} onexpand={() => { openDiagram = true; }} />
    {#if openDiagram}
      <DiagramReader source={mermaidSource} {dark} close={() => { openDiagram = false; }} />
    {/if}
  {:else if block.kind === "diff"}
    <div class="preview-diff">
      <div class="preview-toolbar">
        {#if diffFiles.length > 1}
          <select aria-label="Select diff file" bind:value={diffFileIndex}>
            {#each diffFiles as file, idx (file.name + idx)}
              <option value={idx}>{file.name} (+{file.added} −{file.removed})</option>
            {/each}
          </select>
        {:else if activeDiff}
          <span class="diff-file-name">{activeDiff.name}</span>
        {/if}
        {#if activeDiff}
          <span class="diff-counts">
            <span class="diff-add-count">+{activeDiff.added}</span>
            <span class="diff-del-count">−{activeDiff.removed}</span>
          </span>
        {/if}
        <span class="toolbar-actions">
          <button type="button" aria-pressed={diffMode === "unified"} onclick={() => { diffMode = "unified"; }}>Unified</button>
          <button type="button" aria-pressed={diffMode === "split"} onclick={() => { diffMode = "split"; }}>Split</button>
        </span>
      </div>

      {#if activeDiff && diffMode === "unified"}
        <div class="diff-scroll" role="region" aria-label="Unified diff">
          <table class="diff-table">
            <tbody>
              {#each activeDiff.unified as row}
                <tr class="diff-row" data-diff={row.kind}>
                  <td class="ln">{row.oldLine ?? ""}</td>
                  <td class="ln">{row.newLine ?? ""}</td>
                  <td class="sign">{row.kind === "add" ? "+" : row.kind === "del" ? "−" : row.kind === "hunk" ? "@@" : " "}</td>
                  <td class="code">{row.text}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {:else if activeDiff && diffMode === "split"}
        <div class="diff-scroll" role="region" aria-label="Split diff">
          <table class="diff-table split">
            <tbody>
              {#each activeDiff.split as row}
                {#if row.kind === "hunk"}
                  <tr class="diff-row" data-diff="hunk"><td colspan="4" class="code">{row.hunkText}</td></tr>
                {:else}
                  <tr class="diff-row">
                    <td class="ln" data-diff={row.left?.kind}>{row.left?.line ?? ""}</td>
                    <td class="code" data-diff={row.left?.kind}>{row.left?.text ?? ""}</td>
                    <td class="ln" data-diff={row.right?.kind}>{row.right?.line ?? ""}</td>
                    <td class="code" data-diff={row.right?.kind}>{row.right?.text ?? ""}</td>
                  </tr>
                {/if}
              {/each}
            </tbody>
          </table>
        </div>
      {:else}
        <pre class="preview-raw">{diffPatch || "Empty diff."}</pre>
      {/if}
    </div>
  {:else if block.kind === "image"}
    <div class="preview-image">
      <div class="preview-toolbar">
        <span class="toolbar-label">{typeof payload.media_type === "string" ? payload.media_type : "image"}</span>
        <span class="toolbar-actions">
          <button type="button" aria-pressed={!imageActual} onclick={() => { imageActual = false; }}>Fit</button>
          <button type="button" aria-pressed={imageActual} onclick={() => { imageActual = true; }}>1:1</button>
          {#if imageUrl}
            <button type="button" onclick={(e) => { imageOpener = e.currentTarget; imageZoom = true; }}>Zoom</button>
            <a class="toolbar-link" href={imageUrl} download={`${block.id}.png`}>Download</a>
          {/if}
        </span>
      </div>
      {#if imageError}
        <p class="preview-error" role="status">{imageError}</p>
      {:else if imageUrl}
        <div class="image-stage" class:actual={imageActual}>
          <button type="button" class="image-trigger" aria-label="Enlarge preview image"
            onclick={(e) => { imageOpener = e.currentTarget; imageZoom = true; }}>
            <img src={imageUrl} alt={title} decoding="async" />
          </button>
        </div>
      {/if}
    </div>
    {#if imageZoom && imageUrl}
      <ImageZoom src={imageUrl} {title} onclose={() => { imageZoom = false; imageOpener?.focus(); }} />
    {/if}
  {:else if block.kind === "html"}
    <div class="preview-html">
      <div class="preview-toolbar">
        <span class="toolbar-label">sandboxed html · opaque origin</span>
        <span class="toolbar-actions">
          <button type="button" aria-pressed={htmlShowSource} onclick={() => { htmlShowSource = !htmlShowSource; }}>
            {htmlShowSource ? "Preview" : "Source"}
          </button>
          {#if !htmlShowSource}
            <button type="button" aria-pressed={htmlTall} onclick={() => { htmlTall = !htmlTall; }}>
              {htmlTall ? "Compact" : "Tall"}
            </button>
          {/if}
          <button type="button" onclick={copyHtml}>{htmlCopied ? "Copied" : "Copy"}</button>
          <button type="button" aria-label="Expand HTML preview" title="Fullscreen" onclick={() => { openHtmlModal = true; }}>⤢</button>
        </span>
      </div>
      {#if htmlShowSource}
        <pre class="preview-raw">{htmlFragment}</pre>
      {:else}
        <div class="preview-html-host" class:tall={htmlTall} style:height={htmlInlineHeight} bind:this={htmlInlineHost}></div>
      {/if}
    </div>
    {#if openHtmlModal}
      <dialog class="html-fullscreen" bind:this={htmlDialog} aria-label={title} onclose={() => { openHtmlModal = false; }}>
        <header>
          <strong>▣　{title}</strong>
          <button type="button" aria-label="Close HTML preview" onclick={() => htmlDialog?.close()}>×</button>
        </header>
        <div class="preview-html-host full" bind:this={htmlModalHost}></div>
      </dialog>
    {/if}
  {:else}
    <pre class="preview-raw">{JSON.stringify(block.payload, null, 2)}</pre>
  {/if}
</div>

<style>
  .preview-block { min-width: 0; color: var(--fg); }
  .preview-markdown { padding: .6lh 1.5ch; background: var(--surface); }
  .preview-toolbar { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: .4ch 1ch; padding: .28lh 1ch; border-bottom: 1px solid var(--line); background: var(--band); color: var(--muted); font-size: var(--fs-xs); }
  .preview-toolbar select { max-width: 55%; padding: .15lh .5ch; border: 1px solid var(--line); background: var(--surface); color: var(--fg); font: inherit; }
  .toolbar-label, .diff-file-name { color: var(--fg); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .toolbar-actions { display: inline-flex; flex-wrap: wrap; align-items: center; gap: .25ch; }
  .toolbar-actions button, .toolbar-link { padding: .1lh .7ch; border: 0; border-radius: 0; background: transparent; color: var(--muted); font: inherit; text-decoration: none; cursor: pointer; }
  .toolbar-actions button:is(:hover, :focus-visible), .toolbar-actions button[aria-pressed="true"], .toolbar-link:is(:hover, :focus-visible) { color: var(--accent); background: var(--work-hover); }

  .diff-counts { display: inline-flex; gap: .6ch; }
  .diff-add-count { color: var(--diff-add); }
  .diff-del-count { color: var(--diff-del); }
  .diff-scroll { max-height: 26lh; overflow: auto; overscroll-behavior-x: contain; background: var(--code-bg); }
  .diff-table { width: 100%; border-collapse: collapse; font-size: var(--fs-xs); line-height: 1.45; }
  .diff-table td { padding: 0 .6ch; vertical-align: top; }
  .diff-table td.ln { width: 4ch; text-align: end; color: var(--muted); user-select: none; border-inline-end: 1px solid var(--line); }
  .diff-table td.sign { width: 2ch; text-align: center; user-select: none; color: var(--muted); }
  .diff-table td.code { white-space: pre; }
  .diff-row[data-diff="add"], .diff-table td[data-diff="add"] { background: var(--diff-add-bg); color: var(--diff-add); }
  .diff-row[data-diff="del"], .diff-table td[data-diff="del"] { background: var(--diff-del-bg); color: var(--diff-del); }
  .diff-row[data-diff="hunk"] { background: var(--band); color: var(--muted); }
  .diff-table.split td.code { width: 46%; }

  .image-stage { padding: .6lh 1ch; overflow: auto; background: var(--code-bg); text-align: center; }
  .image-trigger { display: inline-block; padding: 0; border: 0; border-radius: 0; background: transparent; cursor: zoom-in; max-width: 100%; }
  .image-stage img { display: block; max-width: 100%; max-height: 28lh; height: auto; }
  .image-stage.actual img { max-width: none; max-height: none; }

  .preview-html-host { width: 100%; height: 16rem; background: var(--bg); }
  .preview-html-host.tall { height: min(68vh, 44rem); }
  .preview-html-host.full { height: calc(min(84vh, 56rem) - 2.6rem); }
  .preview-html-host :global(iframe.preview-html-frame) { display: block; width: 100%; height: 100%; border: 0; background: var(--bg); }
  dialog.html-fullscreen { width: min(86rem, 96vw); max-width: 96vw; padding: 0; color: var(--fg); background: var(--bg); border: 1px solid var(--console-border); }
  dialog.html-fullscreen > header { display: flex; align-items: center; justify-content: space-between; padding: .5lh 1ch .5lh 2ch; border-bottom: 1px solid var(--line); background: var(--band); }
  dialog.html-fullscreen > header strong { color: var(--heading); }
  dialog.html-fullscreen > header button { padding: .15lh .8ch; border: 0; background: transparent; color: var(--muted); cursor: pointer; }
  dialog.html-fullscreen > header button:is(:hover, :focus-visible) { color: var(--fg); background: var(--work-hover); }

  .preview-raw { margin: 0; padding: .6lh 1.2ch; max-height: 24lh; overflow: auto; overscroll-behavior-x: contain; background: var(--code-bg); font-size: var(--fs-xs); white-space: pre; }
  .preview-error { margin: 0; padding: .6lh 1.2ch; color: var(--danger); font-size: var(--fs-xs); }
</style>

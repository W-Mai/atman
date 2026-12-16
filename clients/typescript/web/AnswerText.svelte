<script lang="ts">
  import { onDestroy, untrack } from "svelte";
  import { renderFormulas, formulaRenderer, loadFormulaRenderer } from "./formula-display.ts";
  import "katex/dist/katex.min.css";
  import DiagramReader from "./DiagramReader.svelte";
  import { DiagramPreviews } from "./diagram-previews.ts";
  import type { DiagramZoomAction } from "./diagram-renderer.ts";
  import { hasMathSyntax, hasTrailingOpenMermaidFence, renderAnswer } from "./conversation-markdown.ts";
  import { observeTheme } from "./theme.ts";
  let { text, streaming = false }: { text: string; streaming?: boolean } = $props();
  const formulas = $derived(hasMathSyntax(text) && $renderFormulas);
  $effect(() => { if (formulas) void loadFormulaRenderer(); });
  const html = $derived(renderAnswer(text, formulas ? $formulaRenderer : undefined));

  let root: HTMLDivElement;
  let dark = $state(false);
  let opened = $state.raw<{source: string; trigger: HTMLButtonElement}>();
  let previews = $state.raw<DiagramPreviews>();
  const hasDiagram = $derived(html.includes(" data-open-diagram "));
  const trailingDiagramOpen = $derived(streaming && hasTrailingOpenMermaidFence(text));
  $effect(() => {
    if (!streaming) return;
    // Reattach to the last rendered line after each Markdown replacement.
    const last = html ? root.lastElementChild : null;
    const cursor = document.createElement("span");
    cursor.className = "stream-cursor";
    cursor.setAttribute("aria-hidden", "true");
    let tailText: Text | null = null;
    let remainder: Text | undefined;
    if (last && !last.matches("hr, .answer-diagram")) {
      const walker = document.createTreeWalker(last, NodeFilter.SHOW_TEXT, node =>
        node.textContent?.trim().length && !node.parentElement?.closest("figcaption, .code-gutter, .math-copy, .katex-mathml")
          ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_SKIP);
      tailText = walker.lastChild() as Text | null;
    }
    const math = tailText?.parentElement?.closest(".answer-math, .answer-math-inline, .katex, math");
    if (math) (math.closest(".answer-math") ?? math.closest(".answer-math-inline") ?? math).after(cursor);
    else if (tailText) {
      const offset = tailText.data.replace(/\n+$/, "").length;
      if (offset < tailText.length) remainder = tailText.splitText(offset);
      tailText.after(cursor);
    } else if (last?.lastElementChild?.matches(".answer-math-inline, .katex, math") || last?.matches(".answer-math")) last.after(cursor);
    else root.append(cursor);
    return () => {
      cursor.remove();
      if (tailText && remainder && tailText.nextSibling === remainder) { tailText.appendData(remainder.data); remainder.remove(); }
    };
  });
  $effect(() => {
    if (!hasDiagram) return;
    return observeTheme((_choice, theme) => { dark = theme === "dark"; });
  });
  $effect(() => {
    if (!html.includes(" data-open-diagram ")) { previews?.destroyAll(); opened = undefined; return; }
    previews ??= new DiagramPreviews();
    const stop = previews.observe(root, dark, trailingDiagramOpen);
    const selected = untrack(() => opened);
    if (selected && ![...root.querySelectorAll(".answer-diagram pre code")].some(code => code.textContent === selected.source)) opened = undefined;
    return stop;
  });
  const copyTimers = new Map<HTMLElement, ReturnType<typeof setTimeout>>();
  onDestroy(() => {
    previews?.destroyAll();
    for (const timer of copyTimers.values()) clearTimeout(timer);
    copyTimers.clear();
  });
  function closeDiagram() {
    const trigger = opened?.trigger;
    opened = undefined;
    if (trigger?.isConnected) trigger.focus({preventScroll:true});
  }

  async function copyFormula(tex: string, indicator: HTMLElement, defaultLabel?: string) {
    try {
      await navigator.clipboard.writeText(tex);
      if (defaultLabel) {
        indicator.textContent = "Copied";
        indicator.setAttribute("aria-label", "LaTeX copied");
      } else {
        indicator.dataset.copied = "true";
      }
      clearTimeout(copyTimers.get(indicator));
      copyTimers.set(indicator, setTimeout(() => {
        copyTimers.delete(indicator);
        if (!indicator.isConnected) return;
        if (defaultLabel) {
          indicator.textContent = defaultLabel;
          indicator.setAttribute("aria-label", "Copy LaTeX");
        } else {
          delete indicator.dataset.copied;
        }
      }, 1500));
    } catch {
      /* Clipboard may be unavailable in restricted contexts. */
    }
  }

  async function blockAction(event: MouseEvent) {
    const trigger = event.target instanceof Element && event.target.closest<HTMLButtonElement>("button[data-open-diagram]");
    if (trigger) {
      const source = trigger.closest("figure")?.querySelector("pre code")?.textContent;
      if (source != null) opened = {source, trigger};
      return;
    }
    const zoomBtn = event.target instanceof Element && event.target.closest<HTMLButtonElement>("button[data-diagram-zoom]");
    if (zoomBtn) {
      const figure = zoomBtn.closest<HTMLElement>("figure.answer-diagram");
      const action = zoomBtn.dataset.diagramZoom as DiagramZoomAction | undefined;
      if (figure && action) previews?.zoom(figure, action);
      return;
    }
    const sourceToggle = event.target instanceof Element && event.target.closest<HTMLButtonElement>("button[data-diagram-toggle-source]");
    if (sourceToggle) {
      const figure = sourceToggle.closest<HTMLElement>("figure.answer-diagram");
      if (figure) {
        const shown = figure.classList.toggle("diagram-show-source");
        sourceToggle.textContent = shown ? "Diagram" : "Source";
        sourceToggle.setAttribute("aria-pressed", String(shown));
      }
      return;
    }
    const svgBtn = event.target instanceof Element && event.target.closest<HTMLButtonElement>("button[data-diagram-svg]");
    if (svgBtn) {
      const figure = svgBtn.closest<HTMLElement>("figure.answer-diagram");
      if (figure) void previews?.exportSvg(figure);
      return;
    }
    const copyTex = event.target instanceof Element && event.target.closest<HTMLButtonElement>("button[data-copy-tex]");
    if (copyTex) {
      const tex = copyTex.closest<HTMLElement>("[data-tex]")?.dataset.tex;
      if (tex) void copyFormula(tex, copyTex, "LaTeX");
      return;
    }
    const inlineMath = event.target instanceof Element && event.target.closest<HTMLElement>(".answer-math-inline[data-tex]");
    if (inlineMath && !window.getSelection()?.toString()) {
      const tex = inlineMath.dataset.tex;
      if (tex) void copyFormula(tex, inlineMath);
      return;
    }
    const button = event.target instanceof Element && event.target.closest<HTMLButtonElement>("button[data-copy-code]");
    const source = button && button.closest("figure")?.querySelector("pre code");
    if (!button || !source) return;
    try {
      await navigator.clipboard.writeText(source.textContent ?? "");
      button.textContent = "Copied";
      button.setAttribute("aria-label", "Code copied");
    } catch {
      if (!source.isConnected) return;
      const range = document.createRange();
      range.selectNodeContents(source);
      const selection = window.getSelection();
      selection?.removeAllRanges();
      selection?.addRange(range);
      button.textContent = "Code selected";
      button.setAttribute("aria-label", "Code selected for copying");
    }
    clearTimeout(copyTimers.get(button));
    copyTimers.set(button, setTimeout(() => {
      copyTimers.delete(button);
      if (button.isConnected) {
        button.textContent = "Copy";
        button.setAttribute("aria-label", "Copy code");
      }
    }, 1800));
  }
</script>

<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions (delegates clicks from the generated native buttons) -->
<div class="answer-text" bind:this={root} onclick={blockAction}>{@html html}</div>
{#if opened}<DiagramReader source={opened.source} {dark} close={closeDiagram} />{/if}

<style>
  .answer-text { white-space: normal; display: flow-root; overflow-wrap: anywhere; }
  .answer-text :global(.stream-cursor)::after { content: "▏"; font: inherit; color: var(--fg); animation: stream-blink 1s step-end infinite; }
  @keyframes stream-blink { 50% { opacity: 0; } }
  @media (prefers-reduced-motion: reduce) { .answer-text :global(.stream-cursor)::after { animation: none; } }
  .answer-text :global(:is(p, ul, ol, pre, table, blockquote, hr, h1, h2, h3, h4, h5, h6)) { margin: .75lh 0; }
  .answer-text :global(:first-child) { margin-block-start: 0; }
  .answer-text :global(:last-child) { margin-block-end: 0; }
  .answer-text :global(:is(h1, h2, h3, h4, h5, h6)) { font: 650 1em/1.5 var(--atman-mono); color: var(--heading); letter-spacing: 0; }
  .answer-text :global(h1) { font-size: var(--fs-m); }
  .answer-text :global(h2) { font-size: var(--fs); }
  .answer-text :global(:is(ol, ul)) { padding-inline-start: 3ch; }
  .answer-text :global(:is(li > ul, li > ol)) { margin-block: .2lh; }
  .answer-text :global(li::marker) { color: var(--accent); }
  .answer-text :global(li + li) { margin-block-start: .2lh; }
  .answer-text :global(a) { color: var(--heading); text-underline-offset: .2em; }
  .answer-text :global(code) { font: 1em var(--atman-mono); padding: .08em .4ch; background: var(--code-bg); }
  .answer-text :global(pre) { padding: .75lh 2ch; overflow: auto; overscroll-behavior-x: contain; white-space: pre; background: var(--code-bg); tab-size: 4; }
  .answer-text :global(pre code) { padding: 0; background: none; line-height: 1.5; }
  .answer-text :global(.answer-code) { margin: .75lh 0; min-width: 0; background: var(--code-bg); }
  .answer-text :global(.answer-code figcaption) { display: flex; align-items: center; justify-content: space-between; padding: .3lh 1ch .1lh 2ch; color: var(--muted); user-select: none; }
  .answer-text :global(.answer-code button) { padding: .1lh 1ch; color: inherit; font: inherit; background: transparent; border: 0; cursor: pointer; }
  .answer-text :global(.answer-code button:is(:hover,:focus-visible)) { color: var(--accent); background: var(--work-hover); }
  .answer-text :global(.answer-code pre) { display: flex; align-items: start; gap: .5ch; padding-inline-start: 0; margin: 0; line-height: 1.5; }
  .answer-text :global(.answer-code pre code) { font: inherit; }
  .answer-text :global(.code-gutter) { position: sticky; inset-inline-start: 0; padding-inline: 2ch 1.5ch; background: var(--code-bg); color: var(--muted); text-align: end; user-select: none; }
  .answer-text :global(.answer-diagram) { border: 1px solid var(--line); }
  .answer-text :global(.answer-diagram figcaption) { flex-wrap: wrap; gap: .4ch 1ch; border-bottom: 1px solid var(--line); padding: .28lh 1ch .28lh 1.5ch; font-size: var(--fs-xs); }
  .answer-text :global(.diagram-actions) { display: inline-flex; flex-wrap: wrap; align-items: center; gap: .2ch; }
  .answer-text :global(.diagram-scale) { min-inline-size: 5ch; text-align: center; color: var(--fg); }
  .answer-text :global(.answer-diagram:not(.diagram-ready) [data-diagram-zoom]),
  .answer-text :global(.answer-diagram:not(.diagram-ready) [data-diagram-scale]),
  .answer-text :global(.answer-diagram:not(.diagram-ready) [data-diagram-toggle-source]),
  .answer-text :global(.answer-diagram:not(.diagram-ready) [data-diagram-svg]) { display: none; }
  .answer-text :global(.answer-diagram pre) { max-height: 22lh; overflow: auto; overscroll-behavior-x: contain; }
  .answer-text :global(.diagram-preview) { width: 100%; overflow: hidden; background: var(--code-bg); }
  .answer-text :global(.diagram-preview iframe.diagram-stage) { display: block; width: 100%; height: 100%; border: 0; background: transparent; }
  .answer-text :global(.diagram-error) { padding: .45lh 1.5ch; border-bottom: 1px solid var(--line); color: var(--danger); font-size: var(--fs-xs); background: var(--panel); }
  .answer-text :global(.diagram-ready:not(.diagram-show-source) pre) { display: none; }
  .answer-text :global(.diagram-show-source .diagram-preview) { display: none; }
  .answer-text :global(.diagram-failed .diagram-preview) { display: none; }
  .answer-text :global(blockquote) { border-inline-start: 2px solid var(--line); padding-inline-start: 1.5ch; color: var(--muted); }
  .answer-text :global(.answer-math) { position: relative; overflow-x: auto; overscroll-behavior-x: contain; margin: .65lh 0; padding: .35lh 2ch; text-align: center; }
  .answer-text :global(.answer-math .katex-display) { margin: 0; }
  .answer-text :global(.answer-math .math-copy) { position: absolute; inset-block-start: 0; inset-inline-end: 0; padding: .1lh .8ch; font-size: var(--fs-xs); color: var(--muted); background: var(--code-bg); border: 1px solid var(--line); opacity: 0; cursor: pointer; }
  .answer-text :global(.answer-math:is(:hover, :focus-within) .math-copy),
  .answer-text :global(.answer-math .math-copy:focus-visible) { opacity: 1; }
  .answer-text :global(.answer-math .math-copy:is(:hover, :focus-visible)) { color: var(--accent); border-color: var(--accent); }
  .answer-text :global(.answer-math-inline) { cursor: pointer; }
  .answer-text :global(.answer-math-inline:hover) { background: var(--work-hover); }
  .answer-text :global(.answer-math-inline[data-copied="true"]) { outline: 1px solid var(--accent); }
  .answer-text :global(.math-source) { text-align: start; white-space: pre-wrap; padding: 0; }
  .answer-text :global(hr) { border: 0; border-block-start: 1px solid var(--line); }
  .answer-text :global(table) { display: block; max-inline-size: 100%; overflow-x: auto; overscroll-behavior-x: contain; border-collapse: collapse; }
  .answer-text :global(:is(th, td)) { text-align: start; border-bottom: 1px solid var(--line); padding: .3lh 1.5ch; }
  .answer-text :global(th) { color: var(--heading); }
</style>

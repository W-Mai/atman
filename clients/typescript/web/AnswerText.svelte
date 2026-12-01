<script lang="ts">
  import { renderAnswer } from "./conversation-markdown.ts";
  let { text }: { text: string } = $props();
  const html = $derived(renderAnswer(text));

  async function copyCode(event: MouseEvent) {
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
  }
</script>

<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions (delegates clicks from the generated native buttons) -->
<div class="answer-text" onclick={copyCode}>{@html html}</div>

<style>
  .answer-text { white-space: normal; display: flow-root; overflow-wrap: anywhere; }
  .answer-text :global(:is(p, ul, ol, pre, table, blockquote, hr, h1, h2, h3, h4, h5, h6)) { margin: .75lh 0; }
  .answer-text :global(:first-child) { margin-block-start: 0; }
  .answer-text :global(:last-child) { margin-block-end: 0; }
  .answer-text :global(:is(h1, h2, h3, h4, h5, h6)) { font: 650 1em/1.5 var(--atman-mono); color: var(--heading); letter-spacing: 0; }
  .answer-text :global(h1) { font-size: 1.15em; }
  .answer-text :global(h2) { font-size: 1.07em; }
  .answer-text :global(:is(ol, ul)) { padding-inline-start: 3ch; }
  .answer-text :global(li::marker) { color: var(--accent); }
  .answer-text :global(li + li) { margin-block-start: .2lh; }
  .answer-text :global(a) { color: var(--heading); text-underline-offset: .2em; }
  .answer-text :global(code) { font: .95em var(--atman-mono); padding: .08em .4ch; background: var(--code-bg); }
  .answer-text :global(pre) { padding: .75lh 2ch; overflow: auto; white-space: pre; background: var(--code-bg); tab-size: 4; }
  .answer-text :global(pre code) { padding: 0; background: none; line-height: 1.5; }
  .answer-text :global(.answer-code) { margin: .75lh 0; min-width: 0; background: var(--code-bg); }
  .answer-text :global(.answer-code figcaption) { display: flex; align-items: center; justify-content: space-between; padding: .3lh 1ch .1lh 2ch; color: var(--muted); user-select: none; }
  .answer-text :global(.answer-code button) { padding: .1lh 1ch; color: inherit; font: inherit; background: transparent; border: 0; cursor: pointer; }
  .answer-text :global(.answer-code button:is(:hover,:focus-visible)) { color: var(--accent); background: var(--work-hover); }
  .answer-text :global(.answer-code pre) { display: flex; align-items: start; gap: 2ch; margin: 0; line-height: 1.5; }
  .answer-text :global(.answer-code pre code) { font: inherit; }
  .answer-text :global(.code-gutter) { color: var(--muted); text-align: end; user-select: none; }
  .answer-text :global(blockquote) { border-inline-start: 2px solid var(--line); padding-inline-start: 1.5ch; color: var(--muted); }
  .answer-text :global(hr) { border: 0; border-block-start: 1px solid var(--line); }
  .answer-text :global(table) { display: block; overflow: auto; border-collapse: collapse; }
  .answer-text :global(:is(th, td)) { text-align: start; border-bottom: 1px solid var(--line); padding: .3lh 1.5ch; }
  .answer-text :global(th) { color: var(--heading); }
</style>

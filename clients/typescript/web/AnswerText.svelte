<script lang="ts">
  import { renderAnswer } from "./conversation-markdown.ts";
  let { text }: { text: string } = $props();
  const html = $derived(renderAnswer(text));
</script>

<div class="answer-text">{@html html}</div>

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
  .answer-text :global(blockquote) { border-inline-start: 2px solid var(--line); padding-inline-start: 1.5ch; color: var(--muted); }
  .answer-text :global(hr) { border: 0; border-block-start: 1px solid var(--line); }
  .answer-text :global(table) { display: block; overflow: auto; border-collapse: collapse; }
  .answer-text :global(:is(th, td)) { text-align: start; border-bottom: 1px solid var(--line); padding: .3lh 1.5ch; }
  .answer-text :global(th) { color: var(--heading); }
</style>

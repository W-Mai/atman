import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";

const read = (path: string) => readFileSync(new URL(`../web/${path}`, import.meta.url), "utf8");

// The terminal sweeps a bar while a body loads (output.rs:128 `loading_sweep`); the web draws the same sweep with `.loading-mark`.
test("older history loads in a row that keeps its height: the sweep replaces the label, nothing below moves", () => {
  const pane = read("ConversationPane.svelte");
  const row = pane.slice(pane.indexOf('class="earlier"'), pane.indexOf("</button>", pane.indexOf('class="earlier"')));
  expect(row).toContain("aria-busy={view.loading}");
  expect(row).toMatch(/\{#if view\.loading\}<span class="loading-mark" aria-hidden="true"><\/span><span role="status">Reading history…<\/span>/);
  expect(pane).toMatch(/\.earlier \{[^}]*min-block-size: var\(--row-h\);/);
});

test("deferred bodies show the sweep in place of the text they wait for", () => {
  for (const [file, text] of [["MessagePages.svelte", "Reading message…"], ["WorkLog.svelte", "Reading log…"], ["WorkflowPanel.svelte", "Reading workflow…"],
    ["ToolOutput.svelte", "Reading…"], ["WorkDiff.svelte", "Reading diff…"]] as const) {
    const source = read(file);
    const at = source.indexOf(text);
    expect(at).toBeGreaterThan(0);
    expect(source.slice(Math.max(0, at - 120), at)).toContain('class="loading-mark"');
  }
  expect(read("MessagePages.svelte")).toMatch(/\.reading \{ min-block-size: 3lh; \}/);
});

test("the sweep stops for reduced motion and is a CSS animation, so it ends when the element goes", () => {
  const app = read("app.css");
  expect(app).toMatch(/@media \(prefers-reduced-motion: reduce\) \{\s*\*, \*::before, \*::after \{\s*animation: none !important;/);
  expect(app).toMatch(/\.loading-mark::after \{[^}]*animation: loading-sweep/);
});

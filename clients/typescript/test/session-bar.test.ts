import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";

const read = (path: string) => readFileSync(new URL(`../web/${path}`, import.meta.url), "utf8");
const pane = read("ConversationPane.svelte");
const bar = pane.slice(pane.indexOf('<div class="transcript-nav"'), pane.indexOf("{#if view.hasEarlier}"));

test("session actions sit in one sticky bar above the document, not in the scrolling flow", () => {
  expect(pane).toMatch(/\.transcript-nav \{[^}]*position: sticky;[^}]*inset-block-start: calc\(-1 \* var\(--content-pad, 0px\)\);/);
  expect(bar).toContain('role="toolbar"');
  // Loading older history is document flow, so it stays out of the bar.
  expect(bar).not.toContain("loadEarlier");
  // The scroll area pads its top by --content-pad and keeps scrolled-to items below the bar.
  const app = read("app.css");
  const content = app.slice(app.indexOf(".content {"), app.indexOf("}", app.indexOf(".content {")));
  expect(content).toContain("--content-pad: .65rem;");
  expect(content).toContain("scroll-padding-block-start: calc(var(--row-h) + var(--content-pad));");
  expect(app).toMatch(/@media \(width < 624px\) \{\s*\.content \{\s*--content-pad: \.45rem;/);
});

test("every session action is the same text button: a glyph and a label, one hover block", () => {
  for (const [name, source, glyph] of [["fork", bar, "⑂"], ["refresh", bar, "↻"], ["read", read("TranscriptReader.svelte"), "≡"],
    ["history", read("OperatorPanels.svelte"), "⌕"], ["goal", read("OperatorPanels.svelte"), "◎"]] as const)
    expect(source).toContain(`<span aria-hidden="true">${glyph}</span><span class="bar-label">${name}</span>`);
  expect(pane).toMatch(/\.transcript-nav :global\(button:not\(\.command-action\)\) \{[^}]*min-block-size: var\(--row-h\);[^}]*background: transparent;/);
  expect(pane).toMatch(/is\(:hover, :focus-visible\)\) \{ background: var\(--work-hover\)/);
  // The old per-button looks are gone: no bare glyph class and no filled default button next to them.
  expect(read("OperatorPanels.svelte")).not.toContain("nav-action");
});

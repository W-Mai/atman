import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { contextLabel, groupByProvider, isDefaultModel, noProvider, reasoningLabel, smartTarget } from "../web/model-groups.ts";
import { pageRange, pagerDisabled } from "../web/pager.ts";

const row = (name: string, provider?: string, model = name) => ({ name, model, ...(provider ? { options: { provider, enabled: true, reasoning: { type: "provider_default" } } } : {}) }) as never;

test("models are grouped by provider in listed order, with a group for those without one", () => {
  const groups = groupByProvider([row("a", "openai"), row("b", "anthropic"), row("c", "openai"), row("d")]);
  expect(groups.map(g => [g.provider, g.rows.length])).toEqual([["openai", 2], ["anthropic", 1], [noProvider, 1]]);
});

test("the default model is the target of the smart alias", () => {
  const aliases = [row("fast", undefined, "m-small"), row("Smart", undefined, "gpt-x")];
  expect(smartTarget(aliases)).toBe("gpt-x");
  expect(smartTarget([row("fast")])).toBeUndefined();
  expect(isDefaultModel(row("big", "openai", "gpt-x"), "gpt-x")).toBe(true);
  expect(isDefaultModel(row("big", "openai", "gpt-x"), "openai/gpt-x")).toBe(true);
  expect(isDefaultModel(row("other", "openai", "gpt-y"), "gpt-x")).toBe(false);
  expect(isDefaultModel(row("big"), undefined)).toBe(false);
});

test("context and reasoning read as short labels", () => {
  expect(contextLabel(128000)).toBe("128k");
  expect(contextLabel(1_000_000)).toBe("1M");
  expect(contextLabel(null)).toBe("");
  expect(reasoningLabel({ type: "effort", effort: "high" } as never)).toBe("high");
  expect(reasoningLabel({ type: "provider_default" } as never)).toBe("");
});

test("the pager shows only past one page and never steps outside the list", () => {
  expect(pageRange(0, 10, 10, 48).visible).toBe(false);
  expect(pageRange(0, 48, 100, 48)).toEqual({ visible: true, prev: undefined, next: 48, text: "1–48 / 100" });
  expect(pageRange(48, 48, 100, 48)).toEqual({ visible: true, prev: 0, next: 96, text: "49–96 / 100" });
  expect(pageRange(96, 4, 100, 48).next).toBeUndefined();
  expect(pageRange(10, 5, 100, 48).prev).toBe(0);
});

test("the window reserves room beside the conversation on wide screens only", () => {
  const css = readFileSync(new URL("../web/shell.css", import.meta.url), "utf8");
  expect(css).toMatch(/@media \(min-width: 936px\) \{\s*\.shell\.has-panel-window \.workspace \{ padding-inline-end: var\(--window-width\)/);
  expect(css).toMatch(/@media \(width < 936px\) \{\s*\.shell\.has-panel-window \.workspace \{ z-index: 5/);
});

test("Prev stays on from page 2, where the previous offset is 0, and is off only on the first page", () => {
  const off = (offset: number, busy = false) => pagerDisabled(pageRange(offset, 48, 100, 48), busy);
  expect(off(0)).toEqual({ prev: true, next: false });
  expect(off(48)).toEqual({ prev: false, next: false });
  expect(off(96)).toEqual({ prev: false, next: true });
  expect(off(48, true)).toEqual({ prev: true, next: true });
  // Next on a total that is an exact multiple of the page size.
  expect(pagerDisabled(pageRange(48, 48, 96, 48), false)).toEqual({ prev: false, next: true });
  // The component must use that helper, not a falsy test of the offset.
  const pager = readFileSync(new URL("../web/Pager.svelte", import.meta.url), "utf8");
  expect(pager).toContain("pagerDisabled(range, busy)");
  expect(pager).not.toContain("!range.prev");
});
